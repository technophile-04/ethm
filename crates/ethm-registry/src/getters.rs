//! What a contract's own public read functions say of its storage.
//!
//! This owns which functions are tried on a contract, for the job that makes
//! layouts out of them and for a reader who asks about a contract that nothing
//! describes ([`Getters`]). Whether a function is a getter is decided by
//! [`ethm_views::probe_getter`] alone.

use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use alloy_primitives::{Address, B256, FixedBytes, keccak256};
use ethm_providers::in_parallel;
use ethm_state::{CodeIdentity, State, StateError, StatePoint};
use ethm_views::{
    BlockEnv, CallError, NotGetter, ProbeError, ViewCall, ViewError, function, probe_getter,
    probe_layout,
};
use serde_json::Value;

use crate::choose::{Described, LayoutGrade};

/// Read functions many contracts have, one signature on a line.
const GETTERS: &str = include_str!("../rules/getters.txt");
/// The most functions tried on a contract a reader waits for. Each takes a
/// proof or two of a node.
const TRIED: usize = 24;
/// How long an answer with a failed call in it is used at other blocks. Many
/// contracts have one that always fails, such as the owner of a token that
/// nobody made, so they are not asked again at each block.
const AGAIN: Duration = Duration::from_secs(60);
/// Contracts whose answer is kept.
const KEPT: usize = 256;

/// The layouts that contracts of one chain gave of themselves, made when
/// nothing else describes the code they run.
///
/// Whether a function is a getter is about its code, so what was found is kept
/// for the account and that code. An answer a node left holes in is not. Nor
/// is one with a call that failed kept for long at other blocks: it can be
/// that the contract was paused.
pub struct Getters {
    found: Mutex<HashMap<Contract, Asked>>,
    again: Duration,
}

impl Default for Getters {
    fn default() -> Self {
        Self::again_after(AGAIN)
    }
}

/// An account, the code it runs, and whether its ABI was there to try more
/// functions.
type Contract = (Address, B256, bool);

/// What a contract said, once it was asked everything.
type Asked = Arc<Mutex<Option<Answer>>>;

