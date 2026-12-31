//! The told path: the nodes whose word is taken, and an engine for each.
//!
//! Nothing here reaches the checked state of the other path, and nothing
//! there reads what is kept here (ADR 0014).

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use alloy_primitives::Address;
use ethm_providers::{
    AbiLookup, ChainError, ChainId, EnsUniversal, Failure, GivenAbi, Labels, LiveWeb,
    LocalArtifacts, MAINNET, NameProvider, NodeChoice, Rpc, RpcFailure, Sourcify, ToldCache, Web,
};
use ethm_query::{Answer, Asked, Engine, HandleError, Handles, Meant, QueryError, Sources, Target};

use crate::{
    home::Home,
    protocol::{Failed, FailedKind, GivenFile, NodeLine, Query, Question, Thing},
    server::{MAX_STATES, held},
    session::{Session, usage},
};

/// Everybody whose word the daemon takes.
pub(crate) struct Told {
    home: Home,
    nodes: Mutex<BTreeMap<NodeChoice, Arc<Node>>>,
    engines: Mutex<BTreeMap<Place, Arc<Engine>>>,
}

/// Where a question comes from. What an engine learned from the artifacts of
/// one project says nothing in another one, and each one keeps to the node
/// that it asks for ENS.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Place {
    node: NodeChoice,
    ens: Option<NodeChoice>,
    project: Option<PathBuf>,
}

/// A node on its chain, and how everybody else is reached beside it.
struct Node {
    chain: ChainId,
    rpc: Arc<Rpc>,
    web: Arc<dyn Web>,
    is_recorded: bool,
}

impl Told {
    pub(crate) fn new(home: Home) -> Self {
        Self {
            home,
            nodes: Mutex::default(),
            engines: Mutex::default(),
        }
    }

    pub(crate) fn chain_of(&self, node: &NodeChoice) -> Result<ChainId, Failed> {
        Ok(self.node(node)?.chain)
    }

    /// The nodes that are in use.
    pub(crate) fn nodes(&self) -> Vec<NodeLine> {
        let line = |node: &Arc<Node>| NodeLine {
            chain: node.chain,
            node: node.rpc.node(),
        };
        let mut nodes: Vec<NodeLine> = held(&self.nodes).values().map(line).collect();
        nodes.sort();
        nodes.dedup();
        nodes
    }

    pub(crate) fn answer(&self, query: &Query, session: &Mutex<Session>) -> Result<Answer, Failed> {
        let within = query.within_ms.map(Duration::from_millis);
        let until = within.map(|within| Instant::now() + within);
        let node = self.node(&query.node)?;
        let own = self.home.labels(node.chain);
        let labels = Labels::open(node.chain.0, Some(&own), query.project.as_deref())
            .map_err(|error| usage(error.to_string()))?;
        let engine = self.engine(query, &node)?.with_labels(labels);
        let asked = Asked {
            at: query.at,
            handles: &OfSession {
                session,
                chain: node.chain,
            },
            until,
        };
        let answer = match &query.question {
            Question::Show(target) => {
                let target = Target::read(target).map_err(usage)?;
                engine.show(&target, &asked)
            }
            Question::Block => engine.show(&Target::Block(query.at), &asked),
            Question::Call(calls) => engine.call(calls, &asked),
        };
        answer.map_err(Failed::from)
    }

    fn node(&self, choice: &NodeChoice) -> Result<Arc<Node>, Failed> {
        if let Some(known) = held(&self.nodes).get(choice) {
            return Ok(known.clone());
        }
        let recording = choice.recording()?;
        let is_recorded = recording.is_some();
        let (profile, rpc, web): (_, _, Arc<dyn Web>) = match recording {
            Some(recording) => {
                let (profile, rpc) = choice.open_over(recording.clone(), None)?;
                (profile, rpc, recording)
            }
            None => {
                let (profile, rpc) = choice.open(Some(ToldCache::new(self.home.told())))?;
                (profile, rpc, Arc::new(LiveWeb))
            }
        };
        let node = Arc::new(Node {
            chain: ChainId(profile.chain_id),
            rpc: Arc::new(rpc),
            web,
            is_recorded,
        });
        // A node of one's own can be started again on another chain.
        if node.rpc.is_public() {
            let mut nodes = held(&self.nodes);
            make_room(&mut nodes);
            nodes.insert(choice.clone(), node.clone());
        }
        Ok(node)
    }

