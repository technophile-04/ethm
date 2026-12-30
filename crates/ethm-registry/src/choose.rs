//! The layout for the code an account runs.

use std::sync::{Arc, Mutex, PoisonError};

use alloy_primitives::{Address, B256};
use ethm_core::LayoutSet;
use ethm_eip8317::{ComposeError, Layout, LayoutEnvelope, LayoutPart, PartRole};
use ethm_state::{Block, CodeIdentity, Source, SourceMatch, State, StateError, in_parallel};
use serde_json::json;

use crate::solc::from_source;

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

/// Chooses layouts for one network.
///
/// A source repository that does not answer takes names away and nothing
/// else, so it is not an error here. [`problem`](Self::problem) says it.
pub struct Layouts<'a> {
    state: &'a State,
    given: Vec<Given>,
    problem: Mutex<Option<String>>,
}

impl<'a> Layouts<'a> {
    /// Chooses among the files in `given` first, and then from verified
    /// source.
    pub fn new(state: &'a State, given: Vec<Given>) -> Self {
        Self {
            state,
            given,
            problem: Mutex::default(),
        }
    }

    /// The files a reader gave.
    pub fn given(&self) -> &[Given] {
        &self.given
    }

    /// Why some source could not be looked up, when that happened.
    pub fn problem(&self) -> Option<String> {
        self.problem
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The verified source of the code with this hash, which `address` has.
    pub fn source_of(
        &self,
        address: Address,
        code_hash: B256,
    ) -> Result<Option<Arc<Source>>, StateError> {
        match self.state.source(address, code_hash) {
            Err(error) if error.is_missing() => {
                *self.problem.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some(error.to_string());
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

    /// Whether a given file is for an account and the code it runs. A file
    /// for a proxy and one for its implementation both are.
    fn is_for(&self, given: &Given, identity: &CodeIdentity) -> bool {
        let chain_id = self.state.network().chain_id();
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
    pub fn given_in(&self, block: &Block) -> Result<Vec<Address>, StateError> {
        let chain_id = self.state.network().chain_id();
        let wrote = block.input.change_list().accounts().iter();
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
            match self.state.code_timeline(*account, block) {
                Ok(steps) => Ok(steps.iter().any(|(_, identity)| {
                    self.given.iter().any(|given| self.is_for(given, identity))
                })),
                Err(error) if error.is_missing() => Ok(false),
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
    pub fn describe(&self, identity: &CodeIdentity) -> Result<Option<Described>, ChooseError> {
        let running = identity.running().map(|(_, code_hash)| code_hash);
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
        let Some(source) = self.source(identity)? else {
            return Ok(None);
        };
        let Ok(converted) = from_source(&source) else {
            return Ok(None);
        };
        let grade = match source.matched {
            SourceMatch::Exact => LayoutGrade::Build,
            SourceMatch::Partial => LayoutGrade::PartialSource,
        };
        let alone = Described {
            layout: converted.layout,
            envelopes: vec![converted.envelope],
            grade,
        };
        if running == Some(identity.code_hash) {
            return Ok(Some(alone));
        }
        // A proxy's own variables sit in the same storage. When its source
        // is known they are part of the picture, and when the two describe
        // one slot differently neither is right to print.
        let own = self
            .source_of(identity.account, identity.code_hash)?
            .and_then(|source| from_source(&source).ok());
        let Some(proxy) = own else {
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
            if proxy.envelope.layout() != envelopes[0].layout() {
                envelopes.push(proxy.envelope);
            }
            Described {
                layout,
                envelopes,
                grade,
            }
        }))
    }

    /// The layouts of some accounts through a block. An account that is
    /// upgraded inside it is described by the old code's layout up to the
    /// upgrade and by the new one's from there. When nothing describes the
    /// new code, nothing is named after the upgrade.
    pub fn assign(&self, block: &Block, accounts: &[Address]) -> Result<LayoutSet, ChooseError> {
        // Each account can take a proof and a request for its source, and
        // none waits for another.
        let steps = |account: Address| -> Result<Vec<Step>, ChooseError> {
            self.state
                .code_timeline(account, block)?
                .into_iter()
                .map(|(from_idx, identity)| {
                    Ok(Step {
                        account,
                        from_idx,
                        code_hash: identity.code_hash,
                        described: self.describe(&identity)?,
                    })
                })
                .collect()
        };
        let mut set = LayoutSet::empty();
        for step in in_parallel(accounts, |account| steps(*account)) {
            for step in step? {
                let nothing = nothing(step.code_hash);
                let bare = set
                    .clone()
                    .assign(step.account, step.from_idx, nothing, [])
                    .unwrap_or_else(|_| set.clone());
                // Evidence that is not for its file is refused, and then the
                // file is not used.
                set = match step.described {
                    Some(described) => set
                        .assign(
                            step.account,
                            step.from_idx,
                            described.layout,
                            described.envelopes,
                        )
                        .unwrap_or(bare),
                    None => bare,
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

/// What describes an account from one block access index on.
struct Step {
    account: Address,
    from_idx: u32,
    code_hash: B256,
    described: Option<Described>,
}

/// A layout that describes nothing, for code nothing describes. It ends the
/// reach of the layout before it.
fn nothing(code_hash: B256) -> Layout {
    let file = json!({
        "compiler": { "language": "manual" },
        "context": { "codeHashes": [code_hash] },
        "storage": [],
        "types": {},
    });
    Layout::parse(file.to_string().as_bytes()).expect("a file with no entries is valid")
}
