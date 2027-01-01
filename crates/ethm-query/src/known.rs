//! What is known of the contracts and tokens that a command meets.

use std::{
    collections::BTreeMap,
    sync::{Mutex, MutexGuard, PoisonError},
};

use alloy_json_abi::JsonAbi;
use alloy_primitives::{Address, B256, Bytes, bytes};
use alloy_sol_types::SolValue;
use ethm_providers::{Called, Code, ContractCall, Described, NameOrigin, RpcFailure};
use ethm_state::ProxyPattern;
use serde_json::Value;

use crate::{
    amount::Token,
    answer::{CodeCard, SourceCard},
    units,
};

/// The most contracts or tokens that are kept. They are asked for again after.
const MOST: usize = 2_000;
/// The longest symbol that is kept.
const LONGEST_SYMBOL: usize = 40;

pub(crate) const DECIMALS: Bytes = bytes!("313ce567");
const SYMBOL: Bytes = bytes!("95d89b41");

/// Whose code a contract runs in place of its own.
#[derive(Clone, Debug)]
pub(crate) struct Running {
    pub(crate) pattern: ProxyPattern,
    pub(crate) address: Address,
    /// None when there is no code.
    pub(crate) code: Option<CodeCard>,
}

/// The names for some code.
#[derive(Clone, Debug)]
pub(crate) struct Names {
    pub(crate) name: String,
    pub(crate) origin: NameOrigin,
    pub(crate) abi: JsonAbi,
    pub(crate) card: SourceCard,
    /// The compiler's storage layout, when it came with the names.
    pub(crate) layout: Option<Value>,
}

impl From<Described> for Names {
    fn from(it: Described) -> Self {
        Self {
            card: SourceCard::from(&it),
            name: it.name,
            origin: it.origin,
            abi: it.abi,
            layout: it.storage_layout,
        }
    }
}

/// A contract as it was last seen. All that says whose code it runs is looked
/// at again in every block that it is asked at: its code, its slots, what its
/// beacon says and the code behind it. When any of them is another one, it is
/// learned again.
#[derive(Clone, Debug)]
pub(crate) struct Contract {
    pub(crate) code: CodeCard,
    /// The slots that can say whose code it runs, with their values.
    pub(crate) slots: Vec<(B256, B256)>,
    /// The beacon that says whose code it runs, when one does.
    pub(crate) beacon: Option<Address>,
    pub(crate) running: Option<Running>,
    pub(crate) names: Option<Names>,
}

impl From<&Described> for SourceCard {
    fn from(it: &Described) -> Self {
        Self {
            name: it.name.clone(),
            origin: it.origin,
            compiler: it.compiler.clone(),
            files: it.files.len(),
        }
    }
}

impl Names {
    /// Adds what a proxy can be asked and told itself. What it runs goes
    /// first.
    pub(crate) fn beside(&mut self, proxy: JsonAbi) {
        for (name, all) in proxy.functions {
            let known = self.abi.functions.entry(name).or_default();
            for it in all {
                if !known.iter().any(|one| one.selector() == it.selector()) {
                    known.push(it);
                }
            }
        }
        for (name, all) in proxy.events {
            self.abi.events.entry(name).or_insert(all);
        }
        for (name, all) in proxy.errors {
            self.abi.errors.entry(name).or_insert(all);
        }
    }
}

impl Contract {
    /// Its ABI, with where that came from.
    pub(crate) fn abi(&self) -> Option<(&JsonAbi, NameOrigin)> {
        self.names.as_ref().map(|it| (&it.abi, it.origin))
    }
}

impl CodeCard {
    pub(crate) fn of(code: &Code) -> Self {
        Self {
            hash: code.hash(),
            size: code.bytes().len(),
        }
    }
}

/// What is kept from one command to the next.
///
/// It holds what every session would find too. Whether a session is shown a
/// name out of it is for the one who asks: see [`crate::Handles::accounts`].
pub(crate) struct Memory<K, T>(Mutex<BTreeMap<K, T>>);

impl<K, T> Default for Memory<K, T> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<K: Ord, T: Clone> Memory<K, T> {
    fn held(&self) -> MutexGuard<'_, BTreeMap<K, T>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn get(&self, of: &K) -> Option<T> {
        self.held().get(of).cloned()
    }

    pub(crate) fn keep(&self, of: K, it: T) {
        let mut held = self.held();
        if held.len() >= MOST {
            held.clear();
        }
        held.insert(of, it);
    }

    pub(crate) fn forget(&self, of: &K) {
        self.held().remove(of);
    }
}

