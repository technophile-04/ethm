//! The daemon's end: one per user, and a thread for each line.

use std::{
    collections::HashMap,
    fs, io,
    io::{BufRead, BufReader, Read as _, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    process,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

use ethm_state::{
    BeaconLightClient, FixtureBackend, Network, RecordedHead, RpcUntrusted, Sourcify, State,
    StateError, Store, TrustedHead, VerifiedRpc, in_parallel,
};

use crate::{
    answer::{Reader, line},
    home::Home,
    protocol::{
        Endpoints, Failed, FailedKind, NetworkLine, PROTOCOL, Read, Reply, Request, SessionLine,
        Status,
    },
    session::{Session, check_name, usage},
};

/// How long a daemon with nothing to do stays when nobody says otherwise.
const IDLE: Duration = Duration::from_secs(60 * 60);
/// How long a new daemon waits for the one before it to end.
const TAKE_OVER: Duration = Duration::from_secs(5);
/// How long a daemon that stops waits for the requests it is answering.
/// Their clients ask the next daemon when it does not get to them.
const DRAIN: Duration = Duration::from_secs(2);
/// The longest request. It can hold Layout Files.
const MAX_REQUEST: u64 = 64 << 20;

/// Why a daemon did not run.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// A file or the socket could not be used.
    #[error("{0}")]
    Io(#[from] io::Error),
    /// Another daemon of this user runs and does not stop.
    #[error("another daemon is running")]
    Running,
}

/// Runs the daemon until it is told to stop, a client of another build
/// arrives, or it was idle for too long.
///
/// `build` is [`Build::id`](crate::Build::id) of this binary.
pub fn serve(home: Home, build: &str) -> Result<(), ServeError> {
    home.prepare()?;
    // Held until the process ends, however it ends.
    let lock = fs::File::create(home.run_lock())?;
    let until = Instant::now() + TAKE_OVER;
    while lock.try_lock().is_err() {
        if Instant::now() > until {
            return Err(ServeError::Running);
        }
        thread::sleep(Duration::from_millis(5));
    }
    let socket = home.socket();
    // Whoever left it there no longer holds the lock.
    let _ = fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;

    let server = Arc::new(Server {
        home,
        build: build.into(),
        started: Instant::now(),
        life: Mutex::new(Life {
            limit: IDLE,
            used: Instant::now(),
            busy: 0,
            stopping: false,
        }),
        changed: Condvar::new(),
        sessions: Mutex::default(),
        states: Mutex::default(),
    });
    let watch = server.clone();
    thread::spawn(move || watch.stop_when_idle());
    for stream in listener.incoming() {
        if server.life().stopping {
            break;
        }
        let Ok(stream) = stream else { continue };
        let server = server.clone();
        thread::spawn(move || server.converse(stream));
    }
    // New clients start the next daemon, which waits for the lock.
    fs::remove_file(&socket)?;
    drop(listener);
    server.drain();
    Ok(())
}

/// When to stop.
struct Life {
    /// Zero is for ever.
    limit: Duration,
    used: Instant,
    /// Requests being answered.
    busy: usize,
    stopping: bool,
}

struct Server {
    home: Home,
    build: String,
    started: Instant,
    life: Mutex<Life>,
    changed: Condvar,
    sessions: Mutex<HashMap<String, Arc<Mutex<Session>>>>,
    states: Mutex<HashMap<(Network, Endpoints), Arc<State>>>,
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Server {
    fn life(&self) -> MutexGuard<'_, Life> {
        held(&self.life)
    }

    // --- Lifetime ---

    fn stop_when_idle(&self) {
        let mut life = self.life();
        while !life.stopping {
            let left = life.limit.saturating_sub(life.used.elapsed());
            if life.limit.is_zero() || life.busy > 0 {
                life = self
                    .changed
                    .wait(life)
                    .unwrap_or_else(PoisonError::into_inner);
            } else if left.is_zero() {
                drop(life);
                self.stop();
                return;
            } else {
                life = self
                    .changed
                    .wait_timeout(life, left)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
        }
    }

    fn stop(&self) {
        self.life().stopping = true;
        self.changed.notify_all();
        // The listener waits for a client, so it gets one.
        let _ = UnixStream::connect(self.home.socket());
    }

    fn drain(&self) {
        let until = Instant::now() + DRAIN;
        let mut life = self.life();
        while life.busy > 0 {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            life = self
                .changed
                .wait_timeout(life, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Counts a request in or out.
    fn busy(&self, more: bool) {
        let mut life = self.life();
        life.busy = if more { life.busy + 1 } else { life.busy - 1 };
        life.used = Instant::now();
        drop(life);
        self.changed.notify_all();
    }

    // --- One line ---

    fn converse(&self, stream: UnixStream) {
        let mut line = BufReader::new(stream);
        let mut greeted = false;
        while let Some(request) = next(&mut line) {
            self.busy(true);
            let (reply, stop) = match request {
                Ok(Request::Hello {
                    protocol,
                    build,
                    idle_ms,
                }) => {
                    greeted = protocol == PROTOCOL && build == self.build;
                    if greeted {
                        if let Some(idle) = idle_ms {
                            self.life().limit = Duration::from_millis(idle);
                        }
                        (Reply::Welcome, false)
                    } else {
                        (Reply::Mismatch, true)
                    }
                }
                // Whoever cannot say hello in these words is another build.
                Err(_) if !greeted => (Reply::Mismatch, true),
                Err(error) => (Reply::Failed(internal(&error.to_string())), false),
                Ok(_) if !greeted => (Reply::Mismatch, true),
                Ok(Request::Stop) => (Reply::Stopped, true),
                Ok(request) => {
                    let answer = catch_unwind(AssertUnwindSafe(|| self.answer(request)));
                    let reply = answer
                        .unwrap_or_else(|_| {
                            Err(internal("the daemon hit a bug, and its log says where"))
                        })
                        .unwrap_or_else(Reply::Failed);
                    (reply, false)
                }
            };
            let mut bytes = serde_json::to_vec(&reply).unwrap_or_else(|error| {
                serde_json::to_vec(&Reply::Failed(internal(&error.to_string()))).unwrap_or_default()
            });
            bytes.push(b'\n');
            let sent = line.get_mut().write_all(&bytes);
            if stop {
                self.stop();
            }
            self.busy(false);
            if stop || sent.is_err() {
                return;
            }
        }
    }

    fn answer(&self, request: Request) -> Result<Reply, Failed> {
        match request {
            Request::Read(read) => {
                let session = self.session(&read.session)?;
                let state = self.state(&read)?;
                let reply = Reader::new(&state, &session, &read)?.answer();
                self.save(&read.session, &session)?;
                reply
            }
            Request::Mint {
                session: name,
                network,
                things,
            } => {
                let session = self.session(&name)?;
                let handles = held(&session).mint(network, things);
                self.save(&name, &session)?;
                Ok(Reply::Minted(handles))
            }
            Request::Status => Ok(Reply::Status(Box::new(self.status()))),
            Request::Hello { .. } | Request::Stop => Err(internal("not a question")),
        }
    }

    fn session(&self, name: &str) -> Result<Arc<Mutex<Session>>, Failed> {
        check_name(name)?;
        Ok(held(&self.sessions)
            .entry(name.into())
            .or_insert_with(|| Arc::new(Mutex::new(Session::open(&self.home.session(name)))))
            .clone())
    }

    fn save(&self, name: &str, session: &Mutex<Session>) -> Result<(), Failed> {
        held(session)
            .save(&self.home.session(name))
            .map_err(|error| internal(&format!("the session was not saved: {error}")))
    }

    // --- Networks ---

    fn state(&self, read: &Read) -> Result<Arc<State>, Failed> {
        let key = (read.network, read.endpoints.clone());
        if let Some(known) = held(&self.states).get(&key) {
            return Ok(known.clone());
        }
        // Opening sends nothing, so two clients at once cost nothing.
        let state = Arc::new(open(
            &self.home.network(read.network),
            read.network,
            &read.endpoints,
        )?);
        Ok(held(&self.states).entry(key).or_insert(state).clone())
    }

    fn status(&self) -> Status {
        let mut sessions: Vec<SessionLine> = held(&self.sessions)
            .iter()
            .map(|(name, session)| SessionLine {
                name: name.clone(),
                handles: held(session).handles(),
            })
            .collect();
        sessions.sort_by(|one, other| one.name.cmp(&other.name));
        let mut states: Vec<_> = held(&self.states)
            .iter()
            .map(|(key, state)| (key.clone(), state.clone()))
            .collect();
        states.sort_by(|(one, _), (other, _)| one.cmp(other));
        let networks = in_parallel(&states, |((network, _), state)| {
            let head = state.head();
            NetworkLine {
                network: *network,
                backend: state.capabilities().name,
                problem: head.as_ref().ok().and_then(|head| head.problem.clone()),
                head: head
                    .map(|head| line(&head, &head.latest, head.trusted))
                    .map_err(|error| error.to_string()),
                trust: state.trust(),
                store: state.store_size(),
            }
        });
        Status {
            protocol: PROTOCOL,
            build: self.build.clone(),
            pid: process::id(),
            uptime: self.started.elapsed().as_secs(),
            idle_ms: self.life().limit.as_millis() as u64,
            sessions,
            networks,
        }
    }
}

fn internal(message: &str) -> Failed {
    Failed {
        kind: FailedKind::Internal,
        message: message.into(),
    }
}

/// The next request, or `None` when the client is gone.
fn next(line: &mut BufReader<UnixStream>) -> Option<serde_json::Result<Request>> {
    let mut bytes = Vec::new();
    line.by_ref()
        .take(MAX_REQUEST)
        .read_until(b'\n', &mut bytes)
        .ok()
        .filter(|read| *read > 0)?;
    Some(serde_json::from_slice(&bytes))
}

/// Opens a network with the user's endpoints, or its default ones.
fn open(cache: &Path, network: Network, endpoints: &Endpoints) -> Result<State, Failed> {
    let defaults = network.config();
    let store = Store::new(cache);
    let rpc = endpoints.rpc.as_deref().unwrap_or(defaults.rpc_url);
    if let Some(recording) = rpc.strip_prefix("fixture:") {
        let recording = Arc::new(FixtureBackend::open(recording).map_err(StateError::from)?);
        let trust: Arc<dyn TrustedHead> = match endpoints.beacon.as_deref() {
            Some("none") => Arc::new(RpcUntrusted),
            _ => Arc::new(RecordedHead(recording.clone())),
        };
        return Ok(State::new(
            network,
            recording.clone(),
            trust,
            recording,
            store,
        ));
    }
    let beacon = match endpoints.beacon.as_deref() {
        Some("none") => None,
        beacon => Some(beacon.unwrap_or(defaults.beacon_url)),
    };
    for url in [Some(rpc), endpoints.bal_rpc.as_deref(), beacon]
        .into_iter()
        .flatten()
    {
        if !url.starts_with("http://") && !url.starts_with("https://") {
            // The rest of it may be a key.
            return Err(usage("an endpoint is an http:// or https:// URL"));
        }
    }
    let trust: Arc<dyn TrustedHead> = match beacon {
        Some(beacon) => Arc::new(BeaconLightClient::new(
            network,
            beacon,
            endpoints.checkpoint,
            store.clone(),
        )),
        None => Arc::new(RpcUntrusted),
    };
    Ok(State::new(
        network,
        Arc::new(VerifiedRpc::new(network, rpc, endpoints.bal_rpc.as_deref())),
        trust,
        Arc::new(Sourcify::default()),
        store,
    ))
}
