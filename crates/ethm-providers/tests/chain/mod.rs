//! A chain with a few transactions in it, for what a node alone can tell. It
//! says what public nodes say of what they do not have, in their words.

#![allow(dead_code, reason = "each test file uses a part of it")]

use alloy_primitives::{Address, B256, U256, address, keccak256};
use ethm_providers::{BlockRange, Mined};
use serde_json::{Value, json};

pub(crate) const ACCOUNT: Address = address!("00000000000000000000000000000000000acc07");
pub(crate) const TOKEN: Address = address!("0000000000000000000000000000000000070ce4");
pub(crate) const OTHER: Address = address!("00000000000000000000000000000000000074e4");
pub(crate) const HEAD: u64 = 26_750_000;

/// A chain with a few transactions in it, behind HTTP.
#[derive(Clone)]
pub(crate) struct Chain {
    /// Block, sender, nonce, and whether it moves a token to the account.
    pub(crate) transactions: Vec<(u64, Address, u64, bool)>,
    /// The first block that the node has the state of.
    pub(crate) keeps_from: u64,
    /// The most blocks it gives logs of when no contract is named.
    pub(crate) logs_of: u64,
    pub(crate) has_receipts: bool,
    /// The first block that it has the receipts of.
    pub(crate) receipts_from: u64,
}

impl Chain {
    pub(crate) fn of(sent: &[u64]) -> Self {
        let sent = (0..).zip(sent);
        Self {
            transactions: sent
                .map(|(nonce, at)| (*at, ACCOUNT, nonce, false))
                .collect(),
            keeps_from: 0,
            logs_of: 1,
            has_receipts: true,
            receipts_from: 0,
        }
    }

    pub(crate) fn hash(number: u64) -> B256 {
        keccak256(number.to_be_bytes())
    }

    /// Every seventh block is missed, so a time is not a number of blocks.
    pub(crate) fn time(number: u64) -> u64 {
        (number + number / 7) * 12
    }

    pub(crate) fn sent(block: u64, from: Address, nonce: u64) -> B256 {
        keccak256(
            (block, from, nonce)
                .1
                .into_word()
                .0
                .map(|it| it ^ (nonce as u8 + 1)),
        )
    }

    pub(crate) fn block(&self, number: u64) -> Value {
        let of = self.transactions.iter().filter(|it| it.0 == number);
        let transactions = of.map(|it| self.transaction(it));
        json!({
            "number": format!("{number:#x}"), "hash": Self::hash(number),
            "parentHash": Self::hash(number.wrapping_sub(1)), "timestamp": format!("{:#x}", Self::time(number)), "gasUsed": "0x0",
            "gasLimit": "0x1", "miner": Address::ZERO, "transactions": transactions.collect::<Vec<_>>(),
        })
    }

    pub(crate) fn transaction(&self, (block, from, nonce, _): &(u64, Address, u64, bool)) -> Value {
        json!({
            "hash": Self::sent(*block, *from, *nonce), "from": from, "to": OTHER, "value": "0x1",
            "input": "0x", "gas": "0x5208", "nonce": format!("{nonce:#x}"),
            "blockNumber": format!("{block:#x}"), "blockHash": Self::hash(*block),
            "transactionIndex": "0x0",
        })
    }

    pub(crate) fn logs(
        &self,
        (block, from, nonce, moves): &(u64, Address, u64, bool),
    ) -> Vec<Value> {
        let log = json!({
            "address": TOKEN,
            "topics": [
                keccak256("Transfer(address,address,uint256)"), from.into_word(), ACCOUNT.into_word()
            ],
            "data": B256::from(U256::ONE), "blockNumber": format!("{block:#x}"),
            "blockHash": Self::hash(*block), "transactionHash": Self::sent(*block, *from, *nonce),
            "transactionIndex": "0x0", "logIndex": format!("{nonce:#x}"),
        });
        moves.then_some(log).into_iter().collect()
    }

    pub(crate) fn receipt(&self, it: &(u64, Address, u64, bool)) -> Value {
        let (block, from, nonce, _) = it;
        json!({
            "transactionHash": Self::sent(*block, *from, *nonce), "transactionIndex": "0x0",
            "blockNumber": format!("{block:#x}"), "blockHash": Self::hash(*block), "from": from,
            "to": OTHER, "status": "0x1", "gasUsed": "0x5208", "logs": self.logs(it),
        })
    }

    pub(crate) fn answer(&self, call: &Value) -> Result<Value, (i64, &'static str)> {
        let params = &call["params"];
        let number = |it: &Value| u64::from_str_radix(&it.as_str().unwrap()[2..], 16).unwrap();
        let by_hash = |hash: &Value| {
            let is_it =
                |it: &&(u64, Address, u64, bool)| json!(Self::sent(it.0, it.1, it.2)) == *hash;
            *self.transactions.iter().find(is_it).unwrap()
        };
        Ok(match call["method"].as_str().unwrap() {
            "eth_getTransactionCount" => {
                let at = number(&params[1]);
                if at < self.keeps_from {
                    return Err((-32000, "missing trie node"));
                }
                let its = self
                    .transactions
                    .iter()
                    .filter(|it| it.1 == ACCOUNT && it.0 <= at);
                json!(format!("{:#x}", its.count()))
            }
            "eth_getBlockByNumber" if params[0] == "finalized" => self.block(HEAD - 64),
            "eth_getBlockByNumber" => self.block(number(&params[0])),
            "eth_getTransactionByHash" => self.transaction(&by_hash(&params[0])),
            "eth_getTransactionReceipt" => match by_hash(&params[0]) {
                it if it.0 < self.receipts_from => Value::Null,
                it => self.receipt(&it),
            },
            "eth_getBlockReceipts" if self.has_receipts => {
                let at = number(&params[0]);
                let of = self.transactions.iter().filter(|it| it.0 == at);
                json!(of.map(|it| self.receipt(it)).collect::<Vec<_>>())
            }
            "eth_getLogs" => {
                let filter = &params[0];
                let (from, to) = (number(&filter["fromBlock"]), number(&filter["toBlock"]));
                if to - from + 1 > self.logs_of {
                    // One that has none without a name says so, and another
                    // has a limit. The parts are halves for the second only.
                    return Err(match self.logs_of {
                        0 | 1 => (-32701, "Please specify an address in your request"),
                        _ => (-32005, "query exceeds max block range"),
                    });
                }
                let topics = filter["topics"].as_array().cloned().unwrap_or_default();
                let takes = |log: &Value| {
                    let mut each = topics.iter().zip(log["topics"].as_array().unwrap());
                    each.all(|(any, it)| any.is_null() || any.as_array().unwrap().contains(it))
                };
                let inside = self
                    .transactions
                    .iter()
                    .filter(|it| (from..=to).contains(&it.0));
                json!(
                    inside
                        .flat_map(|it| self.logs(it))
                        .filter(takes)
                        .collect::<Vec<_>>()
                )
            }
            _ => return Err((-32601, "method not found")),
        })
    }
}

pub(crate) fn window() -> BlockRange {
    BlockRange {
        from: HEAD - 49,
        to: HEAD,
    }
}

pub(crate) fn places(all: &[Mined]) -> Vec<u64> {
    all.iter().map(|it| it.receipt.block_number.to()).collect()
}
