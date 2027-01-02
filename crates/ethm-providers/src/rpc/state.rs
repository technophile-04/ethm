//! Several questions about state as one.
//!
//! Everything that comes back is of one block, and only its hash names one. A
//! node is free to run the calls of a batch in any order, and a new block can
//! come in between any two of them, so nothing that is asked at `latest` can be
//! held to a head that came beside it. The head is asked first, and everything
//! else by its hash.

use alloy_primitives::{Address, B256, Bytes, U64, U256};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};

use super::{Answer, Called, ContractCall, Rpc, RpcCall, RpcError, block_id, by_hash, held};
use crate::answers::{Block, BlockRef, Pinned, Receipt, Transaction};

/// The head of a block: which one it is, and what a run in it or after it can
/// ask of it. All of it comes with the one question that finds the block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Head {
    /// Its number.
    pub number: u64,
    /// Its hash.
    pub hash: B256,
    /// The hash of the one before.
    pub parent_hash: B256,
    /// Its time in seconds.
    pub timestamp: u64,
    /// Whether it commits to a Change List.
    pub has_change_list: bool,
    /// The gas there is room for.
    pub gas_limit: u64,
    /// The price of gas that is burned, in wei.
    pub base_fee: Option<u64>,
    /// Who gets the fees.
    pub beneficiary: Address,
    /// Its random number.
    pub mix_hash: B256,
    /// What the price of a blob is reckoned from.
    pub excess_blob_gas: Option<u64>,
}

impl Head {
    /// The block, to ask more at.
    pub fn pinned(&self) -> Pinned {
        Pinned {
            number: self.number,
            hash: self.hash,
        }
    }
}

/// What is asked about state, all at one block.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StateQuery {
    /// Calls that only look something up. They are folded, so the caller is
    /// `Multicall3`, and all of them run in one transaction.
    pub calls: Vec<ContractCall>,
    /// Calls that run as somebody wrote them: nobody calls unless the call
    /// says who, and none sees what another one left behind.
    pub alone: Vec<ContractCall>,
    /// Accounts, each with its code, its ETH and its nonce.
    pub accounts: Vec<Address>,
    /// Storage slots.
    pub slots: Vec<(Address, B256)>,
    /// What only says what to ask next.
    pub hints: Hints,
}

/// Accounts and slots that are looked at beside a question.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hints {
    /// Accounts, for their code alone.
    pub codes: Vec<Address>,
    /// Storage slots.
    pub slots: Vec<(Address, B256)>,
}

/// What an account has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountState {
    /// Its code. It is empty when there is none.
    pub code: Bytes,
    /// Its ETH, in wei.
    pub balance: U256,
    /// How many transactions it sent, or contracts it made.
    pub nonce: u64,
}

/// What a node said of state, in the order it was asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateAnswer {
    /// The block that all of it is of.
    pub head: Head,
    /// What came of each call that was folded.
    pub calls: Vec<Answer<Called>>,
    /// What came of each call by itself.
    pub alone: Vec<Answer<Called>>,
    /// Each account.
    pub accounts: Vec<Answer<AccountState>>,
    /// Each slot.
    pub slots: Vec<Answer<B256>>,
    /// Each code of the hints. It is empty when there is none.
    pub hinted_codes: Vec<Answer<Bytes>>,
    /// Each slot of the hints.
    pub hinted_slots: Vec<Answer<B256>>,
}

/// A block with what came of its transactions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WholeBlock {
    /// The block.
    pub block: Block,
    /// Its receipts, in order. A node can be without them.
    pub receipts: Answer<Vec<Receipt>>,
    /// Whether it is final. None when the node does not say.
    pub is_final: Option<bool>,
}

/// A transaction with what came of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SentTransaction {
    /// The transaction.
    pub transaction: Transaction,
    /// What came of it. None while it is in no block, and when nobody who was
    /// asked keeps the receipt any more: see [`SentTransaction::block`].
    pub receipt: Option<Receipt>,
    /// Whether its block is final. None when the node does not say.
    pub is_final: Option<bool>,
}

impl SentTransaction {
    /// The block that it is in and its place there. A node keeps that with the
    /// transaction for longer than the receipt, so only without it is a
    /// transaction in no block.
    pub fn block(&self) -> Option<(Pinned, u64)> {
        let of_receipt = self.receipt.as_ref().map(|it| {
            let place = (it.block_number, it.block_hash);
            (place, it.transaction_index)
        });
        let ((number, hash), index) = of_receipt.or_else(|| self.transaction.place())?;
        let number = number.to();
        Some((Pinned { number, hash }, index.to()))
    }
}

