//! `why`, and what a contract's own functions say of it.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
};

use alloy_primitives::{Address, B256};
use ethm_core::{Fact, Header, ValueGrade, Verdict};
use ethm_eip8317::Contradiction;
use ethm_providers::in_parallel;
use ethm_query::ResolvedName;
use ethm_state::{BlockId, CodeIdentity, StatePoint};
use ethm_views::{
    BlockEnv, CallError, Cause, JsonAbi, ReadSet, StateMutability, Value, ViewCall, ViewDelta,
    ViewError, ViewEval, called, eval, eval_at, follow, function, probe_getter,
};

use super::{RANGE, Reader, Result, Subject, line, missing, transaction_at, used_and_wrong};
use crate::{
    protocol::{
        Answer, Asked, Baseline, Cursor, Failed, FailedKind, LogCheck, Moved, Sent, Target, Thing,
        Token, ValuePlace, Version, Viewed, Why, Written,
    },
    session::{Note, Watched, key, usage},
};

/// Functions a card asks a token.
const DECIMALS: &str = "decimals()(uint8)";
const SYMBOL: &str = "symbol()(string)";
const SUPPLY: &str = "totalSupply()(uint256)";

impl From<ViewError> for Failed {
    fn from(error: ViewError) -> Self {
        match error {
            ViewError::State(error) => error.into(),
            ViewError::Evm(_) | ViewError::Code { .. } => Self {
                kind: FailedKind::Internal,
                message: error.to_string(),
            },
        }
    }
}

impl From<CallError> for Failed {
    fn from(error: CallError) -> Self {
        usage(error.to_string())
    }
}

/// A View taken from one block to a later one.
struct Path {
    last: ViewEval,
    moves: Vec<Moved>,
    untouched: usize,
    gap: Option<String>,
}

/// What naming the causes of a View showed about the layouts it used.
#[derive(Default)]
struct Naming {
    /// What the blocks show wrong about them.
    wrong: RefCell<Vec<(B256, Contradiction)>>,
    /// Whether one that was given describes an account whose write is a cause.
    given: Cell<bool>,
}

fn cursor(header: &Header) -> Cursor {
    Cursor {
        number: header.number(),
        hash: header.hash(),
    }
}

/// What a word in the place of an address names.
fn named(word: &str) -> std::result::Result<Target, String> {
    Ok(match ethm_query::Target::read(word)? {
        ethm_query::Target::Account(account) => Target::Account(account),
        ethm_query::Target::Handle(handle) => Target::Handle(handle),
        ethm_query::Target::Label(name) => Target::Label(name),
        ethm_query::Target::Ens(name) => Target::Name(name),
        _ => return Err(format!("{word} is no account")),
    })
}

/// The answer, or `None` when it takes something the node does not serve.
fn served<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(found) => Ok(Some(found)),
        Err(error) if error.kind.is_missing() => Ok(None),
        Err(error) => Err(error),
    }
}

