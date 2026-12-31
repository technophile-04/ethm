//! The layout for the code an account runs.

use std::{
    cmp::Reverse,
    collections::BTreeMap,
    sync::{Arc, Mutex, PoisonError},
};

use alloy_primitives::{Address, B256};
use ethm_core::{HintSet, LayoutSet, Unplaced};
use ethm_eip8317::{ComposeError, Layout, LayoutEnvelope, LayoutPart, PartRole, Strength};
use ethm_providers::in_parallel;
use ethm_state::{
    Block, CodeIdentity, DelegationRules, Listed, Source, SourceMatch, State, StateError,
    StatePoint,
};
use serde_json::json;

use crate::{
    getters::Getters,
    registry::{Candidate, Pinned},
    solc::from_source,
    tree::RegistryError,
};

/// Layouts kept that were made from source. A source can be some megabytes,
/// and is held with each.
const MADE_MOST: usize = 64;

/// A Layout File a reader supplied, with its evidence when there was any.
#[derive(Clone, Debug)]
pub struct Given {
    /// The file.
    pub layout: Layout,
    /// The envelope beside it.
    pub envelope: Option<LayoutEnvelope>,
}

/// Why no layout was chosen.
#[derive(Debug, thiserror::Error)]
pub enum ChooseError {
    /// What an account runs could not be read.
    #[error(transparent)]
    State(#[from] StateError),
    /// The registry served something its snapshot does not have.
    #[error(transparent)]
    Registry(RegistryError),
    /// Several given files are for one account and do not fit together.
    #[error("the given layouts do not fit together: {0}")]
    Given(#[from] ComposeError),
}

/// What stands behind the names of a layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayoutGrade {
    /// The compiler's own layout of source that matches the code exactly.
    Build,
    /// The same for source that matches all but the metadata, so the names
    /// may be another version's.
    PartialSource,
    /// Public read functions that each return one slot unchanged. The layout
    /// has those slots and no others.
    Getter,
    /// Structure that every live write seen agrees with.
    Tested,
    /// A registry says so that the reader gave no root for. Its names may be
    /// anybody's.
    Unvouched,
    /// A file the reader gave.
    Given,
}

/// The layout of the code an account runs.
#[derive(Clone, Debug)]
pub struct Described {
    /// The layout.
    pub layout: Layout,
    /// The evidence for each of its files.
    pub envelopes: Vec<LayoutEnvelope>,
    /// What stands behind the names.
    pub grade: LayoutGrade,
}

/// Chooses layouts for one chain.
///
/// A source repository or a registry that does not answer takes names away
/// and nothing else, so it is not an error here. [`problem`](Self::problem)
/// says it. A registry that answers with other bytes than it published is an
/// error.
///
/// Which code an account runs is asked here too, for the registry has the
/// rules for proxies no standard tells. One answer so has its layouts and its
/// rules from one snapshot, whatever another reader of the chain uses.
pub struct Layouts<'a> {
    state: &'a State,
    given: Vec<Given>,
    registry: Option<Arc<Pinned>>,
    rules: DelegationRules,
    whole: bool,
    getters: Option<&'a Getters>,
    problem: Mutex<Option<String>>,
}

/// What the registry says of the accounts a block wrote to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InRegistry {
    /// Those it has a layout for.
    pub named: Vec<Address>,
    /// Those whose code no node served, so nothing can be said of them.
    pub unread: Vec<Address>,
}

impl<'a> Layouts<'a> {
    /// Chooses among the files in `given` first, then from the registry, and
    /// then from verified source.
    pub fn new(state: &'a State, given: Vec<Given>, registry: Option<Arc<Pinned>>) -> Self {
        Self {
            state,
            given,
            rules: registry
                .as_ref()
                .map_or_else(DelegationRules::default, |pinned| pinned.rules().clone()),
            registry,
            whole: false,
            getters: None,
            problem: Mutex::default(),
        }
    }

    /// The same, but a registry that does not answer is an error, and so is
    /// a block whose state is too old for the node. For a reader that keeps what it finds, and so must not find less today.
    pub fn whole(self) -> Self {
        Self {
            whole: true,
            ..self
        }
    }

    /// The same, and a contract whose code nothing describes is asked itself.
    /// For a reader that waits for one contract. What a job keeps must not
    /// depend on who asked before.
    pub fn asking(self, getters: &'a Getters) -> Self {
        Self {
            getters: Some(getters),
            ..self
        }
    }

