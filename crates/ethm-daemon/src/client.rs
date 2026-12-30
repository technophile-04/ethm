//! The CLI's end of the line.

use std::{
    env, fs, io,
    io::{BufRead, BufReader, Write},
    os::unix::{fs::MetadataExt, net::UnixStream, process::CommandExt},
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use ethm_state::Network;

use crate::{
    home::Home,
    protocol::{PROTOCOL, Reply, Request, Thing},
};

/// How long a new daemon may take to answer.
const START: Duration = Duration::from_secs(10);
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
}

/// A line to a running daemon of this build.
#[derive(Debug)]
pub struct Client {
    line: BufReader<UnixStream>,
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
        if let Some(reply) = exchange(&mut self.line, request)? {
            return Ok(reply);
        }
        self.line = open(&self.home, &self.build, self.idle)?;
        exchange(&mut self.line, request)?.ok_or(ConnectError::Ended)
    }

    /// Asks for the handles of things that were printed.
    pub fn mint(
        &mut self,
        session: &str,
        network: Network,
        things: Vec<Thing>,
    ) -> Result<Vec<String>, ConnectError> {
        if things.is_empty() {
            return Ok(Vec::new());
        }
        let count = things.len();
        let request = Request::Mint {
            session: session.into(),
            network,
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
    line: &mut BufReader<UnixStream>,
    request: &Request,
) -> Result<Option<Reply>, ConnectError> {
    let closed = |error: &io::Error| {
        matches!(
            error.kind(),
            io::ErrorKind::BrokenPipe
                | io::ErrorKind::ConnectionReset
                | io::ErrorKind::NotConnected
                | io::ErrorKind::UnexpectedEof
        )
    };
    let mut bytes = serde_json::to_vec(request).map_err(io::Error::from)?;
    bytes.push(b'\n');
    let mut reply = Vec::new();
    let done = line
        .get_mut()
        .write_all(&bytes)
        .and_then(|()| line.read_until(b'\n', &mut reply));
    match done {
        Err(error) if closed(&error) => Ok(None),
        Err(error) => Err(error.into()),
        Ok(_) if !reply.ends_with(b"\n") => Ok(None),
        Ok(_) => Ok(Some(
            serde_json::from_slice(&reply).map_err(io::Error::from)?,
        )),
    }
}

/// A line to a daemon of this build, when one answers.
fn greet(
    home: &Home,
    build: &Build,
    idle: Option<Duration>,
) -> Result<Option<BufReader<UnixStream>>, ConnectError> {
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
    let mut line = BufReader::new(stream);
    let hello = Request::Hello {
        protocol: PROTOCOL,
        build: build.id.clone(),
        idle_ms: idle.map(|idle| idle.as_millis() as u64),
    };
    Ok(match exchange(&mut line, &hello)? {
        Some(Reply::Welcome) => Some(line),
        _ => None,
    })
}

fn open(
    home: &Home,
    build: &Build,
    idle: Option<Duration>,
) -> Result<BufReader<UnixStream>, ConnectError> {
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
