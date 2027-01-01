//! The CLI's end of the line.

use std::{
    env, fs, io,
    os::unix::{fs::MetadataExt, net::UnixStream, process::CommandExt},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use ethm_providers::ChainId;
use ethm_query::{
    ResolvedName,
    proven::{Thing, Verb},
};

use crate::{
    home::Home,
    protocol::{PROTOCOL, Reply, Request},
    wire::{MAX_REPLY, MAX_REQUEST, Wire},
};

/// How long a new daemon may take to answer.
const START: Duration = Duration::from_secs(10);
/// How long a daemon may take to say hello. It does nothing else before.
const GREETING: Duration = Duration::from_secs(10);
/// How long an answer may take, on top of the time a request asks to wait. A
/// long `diff` on a slow node takes minutes.
const ANSWER: Duration = Duration::from_secs(10 * 60);
/// How long the daemon may take for what it only looks up or writes down.
const AT_ONCE: Duration = Duration::from_secs(10);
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
    #[error(
        "the request is {0} bytes, and {MAX_REQUEST} is the most: give fewer files, or smaller ones"
    )]
    TooLong(usize),
}

/// The time that something may take, with all of its steps.
#[derive(Clone, Copy, Debug)]
struct Within {
    since: Instant,
    until: Instant,
}

impl Within {
    /// From now on, and never longer than `last`.
    fn new(time: Duration, last: Option<Instant>) -> Self {
        let since = Instant::now();
        let until = since + time;
        Self {
            since,
            until: last.map_or(until, |last| until.min(last)),
        }
    }

    /// A step of it that has its own limit too.
    fn step(self, time: Duration) -> Self {
        Self::new(time, Some(self.until))
    }

    /// The time that is left, or an error when there is none.
    fn left(self) -> Result<Duration, ConnectError> {
        let left = self.until.saturating_duration_since(Instant::now());
        match left.is_zero() {
            true => Err(self.late()),
            false => Ok(left),
        }
    }

    fn late(self) -> ConnectError {
        ConnectError::Late(self.since.elapsed())
    }
}

/// A line to a running daemon of this build.
#[derive(Debug)]
pub struct Client {
    line: Wire,
    home: Home,
    build: Build,
    idle: Option<Duration>,
    /// When the one who asks stops waiting, whatever is asked.
    until: Option<Instant>,
}

impl Client {
    /// Connects, and starts a daemon first when none of this build runs.
    /// `idle` changes how long the daemon may be idle before it stops. Neither
    /// this nor anything that is asked later goes on after `until`.
    pub fn connect(
        home: Home,
        build: Build,
        idle: Option<Duration>,
        until: Option<Instant>,
    ) -> Result<Self, ConnectError> {
        home.prepare()?;
        let line = open(&home, &build, idle, Within::new(ANSWER, until))?;
        Ok(Self {
            line,
            home,
            build,
            idle,
            until,
        })
    }

    /// Connects only when a daemon of this build runs. One of another build
    /// stops when it is asked.
    pub fn running(home: Home, build: Build) -> Result<Option<Self>, ConnectError> {
        let line = greet(&home, &build, None, Within::new(GREETING, None))?;
        Ok(line.map(|line| Self {
            line,
            home,
            build,
            idle: None,
            until: None,
        }))
    }

    /// Sends a request and waits for its reply. A daemon that stopped just
    /// before is started again.
    pub fn ask(&mut self, request: &Request) -> Result<Reply, ConnectError> {
        self.ask_within(request, None)
    }

    /// The same, for one who waits only so long, also for a daemon that has to
    /// be started again. The daemon goes on after it, and what it finds is
    /// there for the next request.
    pub fn ask_within(
        &mut self,
        request: &Request,
        within: Option<Duration>,
    ) -> Result<Reply, ConnectError> {
        let waits = match request {
            Request::Read(read) => match read.question.verb {
                Verb::Tail { wait_ms, .. } => Duration::from_millis(wait_ms),
                _ => Duration::ZERO,
            },
            _ => Duration::ZERO,
        };
        let time = within.unwrap_or(ANSWER.saturating_add(waits));
        let within = Within::new(time, self.until);
        if let Some(reply) = exchange(&mut self.line, request, within)? {
            return Ok(reply);
        }
        self.line = open(&self.home, &self.build, self.idle, within)?;
        exchange(&mut self.line, request, within)?.ok_or(ConnectError::Ended)
    }

