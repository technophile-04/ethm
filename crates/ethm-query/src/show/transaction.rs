//! A transaction: what it called, and what moved.

use std::{panic::resume_unwind, thread};

use alloy_eips::eip7702::{self, SignedAuthorization};
use alloy_primitives::{Address, B256, FixedBytes};
use ethm_providers::{
    Authorization, BlockRef, Failure, FunctionName, Log, Pinned, Receipt, RpcFailure, Selector,
};
use ethm_state::{State, StateError};

use crate::{
    answer::{Answer, At, Authorized, CallCard, Data, DecodedEvent, TransactionCard},
    badge::ValueWord,
    decode,
    engine::{Command, HandleError, Meant, QueryError},
    events::{Ledger, Thing},
    known::Questions,
    logs,
    replay::again,
};

impl Command<'_> {
    /// The event that a handle names, read again from the receipt of its
    /// transaction. With `proofs` the receipt is held against the header of
    /// its block.
    ///
    /// A handle outlives the block, and a transaction that a reorg moved to
    /// another block has made another event there. So it names nothing then.
    pub(crate) fn event_of(
        mut self,
        handle: &str,
        proofs: Option<&State>,
    ) -> Result<Answer, QueryError> {
        let Meant::Event {
            block,
            transaction,
            index,
        } = self.handles.resolve(handle)?
        else {
            return Err(HandleError::Wrong(format!("{handle} is no event")).into());
        };
        let found = match proofs {
            None => self.told_event(block, transaction, index)?,
            Some(state) => self.proven_event(state, block, transaction, index)?,
        };
        let Some((log, is_proven)) = found else {
            return Err(QueryError::Handle(HandleError::Gone(format!(
                "{handle} is not on the chain any more: its transaction is in another block since, or in none"
            ))));
        };
        let logs = std::slice::from_ref(&log);
        let by = [log.address];
        self.wants(log.address, None::<FunctionName>);
        let questions = match self.settled(|command| command.names_around(&by, logs.iter())) {
            Ok(questions) => questions,
            // What was emitted is in the receipt still.
            Err(QueryError::Node(failure)) => {
                self.note(&format!(
                    "what its contracts said in that block is missing: {failure}"
                ));
                self.drop_unsettled();
                Questions::default()
            }
            Err(error) => return Err(error),
        };
        let signatures = self.signatures_around(logs.iter(), Vec::new());
        let event = self.decoded(&log, &questions, &signatures);
        let names = event.names().to_vec();
        if proofs.is_some() {
            self.note(match is_proven {
                true => logs::WHOLE_NUMBERS,
                false => logs::UNSIGNED,
            });
        }
        let mut answer = self.finish(Data::Event(Box::new(event)), names);
        if is_proven {
            answer.trust.values = ValueWord::Proven;
        }
        Ok(answer)
    }

    /// The log as a node says it. None when it is not in that block now.
    fn told_event(
        &mut self,
        block: B256,
        transaction: B256,
        index: u64,
    ) -> Result<Option<(Log, bool)>, QueryError> {
        let sent = self.rpc.transaction(transaction)?;
        let is_there = sent.block().is_some_and(|(at, _)| at.hash == block);
        if is_there && sent.receipt.is_none() {
            return Err(QueryError::Node(RpcFailure {
                node: self.rpc.node(),
                method: "eth_getTransactionReceipt",
                failure: Failure::TooOld,
            }));
        }
        let receipt = sent.receipt.filter(|it| it.block_hash == block);
        let Some(receipt) = receipt else {
            return Ok(None);
        };
        let pinned = Pinned {
            number: receipt.block_number.to(),
            hash: block,
        };
        let mut logs = receipt.logs.into_iter();
        let Some(log) = logs.find(|it| it.log_index.to::<u64>() == index) else {
            return Ok(None);
        };
        self.about = Some(Some(At {
            number: pinned.number,
            hash: pinned.hash,
            time: None,
            is_final: sent.is_final,
        }));
        self.at = BlockRef::At(pinned);
        Ok(Some((log, false)))
    }

    /// The log as the header of its block commits to it, and whether somebody
    /// signed for that header. None when the block is not on the chain now.
    fn proven_event(
        &mut self,
        state: &State,
        block: B256,
        transaction: B256,
        index: u64,
    ) -> Result<Option<(Log, bool)>, QueryError> {
        let header = state.header(block)?;
        if !state.is_canonical(header.number(), block)? {
            return Ok(None);
        }
        let is_proven = state.is_trusted(&header)?;
        self.hold_checked(&header);
        let finalized = state.head()?.finalized.number();
        self.is_final = is_proven.then_some(header.number() <= finalized);
        let emitted = state.emitted(std::slice::from_ref(&header))?;
        let mut logs = emitted.iter().flat_map(logs::logs_of);
        let log =
            logs.find(|it| it.transaction_hash == transaction && it.log_index.to::<u64>() == index);
        match log {
            Some(log) => Ok(Some((log, is_proven))),
            // The handle was given by what a node said.
            None => Err(StateError::Other {
                asked: format!("log {index} of transaction {transaction}"),
                served: format!("block {}, which has no such event", header.number()),
            }
            .into()),
        }
    }

    /// The transaction with its receipt, then what is at the address it
    /// called and what its tokens are, both in its own block.
    pub(crate) fn transaction(mut self, hash: B256) -> Result<Answer, QueryError> {
        let sent = self.rpc.transaction(hash)?;
        // A node keeps in which block it is for longer than its receipt.
        let place = sent.block();
        let (transaction, receipt) = (sent.transaction, sent.receipt);
        let logs: Vec<Log> = receipt.iter().flat_map(|it| it.logs.clone()).collect();
        self.about = Some(place.map(|(block, _)| At {
            number: block.number,
            hash: block.hash,
            time: None,
            is_final: sent.is_final,
        }));

        // All that is asked from here on is what something is called, and that
        // is a matter of the block: a token or a proxy can be another one
        // since.
        if let Some((block, _)) = place {
            self.at = BlockRef::At(block);
        }
        let selector = decode::selector(&transaction.input).filter(|_| transaction.to.is_some());
        if let Some(to) = transaction.to {
            self.wants(to, selector.map(FunctionName::Selector));
        }
        let signed = transaction.authorization_list.iter().flatten();
        let signed: Vec<(&Authorization, Option<Address>)> =
            signed.map(|it| (it, signer_of(it))).collect();
        // Why it reverted takes a run of its own, beside the names.
        let reverted = receipt.as_ref().filter(|it| it.succeeded() == Some(false));
        let block = reverted.map(|it| Pinned {
            number: it.block_number.to(),
            hash: it.block_hash,
        });
        let chain = &self.engine.chain;
        let (again, named) = thread::scope(|scope| {
            let again = block.map(|it| {
                let (rpc, transaction) = (self.rpc.until(self.until), &transaction);
                scope.spawn(move || again(chain, rpc, transaction, it))
            });
            let to = transaction.to.as_slice();
            let named = self.settled(|command| command.names_around(to, logs.iter()));
            let named = named.and_then(|named| {
                let emits = logs.iter().any(|it| Some(it.address) == transaction.to);
                if selector.is_some() || emits {
                    self.settle_delegate(transaction.to, selector)?;
                }
                Ok(named)
            });
            (again.map(|it| it.join()), named)
        });
        let again = again.map(|it| it.unwrap_or_else(|panic| resume_unwind(panic)));
        let questions = match named {
            Ok(questions) => questions,
            // What moved is in the receipt still. It is shown as it is there,
            // and not by what a contract says in another block.
            Err(QueryError::Node(failure)) => {
                self.note(&format!(
                    "what its contracts said in that block is missing: {failure}"
                ));
                self.drop_unsettled();
                Questions::default()
            }
            Err(error) => return Err(error),
        };

        let called = transaction.to.and_then(|to| self.runs_at(to));
        let abi = called.as_ref().and_then(|it| it.abi());
        let knows = |selector| {
            abi.is_some_and(|(abi, _)| abi.functions().any(|it| it.selector() == selector))
        };
        // One question to the database for all that nobody names.
        let open = selector.filter(|it| !knows(*it)).map(Selector::Function);
        let signatures = self.signatures_around(logs.iter(), open.into_iter().collect());
        let call = (transaction.to.is_some() && !transaction.input.is_empty()).then(|| {
            let known = selector.and_then(|it| signatures.get(&Selector::Function(it)));
            let known = known.map_or(&[][..], Vec::as_slice);
            let mut function = decode::function(&transaction.input, abi, known);
            if let Some(arguments) = function.as_mut().and_then(|it| it.arguments.as_mut()) {
                self.name_accounts(arguments);
            }
            CallCard {
                data: transaction.input.clone(),
                function,
            }
        });
        let events = logs
            .iter()
            .map(|log| self.decoded(log, &questions, &signatures));
        let events: Vec<DecodedEvent> = events.collect();

        let succeeded = receipt.as_ref().and_then(Receipt::succeeded);
        let created = receipt.as_ref().and_then(|it| it.contract_address);
        let mut ledger = Ledger::default();
        let receiver = transaction.to.or(created);
        if let Some(to) = receiver.filter(|_| succeeded == Some(true)) {
            let coin = Thing::Token(Address::ZERO);
            // A contract can have sent it on, and only a trace says so.
            let to = if call.is_some() { Address::ZERO } else { to };
            ledger.moves(transaction.from, to, coin, transaction.value, hash);
        }
        let mut unwraps = false;
        for log in logs.iter().filter(|_| succeeded == Some(true)) {
            unwraps |= self.enter(&mut ledger, log) == Some(true);
        }
        let mut net = ledger.net();
        net.sort_by_key(|(account, _)| *account != transaction.from);
        if unwraps || (call.is_some() && !transaction.value.is_zero() && succeeded == Some(true)) {
            self.note(&format!(
                "what contracts did with {} is in no receipt, so it is not in what moved",
                self.engine.chain.coin.unwrap_or("the chain's own coin")
            ));
        }
        let lacks_receipt = place.is_some() && receipt.is_none();
        if lacks_receipt {
            self.note("its receipt is not on this node any more, so what came of it is not known: name an archive node with --rpc");
        }
        if receipt.is_some() && succeeded.is_none() {
            self.note("its receipt does not say whether it succeeded, so what moved is not known");
        }
        let moved = self.moved(&net);

        let replay = match again {
            None => None,
            Some(Ok(again)) => Some(self.replayed(&again, transaction.to)),
            Some(Err(reason)) => {
                self.note(&format!("why it reverted is not known: {reason}"));
                None
            }
        };
        let gas_used = receipt.as_ref().map(|it| it.gas_used);
        let price = receipt.as_ref().and_then(|it| it.effective_gas_price);
        let delegate = transaction.to.and_then(|to| self.wallets.get(&to).copied());
        let authorizations = signed.iter().map(|(it, signer)| Authorized {
            authority: signer.map(|it| self.party(it)),
            delegate: (!it.address.is_zero()).then(|| self.party(it.address)),
            chain: (!it.chain_id.is_zero()).then_some(it.chain_id),
            nonce: it.nonce,
        });
        let card = TransactionCard {
            hash,
            index: place.map(|(_, index)| index),
            lacks_receipt,
            succeeded,
            from: self.party(transaction.from),
            to: transaction.to.map(|it| self.party(it)),
            delegate: delegate.flatten().map(|it| self.party(it)),
            authorizations: authorizations.collect(),
            created: created.map(|it| self.party(it)),
            value: transaction.value,
            call,
            nonce: transaction.nonce,
            gas_limit: transaction.gas,
            gas_used,
            paid: gas_used
                .zip(price)
                .and_then(|(gas, price)| gas.checked_mul(price)),
            moved,
            events,
            replay,
        };
        let names = card.names();
        Ok(self.finish(Data::Transaction(Box::new(card)), names))
    }

    /// Learns the contract whose code a wallet runs, so that the function of it
    /// has its name, and so have its events.
    fn settle_delegate(
        &mut self,
        to: Option<Address>,
        selector: Option<FixedBytes<4>>,
    ) -> Result<(), QueryError> {
        let behind = self.delegates_of(to.as_slice());
        for delegate in &behind {
            self.wants(*delegate, selector.map(FunctionName::Selector));
        }
        match behind.is_empty() {
            true => Ok(()),
            false => self.settle(&behind),
        }
    }
}

/// The wallet that signed for running the code of a contract. None when the
/// signature is of no key, and the chain skips it then.
fn signer_of(it: &Authorization) -> Option<Address> {
    let parity = u8::try_from(it.y_parity).ok()?;
    let signed = eip7702::Authorization {
        chain_id: it.chain_id,
        address: it.address,
        nonce: it.nonce,
    };
    let signed = SignedAuthorization::new_unchecked(signed, parity, it.r, it.s);
    signed.recover_authority().ok()
}