struct Answer {
    described: Option<Described>,
    /// The block and the time of an answer in which a call failed.
    failed: Option<(B256, Instant)>,
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Getters {
    /// With another time after which a contract that failed a call is asked
    /// again at another block.
    pub fn again_after(again: Duration) -> Self {
        Self {
            found: Mutex::default(),
            again,
        }
    }

    /// The layout that the getters of a contract make, or `None` when none of
    /// its functions is one. `identity` is what it runs at `at`, and `abi` is
    /// that of its verified source.
    pub(crate) fn describe(
        &self,
        state: &State,
        identity: &CodeIdentity,
        at: StatePoint,
        abi: Option<&Value>,
    ) -> Result<Option<Described>, StateError> {
        let Some((running, code_hash)) = identity.running() else {
            return Ok(None);
        };
        let asked = {
            let mut found = held(&self.found);
            if found.len() >= KEPT {
                found.clear();
            }
            let key = (identity.account, code_hash, abi.is_some());
            found.entry(key).or_default().clone()
        };
        // One who asks at the same time waits here, and asks for nothing.
        let mut asked = held(&asked);
        let holds = |answer: &&Answer| {
            let failed = answer.failed;
            failed.is_none_or(|(block, when)| block == at.block || when.elapsed() < self.again)
        };
        if let Some(known) = asked.as_ref().filter(holds) {
            return Ok(known.described.clone());
        }
        let signatures = known("").into_iter().chain(abi.into_iter().flat_map(views));
        let code = state.code(running, at)?;
        // What is not a call of one word in and one word out is no getter.
        let mut calls = in_code(identity.account, &code, signatures).unwrap_or_default();
        let mut seen = BTreeSet::new();
        calls.retain(|call| seen.insert(call.function.selector()));
        calls.truncate(TRIED);
        let Probed {
            described,
            whole,
            failed,
        } = if calls.is_empty() {
            Probed {
                whole: true,
                ..Probed::default()
            }
        } else {
            probed(state, identity, at, calls)?
        };
        if !whole && let Some(before) = &*asked {
            return Ok(before.described.clone());
        }
        if whole {
            *asked = Some(Answer {
                described: described.clone(),
                failed: failed.then(|| (at.block, Instant::now())),
            });
        }
        Ok(described)
    }
}

/// What some calls say.
#[derive(Default)]
struct Probed {
    /// The layout of the getters among them.
    described: Option<Described>,
    /// Whether the node had all that it took to tell.
    whole: bool,
    /// Whether one of them failed, which it may not do at another block.
    failed: bool,
}

/// Tells the getters among `calls`, and makes their layout.
fn probed(
    state: &State,
    identity: &CodeIdentity,
    at: StatePoint,
    calls: Vec<ViewCall>,
) -> Result<Probed, StateError> {
    let missing = |error: ViewError| match error {
        ViewError::State(error) if !error.is_missing() => Err(error),
        _ => Ok(()),
    };
    let env = match BlockEnv::of(state, &state.header(at.block)?) {
        Ok(env) => env,
        Err(error) => return missing(error).map(|()| Probed::default()),
    };
    let reader = state.at(at)?;
    // Each waits for its own slots, and what they read is known after.
    let tried = in_parallel(&calls, |call| {
        match probe_getter(reader, &env, &call.spec) {
            Ok(probe) => Ok(Some(probe.getter.map(drop))),
            Err(error) => missing(error).map(|()| None),
        }
    });
    let (mut whole, mut failed) = (true, false);
    let mut getters = Vec::new();
    for (call, is_getter) in calls.into_iter().zip(tried) {
        match is_getter? {
            Some(Ok(())) => getters.push(call),
            Some(Err(why)) => failed |= why == NotGetter::Fails,
            None => whole = false,
        }
    }
    let probed = match probe_layout(reader, &env, identity, &getters) {
        Ok(probed) => probed,
        Err(ProbeError::View(error)) => return missing(error).map(|()| Probed::default()),
        Err(ProbeError::Unbound | ProbeError::Layout(_)) => {
            return Ok(Probed {
                described: None,
                whole,
                failed,
            });
        }
    };
    let named = probed.layout.labels().next().is_some();
    let described = named.then(|| Described {
        layout: probed.layout,
        envelopes: vec![probed.envelope],
        grade: LayoutGrade::Getter,
    });
    Ok(Probed {
        described,
        whole,
        failed,
    })
}

/// The signatures of the functions in an ABI that could be getters: they
/// write nothing and return one word for some words.
fn views(abi: &Value) -> Vec<String> {
    let types = |of: &Value| -> Option<Vec<String>> {
        let all = of.as_array()?.iter();
        all.map(|one| one["type"].as_str().map(str::to_owned))
            .collect()
    };
    let is_word = |ty: &String| !ty.contains(['[', '(']) && ty != "string" && ty != "bytes";
    let one = |function: &Value| {
        let reads = function["constant"] == true
            || ["view", "pure"].contains(&function["stateMutability"].as_str()?);
        let (inputs, outputs) = (types(&function["inputs"])?, types(&function["outputs"])?);
        let fits = function["type"] == "function" && reads && outputs.len() == 1;
        (fits && inputs.iter().chain(&outputs).all(is_word)).then(|| {
            let name = function["name"].as_str().unwrap_or_default();
            format!("{name}({})({})", inputs.join(","), outputs[0])
        })
    };
    abi.as_array()
        .into_iter()
        .flatten()
        .filter_map(one)
        .collect()
}

/// The signatures of functions many contracts have, and then those in `more`.
pub(crate) fn known(more: &str) -> Vec<String> {
    let lines = GETTERS.lines().chain(more.lines()).map(str::trim);
    let lines = lines.filter(|line| !line.is_empty());
    lines.map(str::to_owned).collect()
}

/// Calls of the functions among `signatures` whose selectors are in `code`,
/// with made-up arguments, in the order given.
pub(crate) fn in_code(
    contract: Address,
    code: &[u8],
    signatures: impl IntoIterator<Item = String>,
) -> Result<Vec<ViewCall>, CallError> {
    let selectors = selectors(code);
    let mut views = Vec::new();
    for signature in signatures {
        // The number of arguments is only asked for a bare name.
        let function = function(&signature, 0, None)?;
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