    /// Whether an answer can go on without the state of an account. One that
    /// is kept cannot when the whole block is too old for the node.
    fn can_miss(&self, error: &StateError) -> bool {
        error.is_missing() && !(self.whole && error.is_too_old())
    }

    /// Which code an account runs at a point.
    pub fn identity(&self, account: Address, at: StatePoint) -> Result<CodeIdentity, StateError> {
        self.state.code_identity(account, at, &self.rules)
    }

    /// Which code an account runs through a block: see
    /// [`State::code_timeline`].
    pub fn timeline(
        &self,
        account: Address,
        block: &Listed,
    ) -> Result<Vec<(u32, CodeIdentity)>, StateError> {
        self.state.code_timeline(account, block, &self.rules)
    }

    /// The files a reader gave.
    pub fn given(&self) -> &[Given] {
        &self.given
    }

    /// Why some layout could not be looked up, when that happened.
    pub fn problem(&self) -> Option<String> {
        self.problem
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn note(&self, problem: &dyn ToString) {
        *self.problem.lock().unwrap_or_else(PoisonError::into_inner) = Some(problem.to_string());
    }

    /// The verified source of the code with this hash, which `address` has.
    pub fn source_of(
        &self,
        address: Address,
        code_hash: B256,
    ) -> Result<Option<Arc<Source>>, StateError> {
        match self.state.source(address, code_hash) {
            Err(error) if error.is_missing() => {
                self.note(&error);
                Ok(None)
            }
            found => found,
        }
    }

    /// The verified source of the code an account runs. A proxy that cannot
    /// be followed has none: its own source would answer another question.
    pub fn source(&self, identity: &CodeIdentity) -> Result<Option<Arc<Source>>, StateError> {
        match identity.running().filter(|_| identity.has_code()) {
            Some((address, code_hash)) => self.source_of(address, code_hash),
            None => Ok(None),
        }
    }

    /// The places the registry knows for the writes a block leaves without
    /// one, by its recipes and its Key Hints. Each is checked by its hash, so
    /// they are taken from a registry nobody vouches for as well.
    pub fn supplied(&self, open: &Unplaced<'_>) -> Result<HintSet, ChooseError> {
        let Some(registry) = &self.registry else {
            return Ok(HintSet::default());
        };
        match registry.supplied(open) {
            Err(error) if error.is_missing() && !self.whole => {
                self.note(&error);
                Ok(HintSet::default())
            }
            found => found.map_err(ChooseError::Registry),
        }
    }

    /// Whether a given file is for an account and the code it runs. A file
    /// for a proxy and one for its implementation both are.
    fn is_for(&self, given: &Given, identity: &CodeIdentity) -> bool {
        let chain_id = self.state.chain().chain_id();
        let running = identity.running().map(|(_, code_hash)| code_hash);
        [Some(identity.code_hash), running].iter().any(|code| {
            given
                .layout
                .applies(chain_id, identity.account, *code, None)
        })
    }

    /// The accounts a block wrote to that a given file is for.
    ///
    /// A file that is bound to code by `codeHashes` can be for any of them,
    /// so the code of each is looked up, which takes some requests for each.
    /// One whose state is not served is left out.
    pub fn given_in(&self, block: &Listed) -> Result<Vec<Address>, StateError> {
        let chain_id = self.state.chain().chain_id();
        let wrote = block.change_list.accounts().iter();
        let accounts: Vec<Address> = wrote
            .filter(|changed| !changed.storage_changes.is_empty())
            .map(|changed| changed.address)
            .collect();
        let found = in_parallel(&accounts, |account| {
            let located = |given: &&Given| given.layout.located(chain_id, *account, None);
            let mut files = self.given.iter().filter(located).peekable();
            if files.peek().is_none() {
                return Ok(false);
            }
            if files.any(|given| given.layout.code_hashes().is_none()) {
                return Ok(true);
            }
            match self.timeline(*account, block) {
                Ok(steps) => Ok(steps.iter().any(|(_, identity)| {
                    self.given.iter().any(|given| self.is_for(given, identity))
                })),
                Err(error) if self.can_miss(&error) => Ok(false),
                Err(error) => Err(error),
            }
        });
        let mut named = Vec::new();
        for (account, found) in accounts.into_iter().zip(found) {
            if found? {
                named.push(account);
            }
        }
        Ok(named)
    }

    /// Whether a layout has a given file in it.
    pub fn is_given(&self, layout: &Layout) -> bool {
        self.given
            .iter()
            .any(|given| layout.parts().contains(&given.layout.id()))
    }

    /// The layout for what an account runs, or `None` when nothing describes
    /// it. Its storage then stays unnamed.
    ///
    /// Every given file that is for the account is part of it: one can have
    /// the slots of a proxy and another those of its implementation.
    ///
    /// `asked` is the block the question is about. It decides nothing but
    /// where the getters of a contract are run.
    pub fn describe(
        &self,
        identity: &CodeIdentity,
        asked: B256,
    ) -> Result<Option<Described>, ChooseError> {
        self.describe_within(identity, asked, Reach::Source)
    }

    fn describe_within(
        &self,
        identity: &CodeIdentity,
        asked: B256,
        reach: Reach,
    ) -> Result<Option<Described>, ChooseError> {
        let mut given: Vec<&Given> = Vec::new();
        for file in &self.given {
            if self.is_for(file, identity)
                && given.iter().all(|g| g.layout.id() != file.layout.id())
            {
                given.push(file);
            }
        }
        if let Some(first) = given.first() {
            let layout = if given.len() == 1 {
                first.layout.clone()
            } else {
                let parts: Vec<LayoutPart> = given
                    .iter()
                    .map(|given| LayoutPart {
                        layout: &given.layout,
                        role: PartRole::Account,
                    })
                    .collect();
                Layout::compose(&parts)?
            };
            return Ok(Some(Described {
                layout,
                envelopes: given
                    .iter()
                    .filter_map(|given| given.envelope.clone())
                    .collect(),
                grade: LayoutGrade::Given,
            }));
        }
        let Some((address, code_hash)) = identity.running().filter(|_| identity.has_code()) else {
            return Ok(None);
        };
        let alone = match self.known(address, code_hash, reach)? {
            None if reach == Reach::Source => self.asked(identity, asked)?,
            known => known,
        };
        let Some(alone) = alone else {
            return Ok(None);
        };
        if code_hash == identity.code_hash {
            return Ok(Some(alone));
        }
        // A proxy's own variables sit in the same storage. When they are
        // known they are part of the picture, and when the two describe one
        // slot differently neither is right to print.
        let own = self.known(identity.account, identity.code_hash, reach)?;
        let Some(mut proxy) = own else {
            return Ok(Some(alone));
        };
        let joined = Layout::compose(&[
            LayoutPart {
                layout: &proxy.layout,
                role: PartRole::Proxy,
            },
            LayoutPart {
                layout: &alone.layout,
                role: PartRole::Implementation,
            },
        ]);
        Ok(joined.ok().map(|layout| {
            let mut envelopes = alone.envelopes;
            if proxy.envelopes[0].layout() != envelopes[0].layout() {
                envelopes.append(&mut proxy.envelopes);
            }
            Described {
                layout,
                envelopes,
                grade: alone.grade,
            }
        }))
    }

    /// The best layout of some code: the registry's, or else the compiler's
    /// for its verified source. A registry nobody vouches for comes second:
    /// its names would hide those that have a grade.
    fn known(
        &self,
        address: Address,
        code_hash: B256,
        reach: Reach,
    ) -> Result<Option<Described>, ChooseError> {
        let vouched = self.registry.as_ref().is_some_and(|all| all.is_vouched());
        if reach == Reach::Source
            && !vouched
            && let Some(found) = self.compiled(address, code_hash)?
        {
            return Ok(Some(found));
        }
        if let Some(found) = self.registered(address, code_hash)? {
            return Ok(Some(Described {
                grade: if vouched {
                    grade(&found)
                } else {
                    LayoutGrade::Unvouched
                },
                layout: found.layout,
                envelopes: vec![found.envelope],
            }));
        }
        if reach == Reach::Source && vouched {
            return self.compiled(address, code_hash);
        }
        Ok(None)
    }

    /// What the public getters of a contract say, when they may be asked.
    ///
    /// They are run at the end of the block the reader asked about, or on the
    /// newest state when a node may not have that one any more. A contract
    /// that runs other code there is not asked: the answer would be about
    /// that.
    fn asked(
        &self,
        identity: &CodeIdentity,
        asked: B256,
    ) -> Result<Option<Described>, ChooseError> {
        let Some(getters) = self.getters else {
            return Ok(None);
        };
        let at = if self.state.is_at_hand(&self.state.header(asked)?) {
            asked
        } else {
            self.state.head()?.latest.hash()
        };
        let at = StatePoint::end(at);
        let now = match self.identity(identity.account, at) {
            Err(error) if error.is_missing() => return Ok(None),
            now => now?,
        };
        if now.running() != identity.running() {
            return Ok(None);
        }
        let source = self.source(identity)?;
        let abi = source.as_deref().map(|source| &source.abi);
        match getters.describe(self.state, identity, at, abi) {
            Err(error) if error.is_missing() => Ok(None),
            described => Ok(described?),
        }
    }

    /// The compiler's layout for the verified source of some code.
    fn compiled(
        &self,
        address: Address,
        code_hash: B256,
    ) -> Result<Option<Described>, ChooseError> {
        let Some(source) = self.source_of(address, code_hash)? else {
            return Ok(None);
        };
        Ok(of_source(&source))
    }

    /// The registry's layout for the code that `holder` has.
    fn registered(
        &self,
        holder: Address,
        code_hash: B256,
    ) -> Result<Option<Candidate>, ChooseError> {
        let Some(registry) = &self.registry else {
            return Ok(None);
        };
        match registry.layout(self.state.chain().chain_id(), holder, code_hash) {
            Err(error) if error.is_missing() && !self.whole => {
                self.note(&error);
                Ok(None)
            }
            found => found.map_err(ChooseError::Registry),
        }
    }

    /// The accounts a block wrote to most whose code the registry has a
    /// layout for, among the first `most` of them. Each takes some requests,
    /// for the code it runs.
    pub fn registered_in(&self, block: &Block, most: usize) -> Result<InRegistry, ChooseError> {
        let mut all = InRegistry::default();
        if self.registry.is_none() {
            return Ok(all);
        }
        let mut wrote: Vec<(Reverse<usize>, Address)> = block
            .input
            .change_list()
            .accounts()
            .iter()
            .filter(|changed| !changed.storage_changes.is_empty())
            .map(|changed| (Reverse(changed.storage_changes.len()), changed.address))
            .collect();
        wrote.sort_unstable();
        wrote.truncate(most);
        let found = in_parallel(&wrote, |(_, account)| {
            let steps = match self.timeline(*account, block) {
                Err(error) if self.can_miss(&error) => {
                    self.note(&error);
                    return Ok(None);
                }
                steps => steps?,
            };
            for (address, code_hash) in steps.iter().filter_map(|(_, one)| one.running()) {
                if self.registered(address, code_hash)?.is_some() {
                    return Ok(Some(true));
                }
            }
            Ok::<_, ChooseError>(Some(false))
        });
        for ((_, account), found) in wrote.into_iter().zip(found) {
            match found? {
                Some(true) => all.named.push(account),
                Some(false) => {}
                None => all.unread.push(account),
            }
        }
        Ok(all)
    }

    /// The layouts of some accounts through a block. An account that is
    /// upgraded inside it is described by the old code's layout up to the
    /// upgrade and by the new one's from there. When nothing describes the
    /// new code, nothing is named after the upgrade.
    ///
    /// Nobody asked about `others`, so their source is not looked up: only a
    /// given file or the registry describes them.
    pub fn assign(
        &self,
        block: &Listed,
        accounts: &[Address],
        others: &[Address],
    ) -> Result<LayoutSet, ChooseError> {
        // Each account can take a proof and a request for its source, and
        // none waits for another.
        let steps = |account: Address, reach: Reach| -> Result<Vec<Step>, ChooseError> {
            self.timeline(account, block)?
                .into_iter()
                .map(|(from_idx, identity)| {
                    Ok(Step {
                        account,
                        from_idx,
                        code_hash: identity.code_hash,
                        described: self.describe_within(&identity, block.header.hash(), reach)?,
                    })
                })
                .collect()
        };
        let accounts: Vec<(Address, Reach)> = accounts
            .iter()
            .map(|account| (*account, Reach::Source))
            .chain(others.iter().map(|account| (*account, Reach::Registry)))
            .collect();
        let mut set = LayoutSet::empty();
        for step in in_parallel(&accounts, |(account, reach)| steps(*account, *reach)) {
            for step in step? {
                let assign = |layout, envelopes: Vec<LayoutEnvelope>| {
                    let set = set.clone();
                    set.assign(step.account, step.from_idx, layout, envelopes)
                };
                // Evidence that is not for its file is refused, and then the
                // file is not used.
                let described = step
                    .described
                    .and_then(|it| assign(it.layout, it.envelopes).ok());
                set = match described {
                    Some(described) => described,
                    None => assign(nothing(step.code_hash), Vec::new()).unwrap_or(set),
                };
            }
        }
        Ok(set)
    }

    /// What the source calls the code an account runs, when that source
    /// matches the code exactly.
    pub fn name(&self, identity: &CodeIdentity) -> Result<Option<String>, StateError> {
        Ok(self
            .source(identity)?
            .filter(|source| source.matched == SourceMatch::Exact && !source.name.is_empty())
            .map(|source| source.name.clone()))
    }
}

/// The compiler's layout for some source. `None` when there is none to read.
///
/// Every answer about a contract needs this, and to parse a compiler's output
/// takes longer than to read the block. So the last ones are kept, by the
/// hash of the code and only as long as the source is the same one.
fn of_source(source: &Arc<Source>) -> Option<Described> {
    type Made = (Arc<Source>, Option<Described>);
    static MADE: Mutex<BTreeMap<B256, Made>> = Mutex::new(BTreeMap::new());
    let made = || MADE.lock().unwrap_or_else(PoisonError::into_inner);

    if let Some((from, described)) = made().get(&source.code_hash)
        && Arc::ptr_eq(from, source)
    {
        return described.clone();
    }
    let described = from_source(source).ok().map(|converted| Described {
        layout: converted.layout,
        envelopes: vec![converted.envelope],
        grade: match source.matched {
            SourceMatch::Exact => LayoutGrade::Build,
            SourceMatch::Partial => LayoutGrade::PartialSource,
        },
    });
    let mut made = made();
    if made.len() >= MADE_MOST {
        made.clear();
    }
    made.insert(source.code_hash, (source.clone(), described.clone()));
    described
}

/// Where a layout may be looked up.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reach {
    Registry,
    Source,
}