impl Rpc {
    /// Asks about state, all at one block. That takes one round trip, and one
    /// before it for a block that is not named by its hash.
    pub fn read(&self, at: BlockRef, query: &StateQuery) -> Answer<StateAnswer> {
        match at {
            BlockRef::Hash(_) | BlockRef::At(_) => self.glance(at, query),
            _ => {
                let head = self.head(at)?;
                self.state(Ok(head), query, &by_hash(head.pinned()))
            }
        }
    }

    /// What there is at about this block, with its head, always in one round
    /// trip. When `at` has no hash the answers need not be of one block, so
    /// they only say what to ask next.
    pub fn glance(&self, at: BlockRef, query: &StateQuery) -> Answer<StateAnswer> {
        let tag = match at {
            BlockRef::Hash(hash) | BlockRef::At(Pinned { hash, .. }) => {
                json!({ "blockHash": hash })
            }
            _ => block_id(at).1,
        };
        self.state(Err(at), query, &tag)
    }

    /// The head of a block.
    pub fn head(&self, at: BlockRef) -> Answer<Head> {
        let call = block_head(at);
        let said = self.one(call.method, call.params)?;
        self.heard_head(call.method, at, &said)
    }

    /// A block with its receipts, in one round trip.
    pub fn whole_block(&self, at: BlockRef) -> Answer<WholeBlock> {
        const RECEIPTS: &str = "eth_getBlockReceipts";
        let (method, id) = block_id(at);
        let hash = match at {
            BlockRef::Hash(hash) | BlockRef::At(Pinned { hash, .. }) => Some(hash),
            _ => None,
        };
        let kept: Option<(Block, Vec<Receipt>)> =
            hash.and_then(|hash| Some((self.kept(hash, "block")?, self.kept(hash, "receipts")?)));
        let kept = kept.filter(|(block, receipts)| are_of(receipts, block));
        let mut calls = vec![block_head(BlockRef::Finalized)];
        if kept.is_none() {
            calls.push(RpcCall {
                method,
                params: json!([id, true]),
            });
            calls.push(RpcCall {
                method: RECEIPTS,
                params: json!([id]),
            });
        }
        let mut said = self.send(calls).into_iter();
        let mut next = || said.next().expect("each call has an answer");
        let last_final = next()
            .ok()
            .and_then(|said| self.heard_head(method, BlockRef::Finalized, &said).ok());
        let (block, receipts) = match kept {
            Some((block, receipts)) => (block, Ok(Some(receipts))),
            None => {
                let said = next().map_err(|error| self.failed(method, &error))?;
                let block: Block = self.read_as(method, &said, "that block")?;
                self.same(method, at, block.hash)?;
                self.keep(block.hash, "block", &said);
                let pinned = Pinned {
                    number: block.number,
                    hash: block.hash,
                };
                self.told_of(pinned);
                let receipts = next()
                    .map_err(|error| self.failed(RECEIPTS, &error))
                    .and_then(|said| self.heard_receipts(&said, &block))
                    // They are of another block when a new one came in between.
                    .and_then(|its| match its {
                        None => self.block_receipts(pinned).map(Some),
                        its => Ok(its),
                    });
                (block, receipts)
            }
        };
        // Each transaction is read by the receipt at its place.
        let receipts = receipts.and_then(|receipts| {
            receipts
                .filter(|its| are_of(its, &block))
                .ok_or_else(|| self.odd(RECEIPTS, "they are not those of its transactions"))
        });
        Ok(WholeBlock {
            is_final: last_final.map(|last| block.number <= last.number),
            block,
            receipts,
        })
    }