    fn engine(&self, query: &Query, node: &Node) -> Result<Arc<Engine>, Failed> {
        let place = Place {
            node: query.node.clone(),
            ens: query.ens.clone(),
            project: query.project.clone(),
        };
        // An ABI that was given is for one command, and so is what it names.
        if !query.abis.is_empty() {
            let given = query.abis.iter().map(given_abi);
            let given = given.collect::<Result<_, _>>()?;
            let ens = self.ens(query, node);
            return Ok(Arc::new(self.open(query, node, given, ens)));
        }
        if let Some(known) = held(&self.engines).get(&place) {
            return Ok(known.clone());
        }
        let ens = self.ens(query, node);
        // The node for ENS may only be away for a moment.
        let has_all = ens.is_some() || query.ens.is_none();
        let engine = Arc::new(self.open(query, node, Vec::new(), ens));
        if node.rpc.is_public() && has_all {
            let mut engines = held(&self.engines);
            make_room(&mut engines);
            engines.insert(place, engine.clone());
        }
        Ok(engine)
    }

    fn open(
        &self,
        query: &Query,
        node: &Node,
        given: Vec<GivenAbi>,
        ens: Option<Arc<dyn NameProvider>>,
    ) -> Engine {
        let project = query.project.as_deref();
        let cache = (!node.is_recorded).then(|| ToldCache::new(self.home.told()));
        Engine::new(Sources {
            chain: node.chain.profile(),
            rpc: node.rpc.clone(),
            abis: Arc::new(AbiLookup::new(
                given,
                project.map(LocalArtifacts::new),
                vec![Box::new(Sourcify::over(node.web.clone()))],
                cache,
            )),
            // Those of each command are read when it is asked.
            labels: Labels::default(),
            ens,
        })
    }

    /// ENS is on mainnet, whatever the question is about.
    fn ens(&self, query: &Query, node: &Node) -> Option<Arc<dyn NameProvider>> {
        let rpc = match node.chain.0 == MAINNET.chain_id {
            true => node.rpc.clone(),
            // A recording has what was asked of its own node alone.
            false if node.is_recorded => return None,
            false => self.node(query.ens.as_ref()?).ok()?.rpc.clone(),
        };
        Some(Arc::new(EnsUniversal::over(rpc, node.web.clone())))
    }
}

/// Lets go of those that nobody uses when there are too many.
fn make_room<K: Ord, V>(held: &mut BTreeMap<K, Arc<V>>) {
    if held.len() >= MAX_STATES {
        held.retain(|_, one| Arc::strong_count(one) > 1);
    }
}

fn given_abi(file: &GivenFile) -> Result<GivenAbi, Failed> {
    let name = Path::new(&file.name).file_name().unwrap_or_default();
    GivenAbi::read(&name.to_string_lossy(), &file.bytes).map_err(|error| usage(error.to_string()))
}

/// The handles of a session on one chain.
struct OfSession<'a> {
    session: &'a Mutex<Session>,
    chain: ChainId,
}

impl Handles for OfSession<'_> {
    fn resolve(&self, handle: &str) -> Result<Meant, HandleError> {
        let thing = held(self.session).resolve(handle, self.chain);
        match thing {
            Ok(Thing::Account(account)) => Ok(Meant::Account(account)),
            Ok(Thing::Transaction(hash)) => Ok(Meant::Transaction(hash)),
            Ok(Thing::View(view)) => Ok(Meant::View(view)),
            Ok(Thing::Write(_)) => Err(HandleError::Wrong(format!(
                "{handle} is a write, and `ethm inspect {handle}` has what is behind it"
            ))),
            Err(failed) if failed.kind == FailedKind::RefExpired => {
                Err(HandleError::Gone(failed.message))
            }
            Err(failed) => Err(HandleError::Wrong(failed.message)),
        }
    }

    fn accounts(&self) -> Vec<Address> {
        held(self.session).accounts(self.chain)
    }
}

