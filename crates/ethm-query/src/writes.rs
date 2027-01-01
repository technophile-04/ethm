//! What the storage that a run changed is called.
//!
//! The kernel's decoder names the slots, as it does for a block. What describes
//! a contract is the compiler's layout of its verified source, or else its own
//! getters. For a run on what a node says both are read here by what it says,
//! and for one on proven state `ethm-registry` chooses them. Neither takes
//! anything from the other.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use alloy_json_abi::{Function, JsonAbi};
use alloy_primitives::{Address, B256, Bytes, FixedBytes, U256};
use ethm_core::{Class, Fact, LayoutSet, prepare};
use ethm_eip8317::{Layout, LayoutEnvelope, LayoutPart, PartRole, Step};
use ethm_providers::{ChainId, Fetch, FetchFrom, StateOverrides, Unsent, Web, in_parallel};
use ethm_registry::{Getters, Layouts, from_source};
use ethm_state::{
    CodeIdentity, Delegate, Header, Source, SourceMatch, Sourcify, State, StatePoint, Target,
};
use ethm_views::{BlockEnv, Simulation, ToldState, ViewCall, ViewSpec, probe_layout_told};
use serde_json::Value;

use crate::{
    answer::SourceCard,
    engine::{Command, QueryError},
    known::{Contract, Names},
};

/// The most contracts whose writes get names. Each can take a question to the
/// repository.
pub(crate) const MOST_NAMED: usize = 16;
/// The most functions of a contract that are tried as getters.
const TRIED: usize = 8;
/// The most contracts that are asked for their getters.
const ASKED: usize = 6;
/// Read functions that name a slot in most contracts that have them, for one
/// whose ABI nobody knows.
const COMMON: [&str; 6] = [
    "balanceOf(address)(uint256)",
    "allowance(address,address)(uint256)",
    "isApprovedForAll(address,address)(bool)",
    "nonces(address)(uint256)",
    "ownerOf(uint256)(address)",
    "totalSupply()(uint256)",
];

/// What an answer can be proven with.
#[derive(Clone, Copy)]
pub struct Proofs<'a> {
    /// State that was held against headers.
    pub state: &'a State,
    /// What contracts there said of their storage.
    pub getters: &'a Getters,
}

/// Where a run has its state from. A run has one of them, and so have the
/// names of what it wrote.
pub(crate) enum Ground<'a> {
    /// What a node says.
    Told(Box<ToldState>),
    /// What was proven, at the end of the block with this header.
    Proven(Proofs<'a>, Box<Header>),
}

/// A layout with the evidence for each of its files.
#[derive(Clone, Debug)]
pub(crate) struct Described {
    pub(crate) layout: Layout,
    envelopes: Vec<LayoutEnvelope>,
}

/// Which functions of which code were tried as getters.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Tried {
    contract: (Address, B256),
    /// The code that decides what its storage means.
    running: (Address, B256),
    functions: Vec<FixedBytes<4>>,
}