/// What stands behind a layout of the registry.
fn grade(found: &Candidate) -> LayoutGrade {
    let standing = found.envelope.standing(&found.layout);
    match standing.map(|standing| standing.best) {
        Some(Strength::Build | Strength::BuildInDoubt) => LayoutGrade::Build,
        Some(Strength::Getter) => LayoutGrade::Getter,
        Some(Strength::Tested) => LayoutGrade::Tested,
        None => LayoutGrade::PartialSource,
    }
}

/// What describes an account from one block access index on.
struct Step {
    account: Address,
    from_idx: u32,
    code_hash: B256,
    described: Option<Described>,
}

/// A layout that describes nothing, for code nothing describes. It ends the
/// reach of the layout before it.
pub(crate) fn nothing(code_hash: B256) -> Layout {
    let file = json!({
        "compiler": { "language": "manual" },
        "context": { "codeHashes": [code_hash] },
        "storage": [],
        "types": {},
    });
    Layout::parse(file.to_string().as_bytes()).expect("a file with no entries is valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(name: &str, matched: SourceMatch) -> Arc<Source> {
        let storage = json!([
            { "label": name, "slot": "0", "offset": 0, "type": "t_uint256" }
        ]);
        let types = json!({
            "t_uint256": { "encoding": "inplace", "label": "uint256", "numberOfBytes": "32" }
        });
        Arc::new(Source {
            code_hash: B256::repeat_byte(7),
            matched,
            name: "Token".into(),
            language: "Solidity".into(),
            compiler: "0.8.30".into(),
            abi: json!([]),
            storage_layout: Some(json!({ "storage": storage, "types": types })),
            files: BTreeMap::new(),
        })
    }

    /// Somebody can verify the same code again, this time with the metadata.
    /// The names are other ones then, and the hash of the code is not.
    #[test]
    fn a_layout_is_kept_for_its_source_and_not_for_its_code() {
        let partial = source("a", SourceMatch::Partial);
        let exact = source("b", SourceMatch::Exact);
        for (source, label, grade) in [
            (&partial, "a", LayoutGrade::PartialSource),
            (&partial, "a", LayoutGrade::PartialSource),
            (&exact, "b", LayoutGrade::Build),
            (&partial, "a", LayoutGrade::PartialSource),
        ] {
            let described = of_source(source).unwrap();
            let named = described.layout.label_at(alloy_primitives::U256::ZERO);
            assert_eq!((named, described.grade), (Some(label), grade));
        }
    }
}