/// Calls that go out together, each once, and what came of them.
#[derive(Clone, Default)]
pub(crate) struct Questions {
    pub(crate) calls: Vec<ContractCall>,
    answers: Vec<Result<Called, RpcFailure>>,
    tokens: Vec<Address>,
}

impl Questions {
    /// Adds a call, and says which one it is.
    pub(crate) fn ask(&mut self, call: ContractCall) -> usize {
        let known = self.calls.iter().position(|it| *it == call);
        known.unwrap_or_else(|| {
            self.calls.push(call);
            self.calls.len() - 1
        })
    }

    /// Asks a token for its decimals and its symbol.
    pub(crate) fn ask_token(&mut self, token: Address) {
        if !self.tokens.contains(&token) {
            self.tokens.push(token);
            self.ask(ContractCall::new(token, DECIMALS));
            self.ask(ContractCall::new(token, SYMBOL));
        }
    }

    pub(crate) fn hear(&mut self, answers: Vec<Result<Called, RpcFailure>>) {
        self.answers = answers;
    }

    pub(crate) fn answer_to(&self, call: &ContractCall) -> Option<&Result<Called, RpcFailure>> {
        self.answer(self.calls.iter().position(|it| it == call)?)
    }

    pub(crate) fn answer(&self, at: usize) -> Option<&Result<Called, RpcFailure>> {
        self.answers.get(at)
    }

    /// Why the first call that got no answer got none. A revert is an answer.
    pub(crate) fn unanswered(&self) -> Option<&RpcFailure> {
        self.answers.iter().find_map(|it| it.as_ref().err())
    }

    /// What a call returned.
    pub(crate) fn returned(&self, call: &ContractCall) -> Option<Bytes> {
        match self.answer_to(call)? {
            Ok(Called::Returned(bytes)) => Some(bytes.clone()),
            _ => None,
        }
    }

    /// The tokens that were asked and what each said. One that has no decimals
    /// is None, and one whose node did not answer is left out.
    pub(crate) fn tokens(&self) -> Vec<(Address, Option<Token>)> {
        let of = |token: &Address| {
            let call = ContractCall::new(*token, DECIMALS);
            let at = self.calls.iter().position(|it| *it == call)?;
            self.answers.get(at)?.as_ref().ok()?;
            let decimals = self.returned(&call).and_then(|it| units::decimals(&it));
            let symbol = self.returned(&ContractCall::new(*token, SYMBOL));
            let symbol = symbol.map(|it| symbol_in(&it)).unwrap_or_default();
            Some((
                *token,
                decimals.and_then(|it| Token::said(*token, it, symbol)),
            ))
        };
        self.tokens.iter().filter_map(of).collect()
    }
}

/// A symbol as tokens give it: a string, or 32 bytes with zeros at the end.
fn symbol_in(answer: &[u8]) -> String {
    let symbol = match String::abi_decode(answer) {
        Ok(symbol) => symbol,
        Err(_) if answer.len() == 32 => {
            let end = answer.iter().position(|byte| *byte == 0).unwrap_or(32);
            String::from_utf8_lossy(&answer[..end]).into_owned()
        }
        Err(_) => String::new(),
    };
    symbol.chars().take(LONGEST_SYMBOL).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_symbol_is_a_string_or_a_word() {
        assert_eq!(symbol_in(&"USDC".abi_encode()), "USDC");
        let mut word = [0; 32];
        word[..3].copy_from_slice(b"MKR");
        assert_eq!(symbol_in(&word), "MKR");
        assert_eq!(symbol_in(&[]), "");
        assert_eq!(
            symbol_in(&"x".repeat(500).abi_encode()).len(),
            LONGEST_SYMBOL
        );
    }

    #[test]
    fn a_call_goes_out_once() {
        let mut questions = Questions::default();
        let token = Address::repeat_byte(1);
        questions.ask_token(token);
        questions.ask_token(token);
        assert_eq!(questions.ask(ContractCall::new(token, SYMBOL)), 1);
        assert_eq!(questions.calls.len(), 2);
        // Nothing was heard yet, so nothing is known of it.
        assert_eq!(questions.tokens(), Vec::new());
    }
}