impl Reader<'_> {
    pub(super) fn why(&self, why: &Why) -> Result<Answer> {
        match why {
            Why::Call {
                contract,
                signature,
                args,
            } => {
                let (target, name) = self.account(contract)?;
                let of_target = name.map(|name| ResolvedName {
                    name,
                    address: target,
                });
                let mut resolved: Vec<ResolvedName> = of_target.into_iter().collect();
                let call = self.call(target, signature, args, &mut resolved)?;
                let resumes = self.read.delta == Baseline::Since;
                let viewed = Viewed {
                    resolved,
                    ..self.viewed(call, resumes)?
                };
                Ok(Answer::Viewed(Box::new(viewed)))
            }
            Why::Handle(handle) => match self.subject(&Target::Handle(handle.clone()))? {
                // A handle is of a View that was seen, so what happened since
                // is what there is to say.
                Subject::View(view) => {
                    let resumes = self.read.delta != Baseline::Reset;
                    let viewed = Viewed {
                        resolved: view.resolved,
                        ..self.viewed(view.call, resumes)?
                    };
                    Ok(Answer::Viewed(Box::new(viewed)))
                }
                Subject::Write(fact) => Ok(Answer::Written(Box::new(self.written(*fact)?))),
                Subject::Account(..) => Err(usage(format!(
                    "{handle} is a contract, and `why` also takes one of its functions, such as `ethm why {handle} 'totalSupply()(uint256)'`"
                ))),
                _ => Err(usage(format!(
                    "{handle} is a transaction: `why` takes one of its writes, and `ethm show {handle} --writes` lists them"
                ))),
            },
        }
    }

    /// The verified ABI of the code an account runs.
    fn abi(&self, identity: &CodeIdentity) -> Result<Option<JsonAbi>> {
        let source = self.layouts.source(identity)?;
        // An ABI this cannot read only leaves a call without its names.
        Ok(source.and_then(|source| serde_json::from_value(source.abi.clone()).ok()))
    }

    /// The View that is meant. The ENS names among its arguments go into
    /// `resolved`.
    fn call(
        &self,
        target: Address,
        signature: &str,
        args: &[String],
        resolved: &mut Vec<ResolvedName>,
    ) -> Result<ViewCall> {
        let header = self.asked()?;
        let at = StatePoint::end(header.hash());
        let identity = self.layouts.identity(target, at)?;
        if !identity.has_code() {
            return Err(missing(format!(
                "{target} has no code at block {}",
                header.number()
            )));
        }
        let abi = self.abi(&identity)?;
        let function = function(signature, args.len(), abi.as_ref())?;
        // A name that could not be looked up for lack of an answer is no wrong
        // argument, and is said as what it is.
        let mut stopped = None;
        let mut names = |name: &str| {
            let (address, name) = self.account(&named(name)?).map_err(|failed| {
                let words = failed.message.clone();
                stopped = Some(failed);
                words
            })?;
            let found = name.map(|name| ResolvedName { name, address });
            let is_new = |it: &ResolvedName| !resolved.contains(it);
            resolved.extend(found.filter(is_new));
            Ok(address)
        };
        let view = ViewCall::with_names(target, function, args, &mut names);
        match stopped {
            Some(failed) => Err(failed),
            None => Ok(view?),
        }
    }

    // --- A View ---

    /// Runs a View, and says what moved it. With `resumes` that is since
    /// this session last saw it, and otherwise in the block asked about.
    fn viewed(&self, call: ViewCall, resumes: bool) -> Result<Viewed> {
        let to = self.asked()?;
        let view = Thing::View(Box::new(call.clone().into()));
        let of = format!("{} {}", self.read.chain, key(self.read.chain.into(), &view));
        let seen = self.session().watched(&of).cloned();
        let mut reorg = None;
        let mut start: Option<(Header, Option<ViewEval>)> = None;
        // The watch goes forward only, unless a reorg took its block.
        let mut moves_on = true;
        if let Some(seen) = &seen {
            let (first, undone) = self.resume(seen.at)?;
            let behind = first > to.number() + 1;
            moves_on = !behind;
            if resumes && !behind {
                start = Some(if undone.is_some() {
                    (self.state.find(BlockId::Number(first - 1))?, None)
                } else {
                    (self.state.header(seen.at.hash)?, Some(seen.eval()))
                });
                reorg = undone;
            }
        }
        let resumed = start.is_some();
        // The block before can be one that is not served.
        let start = match start {
            Some(start) => Some(start),
            None => served(self.state.header(to.parent_hash()).map_err(Failed::from))?
                .map(|before| (before, None)),
        };
        // And so can the state there.
        let start = match start {
            Some((from, Some(prev))) => Some((from, prev)),
            Some((from, None)) => {
                served(eval_at(self.state, &from, &call.spec).map_err(Failed::from))?
                    .map(|prev| (from, prev))
            }
            None => None,
        };
        let after = start.as_ref().map(|(from, _)| cursor(from));
        let naming = Naming::default();
        let path = match start {
            Some((from, prev)) => self.follow(&call, &from, prev, &to, &naming)?,
            None => Path {
                last: eval_at(self.state, &to, &call.spec)?,
                moves: Vec::new(),
                untouched: 0,
                gap: None,
            },
        };
        let end = StatePoint::end(to.hash());
        let read = &path.last.reads;
        self.uses_given(naming.given.get() || self.given_reads(read, end)?)?;
        if moves_on {
            let seen = Watched::new(cursor(&to), &path.last);
            self.note(Note::Watched(of, Box::new(seen)));
        }
        let mut accounts: BTreeSet<Address> = path
            .moves
            .iter()
            .flat_map(|moved| moved.facts.iter().map(|fact| fact.account))
            .collect();
        accounts.insert(call.spec.target);
        let accounts: Vec<Address> = accounts.into_iter().collect();
        Ok(Viewed {
            block: self.line(&to)?,
            outcome: path.last.outcome,
            reads: path.last.reads,
            checked: path.last.inputs == ValueGrade::Chain,
            after,
            resumed,
            reorg,
            moves: path.moves,
            untouched: path.untouched,
            gap: path.gap,
            names: self.names(&accounts, end)?,
            contradictions: naming.wrong.into_inner(),
            source_problem: self.problem(),
            resolved: Vec::new(),
            call,
        })
    }

    /// Whether a given layout is for an account that a View reads. When the
    /// code of one is not served, nothing says that it is for another.
    fn given_reads(&self, reads: &ReadSet, at: StatePoint) -> Result<bool> {
        if self.layouts.given().is_empty() {
            return Ok(true);
        }
        for account in reads.accounts() {
            let identity = self.layouts.identity(account, at).map_err(Failed::from);
            let Some(identity) = served(identity)? else {
                return Ok(true);
            };
            let described = self.layouts.describe(&identity, at.block)?;
            if described.is_some_and(|described| self.layouts.is_given(&described.layout)) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Takes a View from the end of `from` to the end of `to`. When the
    /// blocks between them cannot be followed, the change is still told, and
    /// that nothing says what made it.
    fn follow(
        &self,
        call: &ViewCall,
        from: &Header,
        prev: ViewEval,
        to: &Header,
        naming: &Naming,
    ) -> Result<Path> {
        let apart = to.number() - from.number();
        let gap = if apart > RANGE {
            format!("{apart} blocks is more than the {RANGE} that are followed")
        } else {
            match self.followed(call, from, prev.clone(), to, naming) {
                Err(error) if error.kind.is_missing() => error.message,
                other => return other,
            }
        };
        let last = eval_at(self.state, to, &call.spec)?;
        let moved = (last.outcome != prev.outcome).then(|| Moved {
            after: cursor(from),
            block: cursor(to),
            committed: false,
            delta: ViewDelta {
                from: prev.at,
                to: last.at,
                old: prev.outcome,
                new: last.outcome.clone(),
                steps: None,
            },
            facts: Vec::new(),
            transactions: BTreeMap::new(),
        });
        Ok(Path {
            last,
            moves: moved.into_iter().collect(),
            untouched: 0,
            gap: Some(gap),
        })
    }

    fn followed(
        &self,
        call: &ViewCall,
        from: &Header,
        prev: ViewEval,
        to: &Header,
        naming: &Naming,
    ) -> Result<Path> {
        let chain = self.state.range(from.number(), to)?;
        // `to` can be named by its hash, or a reorg can come in between. The
        // blocks before it then do not start where the old value holds.
        if chain[0].hash() != from.hash() {
            return Err(missing(format!(
                "the block it is compared with, {}, is on another branch",
                from.number()
            )));
        }
        let blocks = self.state.lists(&chain[1..])?;
        let mut decoded: Vec<Fact> = Vec::new();
        let followed = follow(self.state, &call.spec, prev, &blocks, |block, accounts| {
            let accounts: Vec<Address> = accounts.iter().copied().collect();
            let described = self.with_given(block, &accounts)?;
            let layouts = self.layouts.assign(block, &described, &[])?;
            let block = self.state.block(block.header.hash())?;
            let said = self.decode_for(&block, &layouts, &accounts)?;
            if self.given_describes(&layouts, &accounts) {
                naming.given.set(true);
            }
            naming.wrong.borrow_mut().extend(used_and_wrong(
                &layouts,
                &said.contradictions,
                &said.facts,
            ));
            decoded.extend(said.facts.iter().cloned());
            Ok::<_, Failed>(said.facts)
        })?;
        let numbers: BTreeMap<B256, u64> = chain
            .iter()
            .map(|header| (header.hash(), header.number()))
            .collect();
        let place = |point: StatePoint| Cursor {
            number: numbers.get(&point.block).copied().unwrap_or_default(),
            hash: point.block,
        };
        let moves = followed
            .deltas
            .into_iter()
            .map(|delta| {
                let listed = blocks
                    .iter()
                    .find(|block| block.header.hash() == delta.to.block);
                let mut cited: BTreeSet<B256> = BTreeSet::new();
                let mut transactions = BTreeMap::new();
                // A step of the clock has no transaction to name.
                let mut steps = delta.steps.iter().flatten();
                let block = if steps.any(|step| matches!(step.cause, Cause::Writes { .. })) {
                    Some(self.state.block(delta.to.block)?)
                } else {
                    None
                };
                for step in delta.steps.iter().flatten() {
                    if let Cause::Writes { idx, facts } = &step.cause {
                        cited.extend(facts);
                        let by = block
                            .as_ref()
                            .and_then(|it| transaction_at(&it.transactions, *idx));
                        transactions.extend(by.map(|hash| (*idx, hash)));
                    }
                }
                Ok(Moved {
                    after: place(delta.from),
                    block: place(delta.to),
                    committed: listed.is_some_and(|block| block.committed),
                    facts: decoded
                        .iter()
                        .filter(|fact| cited.contains(&fact.id()))
                        .cloned()
                        .collect(),
                    transactions,
                    delta,
                })
            })
            .collect::<Result<_>>()?;
        Ok(Path {
            last: followed.last,
            moves,
            untouched: followed.skipped,
            gap: None,
        })
    }

    // --- A write ---

    fn written(&self, fact: Fact) -> Result<Written> {
        let block = self.state.block(fact.at.block_hash)?;
        // The same reading `show` gives.
        let shown = self.changes(&block, None, Some(fact.clone()))?;
        let fact = shown.write.unwrap_or(fact);
        let by = match transaction_at(&block.transactions, fact.at.idx) {
            Some(hash) => Some(self.sent(&block, fact.at.idx - 1, hash)?),
            None => None,
        };
        let slot = fact.storage().map(|storage| storage.slot);
        let checks = shown.stream.header.checks.iter().filter(|check| {
            check.idx == fact.at.idx
                && check.account == fact.account
                && slot.is_some_and(|slot| check.slots.contains(&slot))
        });
        Ok(Written {
            block: line(&self.head()?, &block.header, block.trusted),
            logs: checks
                .map(|check| LogCheck {
                    event: check.event.name().into(),
                    log: check.log,
                    matched: check.verdict == Verdict::Matched,
                    verdict: check.verdict.word().into(),
                })
                .collect(),
            fact: Box::new(fact),
            by,
            names: shown.names,
            contradictions: shown.contradictions,
            source_problem: self.problem(),
        })
    }

    fn sent(&self, block: &ethm_state::Block, index: u32, hash: B256) -> Result<Sent> {
        let view = &block.input.txs()[index as usize];
        // What the callee ran when the transaction began.
        let before = StatePoint {
            block: block.header.hash(),
            after: index,
        };
        let asked = |to: Address| -> Result<Option<Asked>> {
            let identity = self.layouts.identity(to, before)?;
            let abi = self.abi(&identity)?;
            Ok(abi
                .and_then(|abi| called(&abi, &view.input))
                .map(|(function, args)| Asked {
                    function: function.name,
                    args,
                }))
        };
        let call = match view.to {
            Some(to) if view.input.len() >= 4 => served(asked(to))?.flatten(),
            _ => None,
        };
        Ok(Sent {
            hash,
            index,
            from: served(self.state.sender(block, index).map_err(Failed::from))?,
            to: view.to,
            input: view.input.clone(),
            call,
            logs: view.logs.len(),
        })
    }

    // --- A token ---

    /// What a contract says of itself as a token: only when it has
    /// `decimals()`, since without it no amount can be scaled.
    ///
    /// Nothing here is needed for a card, so what the node does not serve is
    /// left out.
    pub(super) fn token(&self, identity: &CodeIdentity, at: StatePoint) -> Result<Option<Token>> {
        let Some((running, _)) = identity.running().filter(|_| identity.has_code()) else {
            return Ok(None);
        };
        let state = self.state.at(at)?;
        let Some(code) = served(state.code(running).map_err(Failed::from))? else {
            return Ok(None);
        };
        let calls: Vec<ViewCall> = [DECIMALS, SYMBOL, SUPPLY]
            .into_iter()
            .map(|signature| {
                let function = function(signature, 0, None)?;
                ViewCall::new(identity.account, function, &[])
            })
            .collect::<Result<_, _>>()?;
        // A dispatcher compares the selector with each one it has. Running a
        // function that is not there would only cost requests.
        let has = |call: &ViewCall| code.windows(4).any(|part| part == call.function.selector());
        if !has(&calls[0]) {
            return Ok(None);
        }
        let env = BlockEnv::of(self.state, &self.state.header(at.block)?)?;
        let mut ran = in_parallel(&calls[..2], |call| -> Result<Option<(Value, bool)>> {
            if !has(call) {
                return Ok(None);
            }
            let ran = served(eval(state, &env, &call.spec).map_err(Failed::from))?;
            Ok(ran.and_then(|eval| {
                let value = call.outputs(&eval.outcome)?.pop()?.value;
                Some((value, eval.inputs == ValueGrade::Chain))
            }))
        });
        let symbol = ran.pop().transpose()?.flatten();
        let decimals = ran.pop().transpose()?.flatten();
        let Some((Value::Uint(decimals), decimals_checked)) = decimals else {
            return Ok(None);
        };
        let (symbol, symbol_checked) = match symbol {
            Some((Value::String(symbol), checked)) => (Some(symbol), checked),
            _ => (None, true),
        };
        let probe = |call: &ViewCall| {
            let probe = probe_getter(state, &env, &call.spec).map_err(Failed::from);
            served(probe).map(|probe| probe.and_then(|probe| probe.getter.ok()))
        };
        let supply = if has(&calls[2]) {
            probe(&calls[2])?
        } else {
            None
        };
        Ok(Some(Token {
            decimals: decimals.saturating_to(),
            symbol,
            supply: supply.map(|getter| ValuePlace {
                slot: getter.slot,
                lo: getter.lo,
                bits: getter.bits,
            }),
            checked: decimals_checked && symbol_checked,
        }))
    }

    /// What a contract says of its version, when its verified ABI has a
    /// `version()` that takes nothing and returns text.
    ///
    /// Like [`token`](Self::token) it is left out when it is not served.
    pub(super) fn version(
        &self,
        identity: &CodeIdentity,
        at: StatePoint,
    ) -> Result<Option<Version>> {
        let Some(abi) = self.abi(identity)? else {
            return Ok(None);
        };
        let mut all = abi.function("version").into_iter().flatten();
        let Some(function) = all.find(|function| {
            let reads = matches!(
                function.state_mutability,
                StateMutability::View | StateMutability::Pure
            );
            let outputs: Vec<&str> = function.outputs.iter().map(|output| &*output.ty).collect();
            reads && function.inputs.is_empty() && outputs == ["string"]
        }) else {
            return Ok(None);
        };
        let call = ViewCall::new(identity.account, function.clone(), &[])?;
        let env = BlockEnv::of(self.state, &self.state.header(at.block)?)?;
        let state = self.state.at(at)?;
        let Some(ran) = served(eval(state, &env, &call.spec).map_err(Failed::from))? else {
            return Ok(None);
        };
        let output = call
            .outputs(&ran.outcome)
            .and_then(|mut outputs| outputs.pop());
        Ok(match output.map(|output| output.value) {
            Some(Value::String(text)) if !text.is_empty() => Some(Version {
                text,
                checked: ran.inputs == ValueGrade::Chain,
            }),
            _ => None,
        })
    }
}
