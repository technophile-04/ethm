//! The CLI's end of the line.

use std::{
    env, fs, io,
    os::unix::{fs::MetadataExt, net::UnixStream, process::CommandExt},
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use ethm_providers::ChainId;

use crate::{
    home::Home,
    protocol::{PROTOCOL, Reply, Request, Thing, Verb},
    wire::{MAX_REPLY, MAX_REQUEST, Wire},
};

/// How long a new daemon may take to answer.
const START: Duration = Duration::from_secs(10);
/// How long a daemon may take to say hello. It does nothing else before.
const GREETING: Duration = Duration::from_secs(10);
/// How long an answer may take, on top of the time a request asks to wait. A
/// long `diff` on a slow node takes minutes.
const ANSWER: Duration = Duration::from_secs(10 * 60);
/// How often to try a daemon that is starting.
const AGAIN: Duration = Duration::from_millis(3);

/// One build of the binary: what tells two apart, and how to run it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Build {
    /// The same for a client and a daemon only when both are this binary.
    pub id: String,
    /// The file, which starts a daemon when its one argument is `_daemon`.
    pub program: PathBuf,
}

impl Build {
    /// The build that is running.
    ///
    /// A binary that was built again has another size or another time, and
    /// reading those costs a client nothing.
    pub fn this() -> io::Result<Self> {
        let program = env::current_exe()?;
        let file = fs::metadata(&program)?;
        Ok(Self {
            id: format!(
                "{} {:x}-{:x}.{:x}",
                env!("CARGO_PKG_VERSION"),
                file.len(),
                file.mtime(),
                file.mtime_nsec(),
            ),
            program,
        })
    }
}

/// Why there is no line to a daemon.
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    /// A file or the socket could not be used.
    #[error("the daemon's socket: {0}")]
    Io(#[from] io::Error),
    /// The daemon was started and did not answer.
    #[error("the daemon did not start: {0}")]
    NotStarted(String),
    /// The daemon closed the line without an answer, twice.
    #[error("the daemon ended without an answer")]
    Ended,
    /// The daemon runs and does not answer.
    #[error("the daemon gave no answer in {} seconds", .0.as_secs())]
    Late(Duration),
    /// The request does not fit in a message.
    #[error("the request is {0} bytes, and {MAX_REQUEST} is the most: give fewer layout files")]
    TooLong(usize),
}

/// A line to a running daemon of this build.
#[derive(Debug)]
pub struct Client {
    line: Wire,
    home: Home,
    build: Build,
    idle: Option<Duration>,
}

impl Client {
    /// Connects, and starts a daemon first when none of this build runs.
    /// `idle` changes how long the daemon may be idle before it stops.
    pub fn connect(home: Home, build: Build, idle: Option<Duration>) -> Result<Self, ConnectError> {
        home.prepare()?;
        let line = open(&home, &build, idle)?;
        Ok(Self {
            line,
            home,
            build,
            idle,
        })
    }

    /// Connects only when a daemon of this build runs. One of another build
    /// stops when it is asked.
    pub fn running(home: Home, build: Build) -> Result<Option<Self>, ConnectError> {
        Ok(greet(&home, &build, None)?.map(|line| Self {
            line,
            home,
            build,
            idle: None,
        }))
    }

    /// Sends a request and waits for its reply. A daemon that stopped just
    /// before is started again.
    pub fn ask(&mut self, request: &Request) -> Result<Reply, ConnectError> {
        self.ask_within(request, None)
    }

    /// The same, for one who waits only so long. The daemon goes on after it,
    /// and what it finds is there for the next request.
    pub fn ask_within(
        &mut self,
        request: &Request,
        within: Option<Duration>,
    ) -> Result<Reply, ConnectError> {
        let waits = match request {
            Request::Read(read) => match read.verb {
                Verb::Tail { wait_ms, .. } => Duration::from_millis(wait_ms),
                _ => Duration::ZERO,
            },
            _ => Duration::ZERO,
        };
        let time = within.unwrap_or(ANSWER.saturating_add(waits));
        if let Some(reply) = exchange(&mut self.line, request, time)? {
            return Ok(reply);
        }
        self.line = open(&self.home, &self.build, self.idle)?;
        exchange(&mut self.line, request, time)?.ok_or(ConnectError::Ended)
    }

    /// Asks for the handles of things that were printed.
    pub fn mint(
        &mut self,
        session: &str,
        chain: ChainId,
        things: Vec<Thing>,
    ) -> Result<Vec<String>, ConnectError> {
        if things.is_empty() {
            return Ok(Vec::new());
        }
        let count = things.len();
        let request = Request::Mint {
            session: session.into(),
            chain,
            things,
        };
        match self.ask(&request)? {
            Reply::Minted(handles) if handles.len() == count => Ok(handles),
            _ => Err(ConnectError::Ended),
        }
    }
}

/// Sends one line and reads one. `None` is a line that was closed.
fn exchange(
    line: &mut Wire,
    request: &Request,
    time: Duration,
) -> Result<Option<Reply>, ConnectError> {
    let mut bytes = serde_json::to_vec(request).map_err(io::Error::from)?;
    if bytes.len() > MAX_REQUEST {
        return Err(ConnectError::TooLong(bytes.len()));
    }
    bytes.push(b'\n');
    let done = line
        .write(&bytes, time)
        .and_then(|()| line.read(MAX_REPLY, time));
    match done {
        Ok(None) => Ok(None),
        Ok(Some(reply)) => Ok(Some(
            serde_json::from_slice(&reply).map_err(io::Error::from)?,
        )),
        Err(error) => match error.kind() {
            io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::NotConnected => Ok(None),
            io::ErrorKind::TimedOut => Err(ConnectError::Late(time)),
            _ => Err(error.into()),
        },
    }
}

/// A line to a daemon of this build, when one answers.
fn greet(home: &Home, build: &Build, idle: Option<Duration>) -> Result<Option<Wire>, ConnectError> {
    let stream = match UnixStream::connect(home.socket()) {
        Ok(stream) => stream,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    };
    let mut line = Wire::new(stream);
    let hello = Request::Hello {
        protocol: PROTOCOL,
        build: build.id.clone(),
        idle_ms: idle.map(|idle| idle.as_millis() as u64),
    };
    Ok(match exchange(&mut line, &hello, GREETING)? {
        Some(Reply::Welcome) => Some(line),
        _ => None,
    })
}

fn open(home: &Home, build: &Build, idle: Option<Duration>) -> Result<Wire, ConnectError> {
    if let Some(line) = greet(home, build, idle)? {
        return Ok(line);
    }
    // One client starts a daemon, and the others find it when they get the
    // lock.
    let lock = fs::File::create(home.start_lock())?;
    lock.lock()?;
    if let Some(line) = greet(home, build, idle)? {
        return Ok(line);
    }
    let mut daemon = start(home, build)?;
    let until = Instant::now() + START;
    loop {
        if let Some(line) = greet(home, build, idle)? {
            return Ok(line);
        }
        let ended = daemon.try_wait()?.is_some();
        if ended || Instant::now() > until {
            let log = fs::read_to_string(home.log()).unwrap_or_default();
            let last = log.lines().last().unwrap_or("it said nothing").to_owned();
            return Err(ConnectError::NotStarted(last));
        }
        thread::sleep(AGAIN);
    }
}

/// Runs a daemon that outlives this process and its terminal.
fn start(home: &Home, build: &Build) -> io::Result<Child> {
    Command::new(&build.program)
        .arg("_daemon")
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(home.log())?)
        .process_group(0)
        .spawn()
}