impl Command<'_> {
    /// The changes of a run as Facts, by account and slot. A contract whose
    /// layout cannot be had keeps its slots, without names.
    pub(crate) fn named_writes(
        &mut self,
        ground: &Ground<'_>,
        env: &BlockEnv,
        ran: &Simulation,
        transactions: &[Unsent],
        taken: &StateOverrides,
    ) -> Result<Vec<Fact>, QueryError> {
        let chain_id = self.engine.chain.chain_id;
        let (input, hints, prestate) = ran.decodable(chain_id, transactions);
        let written = ran.runs.iter().flat_map(|it| &it.writes);
        let written: BTreeSet<Address> = written.map(|it| it.account).collect();
        if written.is_empty() {
            return Ok(Vec::new());
        }
        let decode = |layouts: &LayoutSet| {
            let prepared = prepare(&input, layouts, &hints);
            prepared.decode(&prestate).facts
        };
        let written: Vec<Address> = written.into_iter().take(MOST_NAMED).collect();
        let told = match ground {
            Ground::Proven(proofs, header) => {
                let layouts = proven_layouts(*proofs, header, &written, taken)?;
                return Ok(decode(&layouts));
            }
            Ground::Told(told) => told,
        };
        let known: Vec<(Address, Arc<Contract>)> = written
            .iter()
            .filter_map(|it| Some((*it, self.contract(*it)?)))
            .collect();
        let of_source = in_parallel(&known, |(account, contract)| {
            self.of_source(*account, contract)
        });
        let mut layouts = LayoutSet::empty();
        let mut open = Vec::new();
        for ((account, contract), described) in known.into_iter().zip(of_source) {
            match described {
                Some(it) => layouts = assigned(layouts, account, it),
                None => open.push((account, contract)),
            }
        }
        let facts = decode(&layouts);
        if open.is_empty() {
            return Ok(facts);
        }
        open.truncate(ASKED);
        let of_getters = in_parallel(&open, |(account, contract)| {
            let paths = facts.iter().filter(|it| it.account == *account);
            let paths: Vec<Vec<Bytes>> = paths.filter_map(keys).collect();
            let calls = calls(*account, contract.abi().map(|(abi, _)| abi), &paths);
            if calls.is_empty() {
                return None;
            }
            self.of_getters(told, env, &identity(*account, contract)?, &calls)
        });
        let mut is_known_better = false;
        for ((account, _), probed) in open.into_iter().zip(of_getters) {
            if let Some(described) = probed {
                layouts = assigned(layouts, account, described);
                is_known_better = true;
            }
        }
        Ok(match is_known_better {
            true => decode(&layouts),
            false => facts,
        })
    }

    /// The layout that getters give. Which slot one returns is up to the code,
    /// so it holds for as long as the contract runs that.
    fn of_getters(
        &self,
        told: &ToldState,
        env: &BlockEnv,
        identity: &CodeIdentity,
        calls: &[ViewCall],
    ) -> Option<Described> {
        let (running, code_hash) = identity.running()?;
        let tried = Tried {
            contract: (identity.account, identity.code_hash),
            running: (running, code_hash),
            functions: calls.iter().map(|it| it.function.selector()).collect(),
        };
        if let Some(known) = self.engine.probed.get(&tried) {
            return known;
        }
        // Names are worth nothing when they take the answer with them.
        let probed = probe_layout_told(told, env, identity, calls).ok()?;
        let described = probed.map(|it| Described {
            layout: it.layout,
            envelopes: vec![it.envelope],
        });
        // A chain on somebody's own machine can start again.
        if self.rpc.is_public() {
            self.engine.probed.keep(tried, described.clone());
        }
        described
    }

    /// The compiler's layout of the code that a contract runs, with that of the
    /// proxy in front of it when there is one.
    pub(crate) fn of_source(&self, account: Address, contract: &Contract) -> Option<Described> {
        let names = contract.names.as_ref();
        let Some(running) = &contract.running else {
            return self.layout_of(account, contract.code.hash, names);
        };
        let behind = self.layout_of(running.address, running.code.as_ref()?.hash, names)?;
        let Some(proxy) = self.layout_of(account, contract.code.hash, None) else {
            return Some(behind);
        };
        let part = |it: &Described, role| (it.layout.clone(), role);
        let parts = [
            part(&proxy, PartRole::Proxy),
            part(&behind, PartRole::Implementation),
        ];
        let parts: Vec<LayoutPart<'_>> = parts
            .iter()
            .map(|(layout, role)| LayoutPart {
                layout,
                role: *role,
            })
            .collect();
        // When the two describe one slot differently, neither is right.
        let layout = Layout::compose(&parts).ok()?;
        let mut envelopes = behind.envelopes;
        envelopes.extend(proxy.envelopes);
        envelopes.dedup_by_key(|it| it.layout());
        Some(Described { layout, envelopes })
    }

    /// The compiler's layout for the code with this hash, which can have come
    /// with its names. What nobody has is kept too, and what nobody answered is
    /// not.
    fn layout_of(
        &self,
        holder: Address,
        code_hash: B256,
        names: Option<&Names>,
    ) -> Option<Described> {
        if let Some(known) = self.engine.layouts.get(&code_hash) {
            return known;
        }
        let given = names.and_then(|it| compiled(&it.card, it.layout.as_ref()?, code_hash));
        if let Some(given) = given.and_then(|it| layout(&it)) {
            return Some(given);
        }
        let web = self.engine.web.as_deref()?;
        let described = fetched(web, self.engine.chain.chain_id, holder, code_hash).ok()?;
        self.engine.layouts.keep(code_hash, described.clone());
        described
    }
}