    /// A transaction with its receipt, in one round trip. A node can have the
    /// one without the other, for it drops old receipts first. Then the
    /// archives are asked.
    pub fn transaction(&self, hash: B256) -> Answer<SentTransaction> {
        const BY_HASH: &str = "eth_getTransactionByHash";
        const RECEIPT: &str = "eth_getTransactionReceipt";
        let of = |method| RpcCall {
            method,
            params: json!([hash]),
        };
        let said = self.send(vec![
            of(BY_HASH),
            of(RECEIPT),
            block_head(BlockRef::Finalized),
        ]);
        let [transaction, receipt, last_final] =
            <[_; 3]>::try_from(said).expect("each call has an answer");
        let said = transaction.map_err(|error| self.failed(BY_HASH, &error))?;
        let transaction: Transaction = self.read_as(BY_HASH, &said, "that transaction")?;
        let said = receipt.map_err(|error| self.failed(RECEIPT, &error))?;
        let receipt: Option<Receipt> = match said.get() {
            "null" => None,
            _ => Some(self.read_as(RECEIPT, &said, "that receipt")?),
        };
        let of = receipt.as_ref().map(|it| it.transaction_hash);
        if let Some(other) = [Some(transaction.hash), of]
            .into_iter()
            .flatten()
            .find(|it| *it != hash)
        {
            return Err(self.odd(
                BY_HASH,
                &format!("asked of transaction {hash}, it answered of {other}"),
            ));
        }
        if receipt.as_ref().is_some_and(|it| !it.has_its_own_logs()) {
            return Err(self.odd(RECEIPT, "its logs are not those of that transaction"));
        }
        let receipt = receipt.or_else(|| self.old_receipts(&[&transaction]).pop()?);
        let last_final = last_final
            .ok()
            .and_then(|said| self.heard_head(BY_HASH, BlockRef::Finalized, &said).ok());
        let mut sent = SentTransaction {
            is_final: None,
            transaction,
            receipt,
        };
        let block = sent.block().map(|(block, _)| block.number);
        sent.is_final = last_final
            .zip(block)
            .map(|(last, block)| block <= last.number);
        Ok(sent)
    }

    /// The root of an account's storage, by what the node says with a proof of
    /// it. Nothing holds the proof against a header here, so it is told like
    /// the rest. Many nodes have it for the last blocks alone.
    pub fn storage_root(&self, account: Address, at: Pinned) -> Answer<B256> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Said {
            address: Address,
            storage_hash: B256,
        }
        const METHOD: &str = "eth_getProof";
        let none: [B256; 0] = [];
        let said: Said = self.ask(METHOD, json!([account, none, by_hash(at)]))?;
        if said.address != account {
            return Err(self.odd(METHOD, "it is of another account"));
        }
        Ok(said.storage_hash)
    }

    /// Asks everything in one round trip, with the state at `tag`. A head that
    /// is not known is asked for beside it.
    fn state(
        &self,
        head: Result<Head, BlockRef>,
        query: &StateQuery,
        tag: &Value,
    ) -> Answer<StateAnswer> {
        let asked = self.together(&query.calls, head.ok().map(|head| head.number));
        let mut calls: Vec<RpcCall> = head.err().map(block_head).into_iter().collect();
        calls.extend(query.others(tag));
        let before = calls.len();
        calls.extend(asked.iter().map(|call| call.at(tag)));
        let folded = calls.len() - before;
        calls.extend(query.alone.iter().map(|call| call.at(tag)));
        let mut said = self.send(calls);
        let mut together = said.split_off(before);
        let alone = together.split_off(folded);
        let head = match head {
            Ok(head) => head,
            Err(at) => {
                let method = block_id(at).0;
                let head = said
                    .remove(0)
                    .map_err(|error| self.failed(method, &error))?;
                self.heard_head(method, at, &head)?
            }
        };
        let calls = self.heard_together(
            &query.calls,
            &asked,
            together,
            head.number,
            &by_hash(head.pinned()),
        );
        let alone = alone.into_iter().map(|said| self.called(said)).collect();
        Ok(self.heard_others(query, said).answer(head, calls, alone))
    }

    pub(super) fn heard_head(
        &self,
        method: &'static str,
        at: BlockRef,
        said: &RawValue,
    ) -> Answer<Head> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Said {
            number: U64,
            hash: B256,
            parent_hash: B256,
            timestamp: U64,
            block_access_list_hash: Option<B256>,
            gas_limit: U64,
            #[serde(default)]
            base_fee_per_gas: Option<U64>,
            miner: Address,
            #[serde(default)]
            mix_hash: B256,
            #[serde(default)]
            excess_blob_gas: Option<U64>,
        }
        let said: Said = self.read_as(method, said, "that block")?;
        let hash = self.same(method, at, said.hash)?;
        self.told_of(Pinned {
            number: said.number.to(),
            hash,
        });
        if at == BlockRef::Finalized {
            let mut last = held(&self.last_final);
            *last = (*last).max(Some(said.number.to()));
        }
        Ok(Head {
            number: said.number.to(),
            hash,
            parent_hash: said.parent_hash,
            timestamp: said.timestamp.to(),
            has_change_list: said.block_access_list_hash.is_some(),
            gas_limit: said.gas_limit.to(),
            base_fee: said.base_fee_per_gas.map(|it| it.to()),
            beneficiary: said.miner,
            mix_hash: said.mix_hash,
            excess_blob_gas: said.excess_blob_gas.map(|it| it.to()),
        })
    }

    /// Reads the receipts that were asked for beside their block. None is for
    /// those of another block.
    fn heard_receipts(&self, said: &RawValue, block: &Block) -> Answer<Option<Vec<Receipt>>> {
        let receipts: Vec<Receipt> =
            self.read_as("eth_getBlockReceipts", said, "that block's receipts")?;
        if !are_of(&receipts, block) {
            return Ok(None);
        }
        self.keep(block.hash, "receipts", said);
        Ok(Some(receipts))
    }

    /// Reads what [`StateQuery::others`] asked.
    fn heard_others(
        &self,
        query: &StateQuery,
        said: Vec<Result<Box<RawValue>, RpcError>>,
    ) -> Others {
        let mut said = said.into_iter();
        let mut next = || said.next().expect("each call has an answer");
        let accounts = query.accounts.iter().map(|_| {
            let [code, balance, nonce] = [next(), next(), next()];
            Ok(AccountState {
                code: self.heard("eth_getCode", code)?,
                balance: self.heard("eth_getBalance", balance)?,
                nonce: self.heard::<U64>("eth_getTransactionCount", nonce)?.to(),
            })
        });
        let accounts: Vec<_> = accounts.collect();
        let codes = query.hints.codes.iter();
        let hinted_codes = codes.map(|_| self.heard("eth_getCode", next())).collect();
        // Some clients leave out the zeros in front.
        let slots = query.slots.iter().chain(&query.hints.slots).map(|_| {
            self.heard::<U256>("eth_getStorageAt", next())
                .map(B256::from)
        });
        let mut slots: Vec<_> = slots.collect();
        Others {
            hinted_codes,
            accounts,
            hinted_slots: slots.split_off(query.slots.len()),
            slots,
        }
    }

    pub(super) fn heard<T: serde::de::DeserializeOwned>(
        &self,
        method: &'static str,
        said: Result<Box<RawValue>, RpcError>,
    ) -> Answer<T> {
        let said = said.map_err(|error| self.failed(method, &error))?;
        self.read_as(method, &said, "it")
    }
}

