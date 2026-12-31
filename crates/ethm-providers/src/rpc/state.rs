//! Several questions about state as one.
//!
//! Everything that comes back is of one block. A question that names it by its
//! hash is of no other. A question about the newest block would take a round
//! trip only to learn that hash, so calls go out before it is known, and the
//! fold asks `Multicall3` which block it runs in. The number, the time and the
//! hash of the one before have to be those of the head that came beside it. If
//! they are not, the calls are asked again by hash.

use alloy_primitives::{Address, B256, Bytes, U64, U256};
use alloy_sol_types::{SolCall, sol};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};

use super::{
    Answer, Called, ContractCall, MULTICALL3, Rpc, RpcCall, RpcError, block_id, by_hash, fold::FOLD,
};
use crate::answers::{Block, BlockRef, Pinned, Receipt, Transaction};

/// How far the number that a fold sees can be from the head beside it when only
/// time went by. Arbitrum gives contracts the number of a block of Ethereum.
const NEAR: u64 = 64;

sol! {
    function getBlockNumber() returns (uint256 number);
    function getLastBlockHash() returns (bytes32 hash);
    function getCurrentBlockTimestamp() returns (uint256 time);
}

/// How many calls say which block a fold runs in.
const NAMING: usize = 3;

/// The head of a block.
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
    /// Calls of contracts.
    pub calls: Vec<ContractCall>,
    /// Accounts, each with its code, its ETH and its nonce.
    pub accounts: Vec<Address>,
    /// Storage slots.
    pub slots: Vec<(Address, B256)>,
    /// What only says what to ask next. It need not be of the same block.
    pub hints: Hints,
}

/// Accounts and slots that are looked at beside a question.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hints {
    /// Accounts.
    pub accounts: Vec<Address>,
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
    /// What came of each call.
    pub calls: Vec<Answer<Called>>,
    /// Each account.
    pub accounts: Vec<Answer<AccountState>>,
    /// Each slot.
    pub slots: Vec<Answer<B256>>,
    /// Each account of the hints.
    pub hinted_accounts: Vec<Answer<AccountState>>,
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
    /// What came of it. None while it is in no block.
    pub receipt: Option<Receipt>,
    /// Whether its block is final. None when the node does not say.
    pub is_final: Option<bool>,
}

impl Rpc {
    /// Asks about state, all at one block and in one round trip where that can
    /// be. See the top of this module.
    pub fn read(&self, at: BlockRef, query: &StateQuery) -> Answer<StateAnswer> {
        if let BlockRef::At(Pinned { hash, .. }) | BlockRef::Hash(hash) = at {
            return self.state(Err(at), query, &json!({ "blockHash": hash }));
        }
        let only_calls = query.accounts.is_empty()
            && query.slots.is_empty()
            && query.calls.iter().all(|call| call.from.is_none());
        if only_calls && !query.calls.is_empty() && self.folds.name_their_block() {
            return self.read_by_name(at, query);
        }
        let head = self.head(at)?;
        self.state(Ok(head), query, &by_hash(head.pinned()))
    }