/// The layout of the verified source of this code.
fn fetched(
    web: &dyn Web,
    chain_id: u64,
    holder: Address,
    code_hash: B256,
) -> Result<Option<Described>, ()> {
    let source = verified(web, chain_id, holder, code_hash)?;
    Ok(source.and_then(|it| layout(&it)))
}

fn layout(source: &Source) -> Option<Described> {
    let made = from_source(source).ok()?;
    Some(Described {
        layout: made.layout,
        envelopes: vec![made.envelope],
    })
}

/// A build on this machine as a source with the compiler's storage layout. Its
/// deployed bytecode is that of the code.
pub(crate) fn compiled(card: &SourceCard, layout: &Value, code_hash: B256) -> Option<Source> {
    let (language, compiler) = card.compiler.split_once(' ')?;
    Some(Source {
        code_hash,
        matched: SourceMatch::Exact,
        name: card.name.clone(),
        language: language.into(),
        compiler: compiler.into(),
        abi: Value::Null,
        storage_layout: Some(layout.clone()),
        files: BTreeMap::new(),
    })
}

/// Asks the repository for source with its storage layout, and gives it when it
/// is that of this code.
pub(crate) fn verified(
    web: &dyn Web,
    chain_id: u64,
    holder: Address,
    code_hash: B256,
) -> Result<Option<Source>, ()> {
    if ChainId(chain_id).is_of_a_developer() {
        return Ok(None);
    }
    let fetch = Fetch {
        url: Sourcify::url(chain_id, holder),
        body: None,
        from: FetchFrom::Us,
    };
    let (status, body) = web.fetch(&fetch).map_err(drop)?;
    match status {
        200 => {}
        404 => return Ok(None),
        _ => return Err(()),
    }
    Ok(Source::read(&body, code_hash))
}

fn assigned(layouts: LayoutSet, account: Address, described: Described) -> LayoutSet {
    let Described { layout, envelopes } = described;
    // Evidence that is not for its file is refused, and the file with it.
    let with = layouts.clone().assign(account, 0, layout, envelopes);
    with.unwrap_or(layouts)
}

fn proven_layouts(
    proofs: Proofs<'_>,
    header: &Header,
    accounts: &[Address],
    taken: &StateOverrides,
) -> Result<LayoutSet, QueryError> {
    let chooser = Layouts::new(proofs.state, Vec::new(), None).asking(proofs.getters);
    let block = header.hash();
    let found = in_parallel(accounts, |account| {
        let identity = chooser.identity(*account, StatePoint::end(block))?;
        // Code that is taken to be another has no layout of this one.
        let behind = identity.running().map(|(running, _)| running);
        let mut codes = [Some(*account), behind].into_iter().flatten();
        match codes.any(|it| taken.codes.contains_key(&it)) {
            true => Ok(None),
            false => chooser.describe(&identity, block),
        }
    });
    let mut layouts = LayoutSet::empty();
    for (account, described) in accounts.iter().zip(found) {
        // A proof that fails takes the answer. A name that is missing does not.
        let described = match described {
            Err(ethm_registry::ChooseError::State(error)) if !error.is_missing() => {
                return Err(error.into());
            }
            described => described.ok().flatten(),
        };
        if let Some(it) = described {
            let (layout, envelopes) = (it.layout, it.envelopes);
            layouts = assigned(layouts, *account, Described { layout, envelopes });
        }
    }
    Ok(layouts)
}

