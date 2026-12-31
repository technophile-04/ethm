//! The daemon's end: one per user, and a thread for each line.

use std::{
    collections::{BTreeMap, HashMap},
    fs, io,
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    panic::{AssertUnwindSafe, catch_unwind},
    process,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

use ethm_registry::{Getters, Pinned, Registry};
use ethm_state::{Endpoints, Network, OpenError, in_parallel};

use crate::{
    answer::{Answered, Chain, Reader, line},
    home::Home,
    protocol::{
        Failed, FailedKind, NetworkLine, PROTOCOL, Read, RegistryAt, RegistryLine, Reply, Request,
        SessionLine, Status,
    },
    session::{Note, Session, check_name, usage},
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
/// Networks in memory, each with its own endpoints, and registries.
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
        networks: Mutex::default(),
        registries: Mutex::default(),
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
    networks: Mutex<BTreeMap<Source, Arc<Chain>>>,
    registries: Mutex<BTreeMap<RegistryAt, Arc<Registry>>>,
}

/// Where a user reads a network. Everyone who reads it there shares what was
/// fetched, whatever registry each of them uses.
type Source = (Network, Endpoints);

/// A registry as it is now. One that gives no answer takes names away and
/// nothing else, and then the second value says why.
fn pinned(registry: Option<&Registry>) -> Result<(Option<Arc<Pinned>>, Option<String>), Failed> {
    match registry.map(Registry::pinned).transpose() {
        Ok(pinned) => Ok((pinned, None)),
        Err(error) if error.is_missing() => Ok((None, Some(error.to_string()))),
        Err(error) => Err(Failed {
            kind: FailedKind::Check,
            message: error.to_string(),
        }),
    }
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
                let chain = self.chain(&read)?;
                let registry = self.registry(&read)?;
                let registry = pinned(registry.as_deref())?;
                let (reply, notes) = answered(&chain, &session, &read, registry)?;
                let reply = encode(&reply)?;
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

    fn chain(&self, read: &Read) -> Result<Arc<Chain>, Failed> {
        let key = (read.network, read.endpoints.clone());
        if let Some(known) = held(&self.networks).get(&key) {
            return Ok(known.clone());
        }
        // Opening sends nothing, so two clients at once cost nothing.
        let cache = self.home.network(read.network);
        let state = read
            .endpoints
            .open(read.network, &cache)
            .map_err(|error| match error {
                OpenError::Url => usage(error.to_string()),
                OpenError::Recording(_) => Failed {
                    kind: FailedKind::Missing,
                    message: error.to_string(),
                },
            })?;
        let chain = Chain {
            state,
            getters: Getters::default(),
        };
        let mut networks = held(&self.networks);
        if networks.len() >= MAX_STATES {
            networks.retain(|_, one| Arc::strong_count(one) > 1);
        }
        Ok(networks.entry(key).or_insert(Arc::new(chain)).clone())
    }

    fn registry(&self, read: &Read) -> Result<Option<Arc<Registry>>, Failed> {
        let Some(key) = &read.registry else {
            return Ok(None);
        };
        let mut registries = held(&self.registries);
        if let Some(known) = registries.get(key) {
            return Ok(Some(known.clone()));
        }
        // This reads nothing yet, and what can be wrong is the address.
        let registry = Registry::open(&key.at, key.root, &self.home.registry())
            .map_err(|error| usage(error.to_string()))?;
        if registries.len() >= MAX_STATES {
            registries.retain(|_, one| Arc::strong_count(one) > 1);
        }
        let registry = Arc::new(registry);
        registries.insert(key.clone(), registry.clone());
        Ok(Some(registry))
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
        let open: Vec<_> = held(&self.networks)
            .iter()
            .map(|((network, _), chain)| (*network, chain.clone()))
            .collect();
        let networks = in_parallel(&open, |(network, chain)| {
            let state = &chain.state;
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
        let open: Vec<_> = held(&self.registries).values().cloned().collect();
        let registries = in_parallel(&open, |registry| RegistryLine {
            name: registry.name(),
            snapshot: registry
                .pinned()
                .map(|pinned| pinned.snapshot().id())
                .map_err(|error| error.to_string()),
            vouched: registry.is_vouched(),
        });
        Status {
            protocol: PROTOCOL,
            build: self.build.clone(),
            pid: process::id(),
            uptime: self.started.elapsed().as_secs(),
            idle_ms: self.life().limit.as_millis() as u64,
            sessions,
            networks,
            registries,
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

/// The reply to one read, and what its session is to remember.
///
/// The answer comes with what was wrong with the head it was held against.
/// To look again could take a request, and could fail an answer that is here
/// already.
fn answered(
    chain: &Chain,
    session: &Mutex<Session>,
    read: &Read,
    (registry, no_registry): (Option<Arc<Pinned>>, Option<String>),
) -> Result<(Reply, Vec<Note>), Failed> {
    chain.state.begin();
    let reader = Reader::new(chain, session, read, registry, no_registry)?;
    let Answered {
        answer,
        problem,
        notes,
    } = reader.answer()?;
    Ok((Reply::Answer { answer, problem }, notes))
}

#[cfg(test)]
mod tests {
    use std::{
        path::Path,
        sync::atomic::{AtomicUsize, Ordering},
        thread::{self, ThreadId},
    };

    use alloy_primitives::{Address, U256, address};
    use ethm_state::{
        Anchor, BackendError, BlockId, FixtureBackend, HeadTrust, RecordedHead, State, Store,
        TrustError, TrustedHead, VerifiedRpc,
    };
    use ethm_views::Outcome;

    use super::*;
    use crate::protocol::{
        Answer, Baseline, Card, Shown, SourceWant, Standing, Target, Verb, Viewed, Why,
    };
    use crate::replay::{self, DEPOSITED, DevNode, SET, Scratch, WETH};

    /// The proxy that the recording is about.
    const PROXY: Address = address!("d5cb9e7e2ddf90c8ff2cff47bbd5cca9a4ddfe1d");

    /// The heads of a recording, asked for `most` times and then refused.
    struct Leaving {
        heads: RecordedHead,
        asked: AtomicUsize,
        most: AtomicUsize,
    }

    impl TrustedHead for Leaving {
        fn anchor(&self) -> Result<Option<Anchor>, TrustError> {
            let asked = self.asked.fetch_add(1, Ordering::Relaxed);
            if asked < self.most.load(Ordering::Relaxed) {
                return self.heads.anchor();
            }
            Err(TrustError::Refused {
                what: "a head",
                why: "it was asked for after the answer".into(),
            })
        }

        fn trust(&self) -> HeadTrust {
            self.heads.trust()
        }
    }

    /// The heads of a recording for one thread. Every other one is told that
    /// the source is away.
    struct OnlyFor {
        heads: RecordedHead,
        thread: ThreadId,
    }

    impl TrustedHead for OnlyFor {
        fn anchor(&self) -> Result<Option<Anchor>, TrustError> {
            if thread::current().id() == self.thread {
                return self.heads.anchor();
            }
            Err(TrustError::Backend(BackendError::Unreachable {
                endpoint: "the beacon node".into(),
                problem: "HTTP 429".into(),
            }))
        }

        fn trust(&self) -> HeadTrust {
            self.heads.trust()
        }
    }

    fn recording() -> Arc<FixtureBackend> {
        let dir = "../../fixtures/chains/hoodi-upgrade";
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(dir);
        Arc::new(FixtureBackend::open(dir, Network::Hoodi).unwrap())
    }

    fn over(chain: Arc<FixtureBackend>, trust: Arc<dyn TrustedHead>) -> Chain {
        let nowhere = Store::new("/nowhere");
        Chain {
            state: State::new(Network::Hoodi, chain.clone(), trust, chain, nowhere),
            getters: Getters::default(),
        }
    }

    /// Asks what the proxy did in the newest block.
    fn tail() -> Read {
        Read {
            session: "test".into(),
            network: Network::Hoodi,
            endpoints: Endpoints::default(),
            registry: None,
            layouts: Vec::new(),
            block: BlockId::Latest,
            delta: Baseline::Ignore,
            verb: Verb::Tail {
                contracts: vec![Target::Account(PROXY)],
                from: None,
                after: None,
                wait_ms: 0,
            },
        }
    }

    /// Two sessions read one network. The trouble that one of them had with
    /// the head is told in its own answer, whatever the other one sees.
    #[test]
    fn the_trouble_with_a_head_is_told_to_who_had_it() {
        let chain = recording();
        let trust = Arc::new(OnlyFor {
            heads: RecordedHead(chain.clone()),
            thread: thread::current().id(),
        });
        let state = over(chain, trust);
        let (session, read) = (Mutex::default(), tail());
        thread::scope(|scope| {
            let troubled = scope.spawn(|| {
                let told = |_: &i32| {
                    let answer = answered(&state, &session, &read, (None, None));
                    matches!(
                        answer.unwrap().0,
                        Reply::Answer {
                            problem: Some(_),
                            ..
                        }
                    )
                };
                (0..200).filter(told).count()
            });
            while !troubled.is_finished() {
                assert_eq!(state.state.head().unwrap().problem, None);
            }
            assert_eq!(troubled.join().unwrap(), 200);
        });
    }

    /// An answer that is ready is sent, whatever becomes of the head.
    #[test]
    fn nobody_asks_for_the_head_after_the_answer() {
        let chain = recording();
        let trust = Arc::new(Leaving {
            heads: RecordedHead(chain.clone()),
            asked: AtomicUsize::new(0),
            most: AtomicUsize::new(usize::MAX),
        });
        let state = over(chain, trust.clone());
        let (session, read) = (Mutex::default(), tail());
        // The second time everything is known, so each time after it asks
        // for the head as often.
        let asks = || {
            let before = trust.asked.load(Ordering::Relaxed);
            Reader::new(&state, &session, &read, None, None)?.answer()?;
            Ok::<_, Failed>(trust.asked.load(Ordering::Relaxed) - before)
        };
        asks().unwrap();
        let takes = asks().unwrap();

        let so_far = trust.asked.load(Ordering::Relaxed);
        trust.most.store(so_far + takes, Ordering::Relaxed);
        let (reply, _) = answered(&state, &session, &read, (None, None)).unwrap();
        assert!(matches!(reply, Reply::Answer { problem: None, .. }));
        // The next one does need the head.
        assert!(answered(&state, &session, &read, (None, None)).is_err());
    }

    // --- A dev node ---

    /// A fork of mainnet on a dev node, read by one who trusts no head. The
    /// source of WETH is a recorded one.
    fn fork(node: &DevNode) -> Chain {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let sources = dir.join("../../fixtures/chains/mainnet-getters");
        let sources = Arc::new(FixtureBackend::open(sources, Network::Mainnet).unwrap());
        let backend = Arc::new(VerifiedRpc::new(Network::Mainnet, node.url(), None));
        let cache = &node.cache.0;
        Chain {
            state: State::untrusted(Network::Mainnet, backend, sources, Store::new(cache)),
            getters: Getters::default(),
        }
    }

    fn weth() -> Target {
        Target::Account(WETH.parse().unwrap())
    }

    fn ask(
        chain: &Chain,
        session: &Mutex<Session>,
        delta: Baseline,
        verb: Verb,
    ) -> Result<Answer, Failed> {
        let read = Read {
            network: Network::Mainnet,
            delta,
            verb,
            ..tail()
        };
        let (reply, notes) = answered(chain, session, &read, (None, None))?;
        held(session).keep(notes, &Scratch::new().0.join("session.json"))?;
        let Reply::Answer { answer, problem } = reply else {
            panic!("{reply:?}");
        };
        let problem = problem.unwrap();
        assert!(problem.contains("anvil/v1.11.0 is a dev node"), "{problem}");
        Ok(answer)
    }

    fn card(chain: &Chain) -> Card {
        let verb = Verb::Show {
            target: weth(),
            check_slots: Vec::new(),
        };
        match ask(chain, &Mutex::default(), Baseline::Ignore, verb) {
            Ok(Answer::Shown(Shown::Contract(card))) => *card,
            other => panic!("{other:?}"),
        }
    }

    fn view(chain: &Chain, session: &Mutex<Session>, delta: Baseline, signature: &str) -> Viewed {
        let verb = Verb::Why(Why::Call {
            contract: weth(),
            signature: signature.into(),
            args: Vec::new(),
        });
        match ask(chain, session, delta, verb) {
            Ok(Answer::Viewed(viewed)) => *viewed,
            other => panic!("{other:?}"),
        }
    }

    fn number(viewed: &Viewed) -> U256 {
        match &viewed.outcome {
            Outcome::Returned(word) => U256::from_be_slice(word),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_fork_is_read_as_it_is_now_and_nothing_of_it_is_checked() {
        for refuses in [false, true] {
            let node = DevNode::start();
            if refuses {
                node.refuse_lists();
            }
            let chain = fork(&node);
            let decimals = |card: &Card| {
                let value = card.values.iter().find(|value| value.label == ["decimals"]);
                U256::from_be_slice(&value.unwrap().value)
            };
            let deposit = U256::from(5u128 * 10u128.pow(18));
            let mut seen = Vec::new();
            for phase in [replay::START, DEPOSITED, SET] {
                node.go(phase);
                let card = card(&chain);
                assert_eq!(card.block.standing, Standing::UntrustedHeader);
                assert!(!card.token.as_ref().unwrap().checked);
                assert_eq!(card.source.as_ref().unwrap().name, "WETH9");
                assert!(card.recent.is_none() && card.layout.is_some());
                let problem = card.recent_problem.as_ref().unwrap();
                assert!(problem.contains("does not serve Change Lists"), "{problem}");

                let supply = view(
                    &chain,
                    &Mutex::default(),
                    Baseline::Ignore,
                    "totalSupply()(uint256)",
                );
                assert!(!supply.checked);
                assert_eq!(number(&supply), card.balance);
                assert!(supply.gap.unwrap().contains("does not serve Change Lists"));
                assert_eq!(supply.moves.len(), usize::from(phase != replay::START));
                seen.push((card.block.hash, card.balance, decimals(&card)));
            }
            let [start, deposited, set] = seen.try_into().unwrap();
            assert_ne!(start.0, deposited.0);
            assert_eq!(deposited.0, set.0);
            assert_eq!([deposited.1, set.1], [start.1 + deposit; 2]);
            assert_eq!([start.2, deposited.2, set.2], [18, 18, 8].map(U256::from));

            let source = Verb::Source {
                contract: weth(),
                want: SourceWant::Files,
            };
            let source = ask(&chain, &Mutex::default(), Baseline::Ignore, source);
            assert!(matches!(source, Ok(Answer::Source(_))), "{source:?}");
            assert_eq!(node.asked("eth_getProof"), 0);
        }
    }

    /// A View is told from where the session last saw it. The block can still
    /// be the same one, and the state another.
    #[test]
    fn a_change_with_no_block_moves_a_view_that_was_seen() {
        let node = DevNode::start();
        let (chain, session) = (fork(&node), Mutex::default());
        let look = || view(&chain, &session, Baseline::Since, "decimals()(uint8)");
        node.go(DEPOSITED);
        assert_eq!(number(&look()), U256::from(18));
        let same = look();
        assert!(same.resumed && same.moves.is_empty() && same.gap.is_none());

        node.go(SET);
        let moved = look();
        assert_eq!(moved.block.hash, same.block.hash);
        assert_eq!(number(&moved), U256::from(8));
        let [step] = moved.moves.as_slice() else {
            panic!("{:?}", moved.moves);
        };
        assert_eq!(step.delta.steps, None);
        assert!(moved.gap.unwrap().contains("without a block"));
    }

    /// The same answer can come from another place, and that is what a View
    /// read.
    #[test]
    fn a_view_that_reads_another_slot_for_the_same_answer_says_so() {
        let node = DevNode::start();
        // Returns the slot that slot 0 names.
        node.runs("0x5f54545f5260205ff3");
        node.stores(1, 7);
        node.stores(2, 7);
        let (chain, session) = (fork(&node), Mutex::default());
        for (looks, named) in [1, 2, 2].into_iter().enumerate() {
            node.stores(0, named);
            let seen = view(&chain, &session, Baseline::Since, "get()(uint256)");
            assert_eq!(number(&seen), U256::from(7));
            // The first look is compared with the block before, and nobody
            // has the Change List in between.
            assert_eq!(seen.gap.is_some(), looks == 0);
            assert!(seen.moves.is_empty());
            let read = |slot| (WETH.parse().unwrap(), U256::from(slot));
            assert_eq!(seen.reads.slots, [read(0), read(named)].into());
        }
    }
}
