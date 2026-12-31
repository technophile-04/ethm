//! A contract: its code, its source, and what it says of itself.

use alloy_json_abi::{Function, StateMutability};
use alloy_primitives::{Address, Bytes, U256};
use alloy_sol_types::{SolCall, sol};
use ethm_providers::{
    BlockRef, Called, ContractCall, MULTICALL3, Resolved, ResolvedBy, StateQuery,
};
use ethm_state::ProxyPattern;
use ethm_views::{ViewSpec, decoded};

use crate::{
    answer::{ContractCard, ProxyCard, Read},
    decode,
    engine::{Command, QueryError},
    known::Questions,
};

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
    /// The contract is looked at again in it. None when it runs other code than
    /// what was known of it.
    pub(super) fn contract_card(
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
        self.learn_named(named)?;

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
        let running = contract.running.as_ref();
        // A proxy stays one when its beacon names no code.
        let of_beacon = contract.beacon.map(|_| ProxyPattern::Beacon);
        let pattern = running.map(|it| it.pattern).or(of_beacon);
        let proxy = pattern.map(|pattern| ProxyCard {
            pattern,
            beacon: contract.beacon.map(|it| self.party(it)),
            implementation: running.map(|it| self.party(it.address)),
            code: running.and_then(|it| it.code.clone()),
        });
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
            reads: said,
            readable: readable.len(),
        }))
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
