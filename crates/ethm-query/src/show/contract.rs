//! A contract: its code, its source, and what it says of itself.

use std::{
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use alloy_json_abi::{Function, StateMutability};
use alloy_primitives::{Address, Bytes, U256};
use alloy_sol_types::{SolCall, sol};
use ethm_providers::{
    BlockRange, BlockRef, Called, ContractCall, Enough, LogFilter, MULTICALL3, NewestLogs,
    Resolved, ResolvedBy, RpcFailure, StateQuery,
};
use ethm_state::ProxyPattern;
use ethm_views::{ViewSpec, decoded};

use crate::{
    answer::{Blocks, ContractCard, Further, ProxyCard, Read, Recent},
    decode,
    engine::{Command, QueryError},
    events::Ledger,
    known::{Contract, Questions},
    logs::{Heard, MOST_EVENTS},
    spans::Needed,
};

/// How many blocks a card looks for events in. A busy token emits thousands in
/// more of them, and a node takes seconds for those.
const RECENT_BLOCKS: u64 = 10;
/// The longest that a card waits for them.
const RECENT_WITHIN: Duration = Duration::from_millis(450);

/// Logs that somebody was asked for.
pub(super) struct Asking {
    range: BlockRange,
    until: Instant,
    heard: mpsc::Receiver<Result<NewestLogs, RpcFailure>>,
}

/// The most functions that are asked.
const MOST_READS: usize = 24;

/// Functions without arguments that say most about a contract, by their names
/// in the standards and in the most used contracts. The others come after in
/// the order of their ABI, and constants last.
const TELLING: [&str; 26] = [
    "name",
    "symbol",
    "decimals",
    "totalSupply",
    "asset",
    "totalAssets",
    "token0",
    "token1",
    "fee",
    "slot0",
    "getReserves",
    "liquidity",
    "tickSpacing",
    "owner",
    "pendingOwner",
    "admin",
    "governor",
    "governance",
    "getOwners",
    "getThreshold",
    "paused",
    "factory",
    "poolManager",
    "protocolFeeController",
    "version",
    "nonce",
];

sol! {
    function getEthBalance(address account) returns (uint256 balance);
}

impl Command<'_> {
    /// One round trip, and one before it when nobody has asked for the head yet.
    /// What it emitted lately is asked for beside that.
    /// The contract is looked at again in it. None when it runs other code than
    /// what was known of it.
    pub(crate) fn contract_card(
        &mut self,
        resolved: &Resolved,
    ) -> Result<Option<ContractCard>, QueryError> {
        let address = resolved.address;
        let contract = self
            .contract(address)
            .ok_or_else(|| QueryError::Usage(format!("there is no contract at {address}")))?;
        let readable = readable(contract.abi().map(|(abi, _)| abi));
        let reads = &readable[..readable.len().min(MOST_READS)];
        let mut questions = Questions::default();
        let specs: Vec<ViewSpec> = reads.iter().map(|it| spec(address, it)).collect();
        let asked: Vec<usize> = specs
            .iter()
            .map(|spec| questions.ask(ContractCall::new(address, spec.call.clone())))
            .collect();
        // The balance as a call, so that all of it is one fold.
        let balance = getEthBalanceCall { account: address }.abi_encode();
        let balance = ContractCall::new(MULTICALL3, balance);
        questions.ask(balance.clone());
        for spec in &specs {
            self.with_rule(spec, |rule, place| {
                self.ask_rule(&mut questions, rule, place);
            });
        }

        // What it runs can be a contract that has a name in this session.
        let behind = contract.running.as_ref().map(|it| it.address);
        let mut about = self.met_before(behind.as_slice());
        about.push(address);
        let look = self.look(&about, &mut questions);
        let mut answer = self.rpc.read(
            self.at,
            &StateQuery {
                calls: questions.calls.clone(),
                hints: look.hints.clone(),
                ..StateQuery::default()
            },
        )?;
        self.hold(answer.head);
        questions.hear(std::mem::take(&mut answer.calls));
        if !self.looked(&look, &answer, &questions)? {
            return Ok(None);
        }
        self.hear_tokens(&questions);
        let mut named = Vec::new();
        for spec in &specs {
            self.with_rule(spec, |rule, place| {
                named.extend(rule.named(place, &|call| questions.returned(call)));
            });
        }
        self.learn_named(named, &Needed::new())?;

        if let Some(failure) = questions.unanswered() {
            self.note(&format!("not every function was read: {failure}"));
        }
        let mut said = Vec::new();
        for ((function, spec), at) in reads.iter().zip(&specs).zip(asked) {
            let Some(Ok(Called::Returned(bytes))) = questions.answer(at) else {
                continue;
            };
            if let Some(outputs) = decoded(&function.outputs, bytes) {
                let mut outputs = decode::shown(outputs);
                self.dress(spec, &mut outputs, &questions);
                said.push(Read {
                    function: function.name.clone(),
                    outputs,
                });
            }
        }
        let balance = match questions.returned(&balance).filter(|it| it.len() == 32) {
            Some(balance) => U256::from_be_slice(&balance),
            // A chain without `Multicall3`.
            None => self.balance(address)?,
        };
        let proxy = self.proxy_card(&contract);
        Ok(Some(ContractCard {
            account: self.party(address),
            ens_name: match resolved.by {
                ResolvedBy::Ens { .. } => Some(resolved.name.clone()),
                ResolvedBy::Label => None,
            },
            code: contract.code.clone(),
            proxy,
            source: contract.names.as_ref().map(|it| it.card.clone()),
            balance,
            storage: None,
            reads: said,
            readable: readable.len(),
            recent: None,
        }))
    }

    /// Whose code a contract runs in place of its own. None when it runs that.
    pub(crate) fn proxy_card(&self, contract: &Contract) -> Option<ProxyCard> {
        let running = contract.running.as_ref();
        // A proxy stays one when its beacon names no code.
        let of_beacon = contract.beacon.map(|_| ProxyPattern::Beacon);
        let pattern = running.map(|it| it.pattern).or(of_beacon)?;
        Some(ProxyCard {
            pattern,
            beacon: contract.beacon.map(|it| self.party(it)),
            implementation: running.map(|it| self.party(it.address)),
            code: running.and_then(|it| it.code.clone()),
        })
    }

    /// Asks for what a contract emitted lately, beside whatever is asked next.
    /// A contract that emits a lot takes a node long, and then the card goes
    /// without it.
    pub(super) fn ask_recent(&mut self, address: Address) -> Result<Asking, QueryError> {
        let head = self.pin()?;
        let range = BlockRange {
            from: (head.number + 1).saturating_sub(RECENT_BLOCKS),
            to: head.number,
        };
        let filter = LogFilter {
            addresses: vec![address],
            topics: Vec::new(),
        };
        let until = Instant::now() + RECENT_WITHIN;
        let enough = Enough {
            logs: Some(MOST_EVENTS),
            until: Some(until),
            ..Enough::default()
        };
        let (send, heard) = mpsc::channel();
        let rpc = self.rpc.aside();
        thread::spawn(move || send.send(rpc.newest_logs(&filter, range, enough)));
        Ok(Asking {
            range,
            until,
            heard,
        })
    }

    /// Takes in what [`Command::ask_recent`] asked for.
    pub(super) fn recent(&mut self, asking: &Asking) -> Option<Recent> {
        let left = asking.until.saturating_duration_since(Instant::now());
        let newest = match asking.heard.recv_timeout(left) {
            Ok(Ok(newest)) => newest,
            Ok(Err(failure)) => {
                self.note(&format!("its last events are missing: {failure}"));
                return None;
            }
            Err(_) => {
                self.note("its last events were not there in time: `ethm logs` waits for them");
                return None;
            }
        };
        let heard: Vec<Heard> = newest.logs.into_iter().map(|it| self.hear(it)).collect();
        let kinds = self.kinds(heard.iter());
        let top = kinds.first().and_then(|(kind, _)| kind.name.as_deref());
        let further = top.and_then(|top| {
            let of_top = heard.iter().find(|it| it.is_called(top))?;
            match self.enter(&mut Ledger::default(), &of_top.log) {
                Some(_) => Some(Further::Net),
                None => of_top.first_indexed().map(Further::Group),
            }
        });
        Some(Recent {
            blocks: Blocks {
                from: newest.from,
                to: asking.range.to,
                seconds: None,
                asked: (newest.from != asking.range.from).then_some(asking.range.from),
            },
            count: heard.len(),
            kinds,
            further,
        })
    }

    fn balance(&mut self, address: Address) -> Result<U256, QueryError> {
        let query = StateQuery {
            accounts: vec![address],
            ..StateQuery::default()
        };
        let at = BlockRef::At(self.pin()?.pinned());
        let mut answer = self.rpc.read(at, &query)?;
        let state = answer.accounts.pop().expect("one was asked")?;
        Ok(state.balance)
    }
}

/// The functions of an ABI that only read and take nothing, the telling ones
/// first.
fn readable(abi: Option<&alloy_json_abi::JsonAbi>) -> Vec<Function> {
    let reads = |it: &&Function| {
        let is_view = matches!(
            it.state_mutability,
            StateMutability::View | StateMutability::Pure
        );
        is_view && it.inputs.is_empty() && !it.outputs.is_empty()
    };
    let rank = |it: &Function| {
        let telling = TELLING.iter().position(|name| *name == it.name);
        let is_constant = !it.name.bytes().any(|byte| byte.is_ascii_lowercase());
        telling.unwrap_or(TELLING.len() + usize::from(is_constant))
    };
    let functions = abi.into_iter().flat_map(|abi| abi.functions());
    let mut functions: Vec<Function> = functions.filter(reads).cloned().collect();
    functions.sort_by_key(rank);
    functions
}

fn spec(target: Address, function: &Function) -> ViewSpec {
    ViewSpec {
        target,
        call: Bytes::copy_from_slice(function.selector().as_slice()),
    }
}
