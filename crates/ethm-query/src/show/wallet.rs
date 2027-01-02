//! An account that a key signs for: what it is called and what it holds.

use std::{
    collections::BTreeSet,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use alloy_primitives::{Address, U256, U512};
use alloy_sol_types::{SolCall, sol};
use ethm_providers::{
    Activity, BlockRange, BlockRef, ContractCall, Failure, Head, HistoryProvider, Mined,
    ProviderError, RecentLogs, Resolved, ResolvedBy, Selector, StateQuery,
};

use crate::{
    answer::{ActivityCard, ActivityLine, Blocks, EnsCard, Money, Older, Primary, WalletCard},
    decode,
    engine::{Command, QueryError},
    events::{Ledger, Thing},
    known::Questions,
    logs::USUAL_BLOCKS,
    show::USUAL_HISTORY,
};

/// The longest that is looked for what an account did lately: at a node, where
/// archives are asked too, and for more than is usual. An archive that anybody
/// may ask takes a few questions in a second.
const ACTIVITY_WITHIN: Duration = Duration::from_secs(3);
const ACTIVITY_WITHIN_ARCHIVES: Duration = Duration::from_secs(6);
const HISTORY_WITHIN: Duration = Duration::from_secs(24);
/// How much longer the card waits for what was asked by then.
const LAST_ANSWER: Duration = Duration::from_secs(1);
/// The most tokens without a Label that are looked at.
const MOST_RECENT: usize = 40;

sol! {
    function balanceOf(address account) returns (uint256 held);
}

impl Command<'_> {
    /// One round trip, and one more when it runs code whose name is not known.
    /// The tokens with a Label are looked at, and those that moved to the
    /// account or from it lately: a node cannot say which others it holds.
    ///
    /// `history` is how many transactions of its own are looked for at most, and
    /// how many of others.
    ///
    /// What is at the address need not be known before. None is for one that
    /// turns out to be a contract.
    pub(super) fn wallet_card(
        &mut self,
        resolved: &Resolved,
        history: usize,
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
            self.ask_token(&mut questions, *token);
        }
        let look = self.look(&[address], &mut questions);
        let query = StateQuery {
            calls: questions.calls.clone(),
            accounts: vec![address],
            hints: look.hints.clone(),
            ..StateQuery::default()
        };
        let at = BlockRef::At(self.pin()?.pinned());
        let ens_block = self.ens_block()?;
        // Whose name an address is, is for ENS to say, at the same time.
        // So is what it did lately, which only its node is asked.
        let head = self.pin()?;
        let range = BlockRange {
            from: (head.number + 1).saturating_sub(USUAL_BLOCKS),
            to: head.number,
        };
        let within = match self.rpc.has_archives() {
            _ if history > USUAL_HISTORY => HISTORY_WITHIN,
            true => ACTIVITY_WITHIN_ARCHIVES,
            false => ACTIVITY_WITHIN,
        };
        let soon = Instant::now() + within;
        let until = self.until.map_or(soon, |until| until.min(soon));
        let (send, activity) = mpsc::channel();
        let (rpc, chain_id) = (self.rpc.aside(), self.engine.chain.chain_id);
        // Nobody waits for it when its node takes too long.
        thread::spawn(move || {
            let lately = RecentLogs::over(&rpc, Some(until));
            let did = lately.activity(chain_id, address, range, history);
            // An index knows of more tokens than those that moved lately.
            let did = did.and_then(|mut did| {
                let mut held = lately.holdings(chain_id, address)?;
                held.retain(|it| !did.tokens.contains(it));
                did.tokens.extend(held);
                Ok(did)
            });
            // Nobody waits for it any more when that fails.
            drop(send.send(did));
        });
        let (answer, primary) = thread::scope(|scope| {
            let ens = self.engine.ens.as_ref();
            let primary = ens.map(|ens| scope.spawn(|| ens.reverse(&[address], ens_block)));
            let answer = self.rpc.read(at, &query);
            (answer, primary.map(|it| it.join()))
        });
        let mut answer = answer?;
        questions.hear(std::mem::take(&mut answer.calls));
        self.looked(&look, &answer, &questions)?;
        let Some(delegate) = self.wallets.get(&address).copied() else {
            return Ok(None);
        };
        let state = answer.accounts.pop().expect("one was asked")?;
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
            storage: None,
            balance: state.balance,
            tokens: Vec::new(),
            checked: tokens.len(),
            checked_recent: 0,
            silent: 0,
            activity: None,
        };
        let mut root = None;
        if let Some(delegate) = delegate {
            root = Some(self.ask_root(address)?);
            // The code it runs is a contract like any other.
            self.settle(&[delegate])?;
            card.delegate = Some(self.party(delegate));
        }
        let left = (until + LAST_ANSWER).saturating_duration_since(Instant::now());
        let activity = match activity.recv_timeout(left) {
            Ok(Ok(activity)) if is_of(&activity, head) => Some(activity),
            Ok(Ok(_)) => {
                let replaced = QueryError::replaced(&self.rpc);
                self.note(&format!("what it did lately is missing: {replaced}"));
                None
            }
            Ok(Err(error)) => {
                self.note(&format!("what it did lately is missing: {error}"));
                None
            }
            Err(_) => {
                self.note("what it did lately was not found in time: another node can be named with --rpc");
                None
            }
        };
        let mut tokens = tokens;
        let mut recent = Questions::default();
        if let Some(activity) = activity {
            let mut others = activity.tokens.clone();
            others.retain(|it| !tokens.contains(it));
            others.truncate(MOST_RECENT);
            card.checked_recent = others.len();
            let more = others.iter().map(|it| held(*it)).collect();
            let (did, said) = self.activity_card(address, range, activity, &others, more)?;
            card.activity = Some(did);
            recent = said;
            tokens.extend(others);
        }
        for token in &tokens {
            let held = held(*token);
            let raw = questions.returned(&held).or_else(|| recent.returned(&held));
            let raw = raw.filter(|it| it.len() == 32);
            let Some(raw) = raw.map(|it| U256::from_be_slice(&it)) else {
                card.silent += 1;
                continue;
            };
            if !raw.is_zero() {
                let of = match self.token(*token) {
                    Some(token) => Ok(token),
                    None => Err(self.party(*token)),
                };
                card.tokens.push(Money::new(of, U512::from(raw), false));
            }
        }
        card.storage = root.and_then(|it| it.get());
        Ok(Some(card))
    }

    /// What an account did, with names, and what `more` gave, which is asked
    /// in the same round trip. The names are those that the session knows, a
    /// Label or a signature: asking what each contract is would take longer
    /// than all the rest.
    fn activity_card(
        &mut self,
        account: Address,
        range: BlockRange,
        activity: Activity,
        others: &[Address],
        more: Vec<ContractCall>,
    ) -> Result<(ActivityCard, Questions), QueryError> {
        let mut all: Vec<&Mined> = activity.sent.iter().chain(&activity.received).collect();
        let place = |it: &Mined| -> (u64, u64) {
            let receipt = &it.receipt;
            (receipt.block_number.to(), receipt.transaction_index.to())
        };
        all.sort_by_key(|it| std::cmp::Reverse(place(it)));
        let mut lefts = Vec::new();
        for it in &all {
            let mut ledger = Ledger::default();
            if it.receipt.succeeded() == Some(true) {
                let sent = &it.transaction;
                let to = sent.to.or(it.receipt.contract_address).unwrap_or_default();
                let coin = Thing::Token(Address::ZERO);
                ledger.moves(sent.from, to, coin, sent.value, sent.hash);
                for log in &it.receipt.logs {
                    self.enter(&mut ledger, log);
                }
            }
            lefts.push(ledger.left(account));
        }
        let of = |thing: &Thing| match thing {
            Thing::Token(token) if !token.is_zero() => Some(*token),
            _ => None,
        };
        let mut tokens = others.to_vec();
        tokens.extend(lefts.iter().flatten().filter_map(|it| of(&it.thing)));
        let around = all
            .iter()
            .flat_map(|it| it.transaction.to.into_iter().chain([it.transaction.from]));
        let around: Vec<Address> = around.filter(|it| *it != account).collect();
        let said = self.name_tokens(&tokens, &around, more)?;
        let calls = all.iter().filter(|it| it.transaction.to.is_some());
        let selectors = calls.filter_map(|it| decode::selector(&it.transaction.input));
        let selectors: BTreeSet<Selector> = selectors.map(Selector::Function).collect();
        self.wait_for_signatures();
        let signatures = self.signatures(selectors.into_iter().collect());
        let lines = all.iter().zip(&lefts).map(|(it, left)| ActivityLine {
            hash: it.transaction.hash,
            block: it.receipt.block_number.to(),
            from: self.party(it.transaction.from),
            to: it.transaction.to.map(|to| self.party(to)),
            succeeded: it.receipt.succeeded(),
            call: self.called_kind(&it.transaction, &signatures),
            net: self.monies(left),
        });
        let card = ActivityCard {
            transactions: lines.collect(),
            blocks: Blocks {
                from: activity.range.from,
                to: activity.range.to,
                seconds: None,
                asked: (activity.range.from != range.from).then_some(range.from),
            },
            more: activity.more,
            older: activity.older.map(|why| match why {
                ProviderError::Node(it) if it.failure == Failure::TooOld => Older::NotKept,
                other => Older::Failed(other.to_string()),
            }),
        };
        Ok((card, said))
    }
}

/// Whether what an account did in the newest block is of the block that the
/// card is of. Everything before it was looked for by numbers alone.
fn is_of(activity: &Activity, head: Head) -> bool {
    let mut all = activity.sent.iter().chain(&activity.received);
    all.all(|it| {
        let receipt = &it.receipt;
        receipt.block_number.to::<u64>() < head.number || receipt.block_hash == head.hash
    })
}