    /// Asks for the handles of things that were printed. An account whose
    /// address a node gave for one of the names in `resolved` keeps that name.
    pub fn mint(
        &mut self,
        session: &str,
        chain: ChainId,
        things: Vec<Thing>,
        resolved: Vec<ResolvedName>,
    ) -> Result<Vec<String>, ConnectError> {
        // A name is kept also when the answer prints no handle: its account can
        // have one from before.
        if things.is_empty() && resolved.is_empty() {
            return Ok(Vec::new());
        }
        let count = things.len();
        let request = Request::Mint {
            session: session.into(),
            chain,
            things,
            resolved,
        };
        match self.ask_within(&request, Some(AT_ONCE))? {
            Reply::Minted(handles) if handles.len() == count => Ok(handles),
            _ => Err(ConnectError::Ended),
        }
    }
}

/// Sends one line and reads one. `None` is a line that was closed.
fn exchange(
    line: &mut Wire,
    request: &Request,
    within: Within,
) -> Result<Option<Reply>, ConnectError> {
    let mut bytes = serde_json::to_vec(request).map_err(io::Error::from)?;
    if bytes.len() > MAX_REQUEST {
        return Err(ConnectError::TooLong(bytes.len()));
    }
    bytes.push(b'\n');
    let sent = line.write(&bytes, within.left()?);
    let left = within.left()?;
    match sent.and_then(|()| line.read(MAX_REPLY, left)) {
        Ok(None) => Ok(None),
        Ok(Some(reply)) => Ok(Some(
            serde_json::from_slice(&reply).map_err(io::Error::from)?,
        )),
        Err(error) => match error.kind() {
            io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::NotConnected => Ok(None),
            io::ErrorKind::TimedOut => Err(within.late()),
            _ => Err(error.into()),
        },
    }
}

/// A line to a daemon of this build, when one answers.
fn greet(
    home: &Home,
    build: &Build,
    idle: Option<Duration>,
    within: Within,
) -> Result<Option<Wire>, ConnectError> {
    let within = within.step(GREETING);
    let stream = match connected(home, within)? {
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
    Ok(match exchange(&mut line, &hello, within)? {
        Some(Reply::Welcome) => Some(line),
        _ => None,
    })
}

/// Connects to the socket. A daemon with too many waiting before its door
/// holds up the call itself, and that has no limit of its own.
fn connected(home: &Home, within: Within) -> Result<io::Result<UnixStream>, ConnectError> {
    let (send, connected) = mpsc::channel();
    let socket = home.socket();
    thread::spawn(move || send.send(UnixStream::connect(socket)));
    connected
        .recv_timeout(within.left()?)
        .map_err(|_| within.late())
}

fn open(
    home: &Home,
    build: &Build,
    idle: Option<Duration>,
    within: Within,
) -> Result<Wire, ConnectError> {
    if let Some(line) = greet(home, build, idle, within)? {
        return Ok(line);
    }
    // One client starts a daemon, and the others find it when they get the
    // lock.
    let lock = fs::File::create(home.start_lock())?;
    while let Err(error) = lock.try_lock() {
        match error {
            fs::TryLockError::WouldBlock => thread::sleep(AGAIN.min(within.left()?)),
            fs::TryLockError::Error(error) => return Err(error.into()),
        }
    }
    if let Some(line) = greet(home, build, idle, within)? {
        return Ok(line);
    }
    let mut daemon = start(home, build)?;
    let starting = within.step(START);
    loop {
        if let Some(line) = greet(home, build, idle, within)? {
            return Ok(line);
        }
        let ended = daemon.try_wait()?.is_some();
        if !ended {
            within.left()?;
        }
        if ended || starting.left().is_err() {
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
