//! The daemon's end: one per user, and a thread for each line.

use std::{
    collections::HashMap,
    fs, io,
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
    wire::{MAX_REPLY, MAX_REQUEST, Wire},
};

/// How long a daemon with nothing to do stays when nobody says otherwise.
const IDLE: Duration = Duration::from_secs(60 * 60);
/// How long a new daemon waits for the one before it to end.
const TAKE_OVER: Duration = Duration::from_secs(5);
/// How long a daemon that stops waits for the requests it is answering.
/// Their clients ask the next daemon when it does not get to them.
const DRAIN: Duration = Duration::from_secs(2);
/// How long a new connection may take to say hello.
const GREETING: Duration = Duration::from_secs(10);
/// How long a connection may be silent between two requests. A client that
/// had more to say after it connects again.
const SILENCE: Duration = Duration::from_secs(60);
/// How long a client may take to receive a reply.
const DELIVERY: Duration = Duration::from_secs(30);
/// Connections at one time. More of them wait for their turn.
const MAX_LINES: usize = 128;
/// Sessions in memory. One that is not in use is read from its file again.
const MAX_SESSIONS: usize = 64;
/// Networks in memory, each with its own endpoints.
const MAX_STATES: usize = 8;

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
            lines: 0,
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
        let Some(line) = Seat::wait(&server) else {
            break;
        };
        thread::spawn(move || line.0.converse(stream));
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
    /// Open connections.
    lines: usize,
    stopping: bool,
}

/// A place among the connections, given back when it is dropped.
struct Seat(Arc<Server>);

impl Seat {
    /// Waits for a place. `None` when the daemon stops first.
    fn wait(server: &Arc<Server>) -> Option<Self> {
        let mut life = server.life();
        while life.lines >= MAX_LINES && !life.stopping {
            life = server
                .changed
                .wait(life)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if life.stopping {
            return None;
        }
        life.lines += 1;
        Some(Self(server.clone()))
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        self.0.life().lines -= 1;
        self.0.changed.notify_all();
    }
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
        let mut line = Wire::new(stream);
        let mut greeted = false;
        loop {
            let time = if greeted { SILENCE } else { GREETING };
            // A line that is too long or too slow has no end that could be
            // found again, so nothing more is read after one.
            let Ok(Some(request)) = line.read(MAX_REQUEST, time) else {
                return;
            };
            self.busy(true);
            let (reply, stop) = match serde_json::from_slice(&request) {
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
                        (encode(&Reply::Welcome), false)
                    } else {
                        (encode(&Reply::Mismatch), true)
                    }
                }
                // Whoever cannot say hello in these words is another build.
                Err(_) if !greeted => (encode(&Reply::Mismatch), true),
                Err(error) => (Err(internal(&error.to_string())), false),
                Ok(_) if !greeted => (encode(&Reply::Mismatch), true),
                Ok(Request::Stop) => (encode(&Reply::Stopped), true),
                Ok(request) => {
                    let answer = catch_unwind(AssertUnwindSafe(|| self.answer(request)));
                    let bug = |_| Err(internal("the daemon hit a bug, and its log says where"));
                    (answer.unwrap_or_else(bug), false)
                }
            };
            let bytes = reply
                .or_else(|failed| encode(&Reply::Failed(failed)))
                .unwrap_or_default();
            let sent = line.write(&bytes, DELIVERY);
            if stop {
                self.stop();
            }
            self.busy(false);
            if stop || sent.is_err() {
                return;
            }
        }
    }

    /// The reply to a request, as it is sent. A session moves only when
    /// there is one.
    fn answer(&self, request: Request) -> Result<Vec<u8>, Failed> {
        match request {
            Request::Read(read) => {
                let session = self.session(&read.session)?;
                let state = self.state(&read)?;
                let (answer, notes) = Reader::new(&state, &session, &read)?.answer()?;
                let problem = state.head()?.problem;
                let reply = encode(&Reply::Answer { answer, problem })?;
                held(&session).keep(notes, &self.home.session(&read.session))?;
                Ok(reply)
            }
            Request::Mint {
                session: name,
                network,
                things,
            } => {
                let session = self.session(&name)?;
                let handles = held(&session).mint(network, things);
                held(&session).save(&self.home.session(&name))?;
                encode(&Reply::Minted(handles))
            }
            Request::Status => encode(&Reply::Status(Box::new(self.status()))),
            Request::Hello { .. } | Request::Stop => Err(internal("not a question")),
        }
    }

    fn session(&self, name: &str) -> Result<Arc<Mutex<Session>>, Failed> {
        check_name(name)?;
        let mut sessions = held(&self.sessions);
        if let Some(known) = sessions.get(name) {
            return Ok(known.clone());
        }
        let session = Arc::new(Mutex::new(Session::open(&self.home.session(name))?));
        if sessions.len() >= MAX_SESSIONS {
            // Whoever uses one has a second reference to it.
            sessions.retain(|_, one| Arc::strong_count(one) > 1 || !held(one).is_saved());
        }
        sessions.insert(name.into(), session.clone());
        Ok(session)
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
        let mut states = held(&self.states);
        if states.len() >= MAX_STATES {
            states.retain(|_, one| Arc::strong_count(one) > 1);
        }
        Ok(states.entry(key).or_insert(state).clone())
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

/// A reply as one line.
fn encode(reply: &Reply) -> Result<Vec<u8>, Failed> {
    let mut bytes = serde_json::to_vec(reply).map_err(|error| internal(&error.to_string()))?;
    if bytes.len() > MAX_REPLY {
        return Err(usage(format!(
            "the answer is {} MiB, and at most {} fit: ask for fewer blocks, or for one contract",
            bytes.len() >> 20,
            MAX_REPLY >> 20
        )));
    }
    bytes.push(b'\n');
    Ok(bytes)
}

/// Opens a network with the user's endpoints, or its default ones.
fn open(cache: &Path, network: Network, endpoints: &Endpoints) -> Result<State, Failed> {
    let defaults = network.config();
    let store = Store::new(cache);
    let rpc = endpoints.rpc.as_deref().unwrap_or(defaults.rpc_url);
    if let Some(recording) = rpc.strip_prefix("fixture:") {
        let recording =
            Arc::new(FixtureBackend::open(recording, network).map_err(StateError::from)?);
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
