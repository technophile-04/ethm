//! Partial layouts for contracts no compiler gave one for.
//!
//! A contract's own public read functions name its storage, when they return
//! a slot unchanged. The work is done by [`ethm_views::probe_layout`]; here
//! it is decided which functions to try, and what is worth keeping.

use std::collections::BTreeSet;

use alloy_primitives::{Address, B256, FixedBytes, keccak256};
use ethm_core::Header;
use ethm_eip8317::{LayoutId, Status};
use ethm_state::{DelegationRules, State, StateError, StatePoint};
use ethm_views::{
    BlockEnv, CallError, LeftOut, ProbeError, ViewCall, ViewError, function, probe_layout,
};
use serde_json::Value;

use crate::{
    solc::Converted,
    tree::{LocalTree, RegistryError},
};

/// Read functions many contracts have, one signature on a line.
const GETTERS: &str = include_str!("../rules/getters.txt");

/// Why a contract could not be probed.
#[derive(Debug, thiserror::Error)]
pub enum ProbeFailed {
    /// Its state could not be read, or is not what the chain committed to.
    #[error(transparent)]
    State(#[from] StateError),
    /// A call could not be run.
    #[error(transparent)]
    View(#[from] ViewError),
    /// The probe made no layout.
    #[error(transparent)]
    Probe(#[from] ProbeError),
    /// A signature or an argument is not one.
    #[error(transparent)]
    Call(#[from] CallError),
    /// A plan has another form.
    #[error("the plan has no {0}")]
    Plan(&'static str),
    /// The registry cannot be written, or what is there is damaged.
    #[error(transparent)]
    Registry(#[from] RegistryError),
}

/// What a probe of one contract came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Probed {
    /// Some functions are getters, and their layout is in the tree.
    Kept {
        /// The layout.
        layout: LayoutId,
        /// The code it is for.
        code_hash: B256,
        /// The functions that name a slot.
        named: Vec<String>,
        /// Those that do not, and why.
        left_out: Vec<(String, LeftOut)>,
    },
    /// No function is a getter. Each is only a View: it computes its answer.
    OnlyViews(Vec<(String, LeftOut)>),
    /// The tree has the compiler's own layout for this code, and nothing is
    /// against it, so it says more.
    Known(LayoutId),
    /// None of the functions to try is in the code.
    Nothing,
}

/// The contracts of a plan with the calls to try on each: a `recording.json`
/// or any file with `probes`, a list of `{"contract", "calls"}`.
pub fn plan(json: &[u8]) -> Result<Vec<(Address, Vec<String>)>, ProbeFailed> {
    let plan: Value = serde_json::from_slice(json).map_err(|_| ProbeFailed::Plan("JSON in it"))?;
    let probes = plan["probes"]
        .as_array()
        .ok_or(ProbeFailed::Plan("`probes`"))?;
    let one = |probe: &Value| {
        let contract = probe["contract"].as_str()?.parse().ok()?;
        let calls = probe["calls"].as_array()?.iter();
        let calls = calls.map(|call| call.as_str().map(str::to_owned));
        Some((contract, calls.collect::<Option<_>>()?))
    };
    probes
        .iter()
        .map(|probe| one(probe).ok_or(ProbeFailed::Plan("`contract` and `calls` in a probe")))
        .collect()
}

/// Probes a contract at the end of a block and puts what it learns into a
/// tree. `calls` are signatures with their arguments after a space each. When
/// it is empty, the functions many contracts have and those in `more` are
/// tried, as far as their selectors are in the code. `rules` tell the proxies
/// no standard does.
///
/// Code that has the compiler's own layout is left alone, unless something is
/// against that layout: then a getter can say what twins cannot.
pub fn probe(
    state: &State,
    header: &Header,
    contract: Address,
    calls: &[String],
    more: &str,
    rules: &DelegationRules,
    tree: &LocalTree,
) -> Result<Probed, ProbeFailed> {
    let at = StatePoint::end(header.hash());
    let identity = state.code_identity(contract, at, rules)?;
    if let Some((_, code_hash)) = identity.running() {
        let known = tree.candidates(code_hash)?;
        if let Some(one) = known.iter().find(|one| {
            one.envelope.build_match() == Some("exact") && one.envelope.status() == Status::Active
        }) {
            return Ok(Probed::Known(one.layout.id()));
        }
    }
    let views = if calls.is_empty() {
        let running = identity.running().map_or(contract, |(address, _)| address);
        in_code(contract, &state.code(running, at)?, &known(more))?
    } else {
        given(contract, calls)?
    };
    if views.is_empty() {
        return Ok(Probed::Nothing);
    }
    let env = BlockEnv::of(state, header)?;
    let probed = probe_layout(state.at(at)?, &env, &identity, &views)?;
    let named: Vec<String> = probed.layout.labels().map(str::to_owned).collect();
    if named.is_empty() {
        return Ok(Probed::OnlyViews(probed.left_out));
    }
    let code_hash = probed.envelope.code_hash();
    let layout = probed.layout.id();
    tree.add(&Converted {
        file: probed.file,
        layout: probed.layout,
        envelope: probed.envelope,
    })?;
    Ok(Probed::Kept {
        layout,
        code_hash,
        named,
        left_out: probed.left_out,
    })
}

/// The signatures of functions many contracts have, and those in `more`.
pub(crate) fn known(more: &str) -> BTreeSet<String> {
    let lines = GETTERS.lines().chain(more.lines()).map(str::trim);
    let lines = lines.filter(|line| !line.is_empty());
    lines.map(str::to_owned).collect()
}

/// Calls written as signatures with their arguments after a space each.
pub(crate) fn given(contract: Address, calls: &[String]) -> Result<Vec<ViewCall>, CallError> {
    let one = |call: &String| {
        let mut words = call.split_whitespace();
        let signature = words.next().unwrap_or_default();
        let args: Vec<String> = words.map(str::to_owned).collect();
        let function = function(signature, args.len(), None)?;
        ViewCall::new(contract, function, &args)
    };
    calls.iter().map(one).collect()
}

/// Calls of the functions among `signatures` whose selectors are in `code`,
/// with made-up arguments.
pub(crate) fn in_code(
    contract: Address,
    code: &[u8],
    signatures: &BTreeSet<String>,
) -> Result<Vec<ViewCall>, CallError> {
    let selectors = selectors(code);
    let mut views = Vec::new();
    for signature in signatures {
        // The number of arguments is only asked for a bare name.
        let function = function(signature, 0, None)?;
        let types: Vec<&str> = function.inputs.iter().map(|input| &*input.ty).collect();
        if selectors.contains(&function.selector())
            && let Some(args) = arguments(&types)
        {
            views.push(ViewCall::new(contract, function, &args)?);
        }
    }
    Ok(views)
}

/// Every selector code compares with: what it pushes in four bytes or fewer.
fn selectors(code: &[u8]) -> BTreeSet<FixedBytes<4>> {
    let mut found = BTreeSet::new();
    let mut at = 0;
    while let Some(op) = code.get(at) {
        // PUSH1 is 0x60 and PUSH32 is 0x7f.
        let width = match op {
            0x60..=0x7f => usize::from(op - 0x5f),
            _ => 0,
        };
        if (1..=4).contains(&width)
            && let Some(bytes) = code.get(at + 1..at + 1 + width)
        {
            found.insert(FixedBytes::left_padding_from(bytes));
        }
        at += 1 + width;
    }
    found
}

/// Made-up arguments that are nothing else than arguments, so that a key is
/// told from a position. `None` when a type is too small for that.
fn arguments(types: &[&str]) -> Option<Vec<String>> {
    let made_up = |(at, ty): (usize, &&str)| {
        let word = keccak256(format!("ethm probe argument {at}"));
        match *ty {
            "address" => Some(Address::from_word(word).to_string()),
            "uint256" | "bytes32" => Some(word.to_string()),
            _ => None,
        }
    };
    types.iter().enumerate().map(made_up).collect()
}