impl StateQuery {
    /// Everything in it that is no call of a contract.
    fn others(&self, tag: &Value) -> Vec<RpcCall> {
        let of = |method, account: &Address| RpcCall {
            method,
            params: json!([account, tag]),
        };
        let accounts = self.accounts.iter().flat_map(|account| {
            ["eth_getCode", "eth_getBalance", "eth_getTransactionCount"]
                .map(|method| of(method, account))
        });
        let codes = self.hints.codes.iter();
        let codes = codes.map(|account| of("eth_getCode", account));
        let slots = self.slots.iter().chain(&self.hints.slots);
        let slots = slots.map(|(account, slot)| RpcCall {
            method: "eth_getStorageAt",
            params: json!([account, slot, tag]),
        });
        accounts.chain(codes).chain(slots).collect()
    }
}

/// What a [`StateAnswer`] has beside its calls.
struct Others {
    accounts: Vec<Answer<AccountState>>,
    slots: Vec<Answer<B256>>,
    hinted_codes: Vec<Answer<Bytes>>,
    hinted_slots: Vec<Answer<B256>>,
}

impl Others {
    fn answer(
        self,
        head: Head,
        calls: Vec<Answer<Called>>,
        alone: Vec<Answer<Called>>,
    ) -> StateAnswer {
        StateAnswer {
            head,
            calls,
            alone,
            accounts: self.accounts,
            slots: self.slots,
            hinted_codes: self.hinted_codes,
            hinted_slots: self.hinted_slots,
        }
    }
}

/// Whether these are the receipts of a block, each at the place of its own
/// transaction and with its own logs.
fn are_of(receipts: &[Receipt], block: &Block) -> bool {
    let is_its = |(at, (receipt, sent)): (usize, (&Receipt, &Transaction))| {
        receipt.block_hash == block.hash
            && receipt.transaction_hash == sent.hash
            && receipt.transaction_index == U64::from(at)
            && receipt.has_its_own_logs()
    };
    receipts.len() == block.transactions.len()
        && receipts
            .iter()
            .zip(&block.transactions)
            .enumerate()
            .all(is_its)
}

/// The question for the head of a block.
pub(super) fn block_head(at: BlockRef) -> RpcCall {
    let (method, id) = block_id(at);
    RpcCall {
        method,
        params: json!([id, false]),
    }
}
