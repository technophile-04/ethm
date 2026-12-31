//! An account that a key signs for: what it is called and what it holds.

use std::thread;

use alloy_primitives::{Address, U256};
use alloy_sol_types::{SolCall, sol};
use ethm_providers::{BlockRef, ContractCall, Resolved, ResolvedBy, StateQuery};

use crate::{
    answer::{EnsCard, Money, Primary, WalletCard},
    engine::{Command, QueryError},
    known::Questions,
};

sol! {
    function balanceOf(address account) returns (uint256 held);
}

impl Command<'_> {
    /// One round trip, and one more when it runs code whose name is not known.
    /// Only the tokens with a Label are looked at: a node cannot say which
    /// others an account holds.
    ///
    /// What is at the address need not be known before. None is for one that
    /// turns out to be a contract.
    pub(super) fn wallet_card(
        &mut self,
        resolved: &Resolved,
    ) -> Result<Option<WalletCard>, QueryError> {
        let address = resolved.address;
        let labels = &self.engine.labels;
        let tokens: Vec<Address> = labels.tokens().map(|it| it.address).collect();
        let mut questions = Questions::default();
        let held = |token: Address| {
            ContractCall::new(token, balanceOfCall { account: address }.abi_encode())
        };
        for token in &tokens {
            questions.ask(held(*token));
            if self.token(*token).is_none() {
                questions.ask_token(*token);
            }
        }
        let hints = self.unknown(&[address]);
        let query = StateQuery {
            calls: questions.calls.clone(),
            accounts: vec![address],
            hints: hints.clone(),
            ..StateQuery::default()
        };
        let at = BlockRef::At(self.pin()?.pinned());
        let ens_block = self.ens_block()?;
        // Whose name an address is, is for ENS to say, at the same time.
        let (answer, primary) = thread::scope(|scope| {
            let ens = self.engine.ens.as_ref();
            let primary = ens.map(|ens| scope.spawn(|| ens.reverse(&[address], ens_block)));
            let answer = self.rpc.read(at, &query);
            (answer, primary.map(|it| it.join()))
        });
        let mut answer = answer?;
        if !hints.accounts.is_empty() {
            self.learned(&hints, &answer)?;
        }
        let Some(delegate) = self.wallets.get(&address).copied() else {
            return Ok(None);
        };
        let state = answer.accounts.pop().expect("one was asked")?;
        questions.hear(answer.calls);
        self.hear_tokens(&questions);
        if let Some(failure) = questions.unanswered() {
            self.note(&format!("not every token was read: {failure}"));
        }

        let primary = match primary {
            Some(Ok(Ok(mut names))) => Some(names.pop().flatten()),
            Some(Ok(Err(error))) => {
                self.note(&format!("its primary name is not known: {error}"));
                None
            }
            Some(Err(panic)) => std::panic::resume_unwind(panic),
            None => None,
        };
        let by_name = matches!(resolved.by, ResolvedBy::Ens { .. });
        let (ens_name, ens) = match (by_name, primary) {
            (true, primary) => {
                let primary = match primary {
                    None => Primary::Unknown,
                    Some(None) => Primary::NotSet,
                    Some(Some(name)) if name == resolved.name => Primary::Same,
                    Some(Some(name)) => Primary::Other(name),
                };
                let ens = EnsCard::of(&resolved.by, primary);
                (Some(resolved.name.clone()), ens)
            }
            (false, Some(Some(name))) => {
                let ens = EnsCard {
                    resolver: None,
                    gateways: Vec::new(),
                    primary: Primary::Same,
                };
                (Some(name), Some(ens))
            }
            (false, _) => (None, None),
        };

        let mut card = WalletCard {
            account: self.party(address),
            ens_name,
            ens,
            nonce: state.nonce,
            delegate: None,
            balance: state.balance,
            tokens: Vec::new(),
            checked: tokens.len(),
            silent: 0,
        };
        for token in &tokens {
            let raw = questions
                .returned(&held(*token))
                .filter(|it| it.len() == 32);
            let Some(raw) = raw.map(|it| U256::from_be_slice(&it)) else {
                card.silent += 1;
                continue;
            };
            if !raw.is_zero() {
                let of = match self.token(*token).flatten() {
                    Some(token) => Ok(token),
                    None => Err(self.party(*token)),
                };
                card.tokens.push(Money::new(of, raw, false));
            }
        }
        if let Some(delegate) = delegate {
            // The code it runs is a contract like any other.
            self.learn(&[delegate])?;
            card.delegate = Some(self.party(delegate));
        }
        Ok(Some(card))
    }
}