    /// What there is at about this block, with its head, always in one round
    /// trip. When `at` has no hash the answers need not be of one block. So
    /// they say what to ask next, or are of what does not change, like the
    /// decimals of a token.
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
            Some((block, receipts)) => (block, Ok(receipts)),
            None => {
                let said = next().map_err(|error| self.failed(method, &error))?;
                let block: Block = self.read_as(method, &said, "that block")?;
                self.same(method, at, block.hash)?;
                self.keep(block.hash, "block", &said);
                let pinned = Pinned {
                    number: block.number,
                    hash: block.hash,
                };
                let receipts = next()
                    .map_err(|error| self.failed(RECEIPTS, &error))
                    .and_then(|said| self.heard_receipts(&said, &block))
                    // They are of another block when a new one came in between.
                    .and_then(|its| its.map_or_else(|| self.block_receipts(pinned), Ok));
                (block, receipts)
            }
        };
        Ok(WholeBlock {
            is_final: last_final.map(|last| block.number <= last.number),
            block,
            receipts,
        })
    }

    /// A transaction with its receipt, in one round trip.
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
        let last_final = last_final
            .ok()
            .and_then(|said| self.heard_head(BY_HASH, BlockRef::Finalized, &said).ok());
        let is_final = |last: Head| Some(receipt.as_ref()?.block_number.to::<u64>() <= last.number);
        Ok(SentTransaction {
            is_final: last_final.and_then(is_final),
            transaction,
            receipt,
        })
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
        let mut said = self.send(calls);
        let together = said.split_off(before);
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
        let calls = self.heard_together(&query.calls, &asked, together, head.pinned());
        Ok(self.heard_others(query, said).answer(head, calls))
    }

    /// Asks calls at a block that is not named by a hash, and holds the fold
    /// to the head beside it.
    fn read_by_name(&self, at: BlockRef, query: &StateQuery) -> Answer<StateAnswer> {
        let calls = &query.calls;
        let head = block_head(at);
        let (method, tag) = (head.method, block_id(at).1);
        let naming = [
            getBlockNumberCall {}.abi_encode(),
            getLastBlockHashCall {}.abi_encode(),
            getCurrentBlockTimestampCall {}.abi_encode(),
        ];
        let naming = naming.map(|data| ContractCall::new(MULTICALL3, data));
        let folds = calls
            .chunks(FOLD - NAMING)
            .map(|some| super::fold::fold(&[&naming[..], some].concat()).at(&tag));
        let mut asked = vec![head];
        asked.extend(query.others(&tag));
        let before = asked.len();
        asked.extend(folds);
        let mut others = self.send(asked);
        let said = others.split_off(before);
        let head = others.remove(0);
        let head = head.map_err(|error| self.failed(method, &error))?;
        let head = self.heard_head(method, at, &head)?;
        let pinned = head.pinned();

        let mut answers = Vec::with_capacity(calls.len());
        for (some, said) in calls.chunks(FOLD - NAMING).zip(said) {
            let mut fold = self.unfold(some.len() + NAMING, said, pinned);
            let answers_of = fold.split_off(NAMING);
            answers.extend(match self.ran_in(&head, &fold) {
                true => answers_of,
                false => vec![None; some.len()],
            });
        }
        // Only a block with its hash is left to ask, whatever the fold saw.
        let left =
            |(call, answer): (&ContractCall, &Option<_>)| answer.is_none().then(|| call.clone());
        let left: Vec<ContractCall> = calls.iter().zip(&answers).filter_map(left).collect();
        let mut again = match left.is_empty() {
            true => Vec::new(),
            false if left.len() == calls.len() => self.call_batch(&left, pinned),
            false => self.each(&left, pinned),
        }
        .into_iter();
        let answer = |answer: Option<_>| answer.or_else(|| again.next());
        let answers = answers.into_iter().filter_map(answer).collect();
        Ok(self.heard_others(query, others).answer(head, answers))
    }

    /// Whether the block that a fold saw is the one with this head.
    fn ran_in(&self, head: &Head, named: &[Option<Answer<Called>>]) -> bool {
        let words: Vec<B256> = named
            .iter()
            .filter_map(|it| match it {
                Some(Ok(Called::Returned(word))) => B256::try_from(&word[..]).ok(),
                _ => None,
            })
            .collect();
        let [number, parent, time] = words[..] else {
            return false;
        };
        let number = U256::from_be_bytes(number.0);
        if number.abs_diff(U256::from(head.number)) > U256::from(NEAR) {
            self.folds.cannot_name_their_block();
        }
        number == U256::from(head.number)
            && parent == head.parent_hash
            && U256::from_be_bytes(time.0) == U256::from(head.timestamp)
    }

    fn heard_head(&self, method: &'static str, at: BlockRef, said: &RawValue) -> Answer<Head> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Said {
            number: U64,
            hash: B256,
            parent_hash: B256,
            timestamp: U64,
        }
        let said: Said = self.read_as(method, said, "that block")?;
        Ok(Head {
            number: said.number.to(),
            hash: self.same(method, at, said.hash)?,
            parent_hash: said.parent_hash,
            timestamp: said.timestamp.to(),
        })
    }

    /// Reads the receipts that were asked for beside their block. None is for
    /// those of another block.
    fn heard_receipts(&self, said: &RawValue, block: &Block) -> Answer<Option<Vec<Receipt>>> {
        let receipts: Vec<Receipt> =
            self.read_as("eth_getBlockReceipts", said, "that block's receipts")?;
        let is_its = |receipt: &Receipt| receipt.block_hash == block.hash;
        if receipts.len() != block.transactions.len() || !receipts.iter().all(is_its) {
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
        let accounts = query.accounts.iter().chain(&query.hints.accounts);
        let accounts = accounts.map(|_| {
            let [code, balance, nonce] = [next(), next(), next()];
            Ok(AccountState {
                code: self.heard("eth_getCode", code)?,
                balance: self.heard("eth_getBalance", balance)?,
                nonce: self.heard::<U64>("eth_getTransactionCount", nonce)?.to(),
            })
        });
        let mut accounts: Vec<_> = accounts.collect();
        // Some clients leave out the zeros in front.
        let slots = query.slots.iter().chain(&query.hints.slots).map(|_| {
            self.heard::<U256>("eth_getStorageAt", next())
                .map(B256::from)
        });
        let mut slots: Vec<_> = slots.collect();
        Others {
            hinted_accounts: accounts.split_off(query.accounts.len()),
            accounts,
            hinted_slots: slots.split_off(query.slots.len()),
            slots,
        }
    }

    fn heard<T: serde::de::DeserializeOwned>(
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
        let accounts = self.accounts.iter().chain(&self.hints.accounts);
        let accounts = accounts.flat_map(|account| {
            ["eth_getCode", "eth_getBalance", "eth_getTransactionCount"].map(|method| RpcCall {
                method,
                params: json!([account, tag]),
            })
        });
        let slots = self.slots.iter().chain(&self.hints.slots);
        let slots = slots.map(|(account, slot)| RpcCall {
            method: "eth_getStorageAt",
            params: json!([account, slot, tag]),
        });
        accounts.chain(slots).collect()
    }
}

/// What a [`StateAnswer`] has beside its calls.
struct Others {
    accounts: Vec<Answer<AccountState>>,
    slots: Vec<Answer<B256>>,
    hinted_accounts: Vec<Answer<AccountState>>,
    hinted_slots: Vec<Answer<B256>>,
}

impl Others {
    fn answer(self, head: Head, calls: Vec<Answer<Called>>) -> StateAnswer {
        StateAnswer {
            head,
            calls,
            accounts: self.accounts,
            slots: self.slots,
            hinted_accounts: self.hinted_accounts,
            hinted_slots: self.hinted_slots,
        }
    }
}

/// The question for the head of a block.
fn block_head(at: BlockRef) -> RpcCall {
    let (method, id) = block_id(at);
    RpcCall {
        method,
        params: json!([id, false]),
    }
}