impl From<RpcFailure> for Failed {
    fn from(failure: RpcFailure) -> Self {
        let kind = match failure.failure {
            Failure::TooOld => FailedKind::TooOld,
            Failure::RateLimited => FailedKind::Busy,
            Failure::Unreachable(_) => FailedKind::Unreached,
            Failure::Unsupported | Failure::RangeTooWide | Failure::Refused(_) => {
                FailedKind::Missing
            }
        };
        Self {
            kind,
            message: failure.to_string(),
        }
    }
}

impl From<ChainError> for Failed {
    fn from(error: ChainError) -> Self {
        let kind = match error {
            ChainError::Node(failure) => return failure.into(),
            _ => FailedKind::Usage,
        };
        Self {
            kind,
            message: error.to_string(),
        }
    }
}

impl From<QueryError> for Failed {
    fn from(error: QueryError) -> Self {
        let kind = match error {
            QueryError::Node(failure) => return failure.into(),
            QueryError::Usage(_) | QueryError::Handle(HandleError::Wrong(_)) => FailedKind::Usage,
            QueryError::Handle(HandleError::Gone(_)) => FailedKind::RefExpired,
            QueryError::NoAddress(_) => FailedKind::NoName,
            QueryError::Provider(_) => FailedKind::Unreached,
        };
        Self {
            kind,
            message: error.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use ethm_providers::{Recording, ReplayRpc};

    use super::*;

    fn choice(chain_id: u64, url: &str) -> NodeChoice {
        NodeChoice::new(Some(ChainId(chain_id)), Some(url), |_| None).unwrap()
    }

    /// A daemon whose live nodes answer from recordings.
    fn told(nodes: &[(&NodeChoice, &str)]) -> Told {
        let told = Told::new(Home::at(&std::env::temp_dir().join("ethm-told-test")));
        for (choice, name) in nodes {
            let file = format!(
                "{}/../../fixtures/rpc/{name}.json",
                env!("CARGO_MANIFEST_DIR")
            );
            let recording: Recording =
                serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
            let chain = ChainId(recording.chain_id);
            let replay = Arc::new(ReplayRpc::new(recording));
            let node = Node {
                chain,
                rpc: Arc::new(Rpc::new(replay.clone(), None)),
                web: replay,
                is_recorded: false,
            };
            held(&told.nodes).insert((*choice).clone(), Arc::new(node));
        }
        told
    }

    /// Two sessions on one daemon can name another node for ENS each. The one
    /// that came second is not answered by the first one's.
    #[test]
    fn an_engine_keeps_to_the_node_that_it_was_opened_with_for_ens() {
        let base = choice(8453, "https://base.example");
        let [one, two] =
            ["https://one.example", "https://two.example"].map(|url| choice(MAINNET.chain_id, url));
        let told = told(&[
            (&base, "base-show"),
            (&one, "mainnet-names"),
            (&two, "mainnet-names"),
        ]);
        let node = told.node(&base).unwrap();
        let engine = |ens: Option<&NodeChoice>, project: Option<&str>| {
            let query = Query {
                session: "default".into(),
                node: base.clone(),
                ens: ens.cloned(),
                at: ethm_providers::BlockRef::Latest,
                abis: Vec::new(),
                project: project.map(PathBuf::from),
                within_ms: None,
                question: Question::Block,
            };
            told.engine(&query, &node).unwrap()
        };
        let first = engine(Some(&one), None);
        assert!(Arc::ptr_eq(&first, &engine(Some(&one), None)));
        for other in [
            engine(Some(&two), None),
            engine(None, None),
            engine(Some(&one), Some("/a")),
        ] {
            assert!(!Arc::ptr_eq(&first, &other));
        }
        assert!(Arc::ptr_eq(&first, &engine(Some(&one), None)));
    }
}