/// What a contract runs, by what a node said of it.
fn identity(account: Address, contract: &Contract) -> Option<CodeIdentity> {
    let delegate = match &contract.running {
        None => Delegate::None,
        Some(running) => Delegate::To(Target {
            pattern: running.pattern,
            address: running.address,
            code_hash: running.code.as_ref()?.hash,
        }),
    };
    Some(CodeIdentity {
        account,
        code_hash: contract.code.hash,
        delegate,
    })
}

/// The keys on the way to a slot that nothing names, outermost first. None for
/// one that no getter with those arguments can return.
fn keys(fact: &Fact) -> Option<Vec<Bytes>> {
    if fact.class() == Some(Class::Named) {
        return None;
    }
    let Some(path) = &fact.storage()?.path else {
        return Some(Vec::new());
    };
    let key = |it: &Step| match it {
        Step::Key { key, .. } if key.len() == 32 => Some(key.clone()),
        _ => None,
    };
    path.steps().iter().map(key).collect()
}

/// The calls that would return these slots if they are getters: each read
/// function that takes as many words as there are keys, with those keys.
fn calls(account: Address, abi: Option<&JsonAbi>, paths: &[Vec<Bytes>]) -> Vec<ViewCall> {
    let common = || COMMON.iter().filter_map(|it| Function::parse(it).ok());
    let functions: Vec<Function> = match abi {
        Some(abi) => abi.functions().cloned().collect(),
        None => common().collect(),
    };
    let is_word = |ty: &str| {
        ty == "address"
            || ty == "bool"
            || ["uint", "int", "bytes"].iter().any(|it| {
                let size = ty.strip_prefix(it);
                size.is_some_and(|it| !it.is_empty() && it.bytes().all(|it| it.is_ascii_digit()))
            })
    };
    let reads = |it: &&Function| {
        let is_view = abi.is_none()
            || matches!(
                it.state_mutability,
                alloy_json_abi::StateMutability::View | alloy_json_abi::StateMutability::Pure
            );
        is_view && it.outputs.len() == 1 && {
            let mut all = it.inputs.iter().map(|it| &it.ty);
            all.all(|it| is_word(it)) && is_word(&it.outputs[0].ty)
        }
    };
    let mut calls: Vec<ViewCall> = Vec::new();
    // One example for each number of keys tells which functions are getters,
    // and a second one those of another mapping of the same form.
    let mut by_count: BTreeMap<usize, Vec<&Vec<Bytes>>> = BTreeMap::new();
    for path in paths {
        let same = by_count.entry(path.len()).or_default();
        if !same.contains(&path) {
            same.push(path);
        }
    }
    // The deepest first: they are fewer, and say more.
    for (count, paths) in by_count.iter().rev() {
        let fits = functions.iter().filter(reads);
        for function in fits.filter(|it| it.inputs.len() == *count) {
            let Some(path) = paths.iter().find(|it| fits_types(function, it)) else {
                continue;
            };
            let mut data = function.selector().to_vec();
            data.extend(path.iter().flatten());
            calls.push(ViewCall {
                function: function.clone(),
                spec: ViewSpec {
                    target: account,
                    call: data.into(),
                },
            });
            if calls.len() == TRIED {
                return calls;
            }
        }
    }
    calls
}

/// Whether each key can be a value of the argument in its place.
fn fits_types(function: &Function, keys: &[Bytes]) -> bool {
    function.inputs.iter().zip(keys).all(|(input, key)| {
        let bits = U256::from_be_slice(key).bit_len();
        match input.ty.as_str() {
            // A small number is no address.
            "address" => (64..=160).contains(&bits),
            "bool" => bits <= 1,
            _ => true,
        }
    })
}
