//! What `sim` is asked, as it was written.

use alloy_consensus::{Transaction as _, TxEnvelope, transaction::SignerRecoverable};
use alloy_eips::{eip2718::Decodable2718, eip2930::AccessListItem};
use alloy_primitives::{Bytes, U256};
use ethm_providers::{AccessEntry, GasPrice, Unsent};
use ethm_views::split;
use serde::{Deserialize, Serialize};

use crate::call::{CallText, Function, words};

/// The most transactions that are tried in one question.
pub const MOST_TRIED: usize = 64;

/// What `sim` is asked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimAsked {
    /// The transactions, in the order they run in.
    pub transactions: Vec<TxText>,
    /// Who sends those that do not say so themselves.
    pub from: Option<String>,
    /// What is taken to be another than it is: see [`Override`].
    pub overrides: Vec<String>,
}

/// A transaction as it was written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TxText {
    /// What it does.
    pub does: Does,
    /// Who sends it.
    pub from: Option<String>,
    /// The ETH it sends, such as `0.1ether`.
    pub value: Option<String>,
}

/// What a transaction does.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Does {
    /// It calls a function. Without one it only sends ETH.
    Call(CallText),
    /// It has this calldata.
    Data {
        /// Whom it calls. None makes a contract.
        to: Option<String>,
        /// The calldata.
        data: Bytes,
    },
    /// It is written out and signed, and says all of it itself.
    Raw(Bytes),
}

impl TxText {
    /// Reads a line of a bundle: what follows `ethm sim` in a command, or a
    /// signed transaction as hex.
    pub fn read(line: &str) -> Result<Self, String> {
        let mut words = words(line)?.into_iter();
        let (mut from, mut value, mut to, mut data) = (None, None, None, None);
        let mut rest = Vec::new();
        while let Some(word) = words.next() {
            let (option, given) = match word.split_once('=') {
                Some((option, given)) if option.starts_with("--") => (option, Some(given)),
                _ => (word, None),
            };
            let place = match option {
                "--from" => &mut from,
                "--value" => &mut value,
                "--to" => &mut to,
                "--data" => &mut data,
                _ if word.starts_with("--") => {
                    return Err(format!(
                        "`{word}` is not for a line of a bundle: it takes --from, --value, --to and --data"
                    ));
                }
                _ => {
                    rest.push(word);
                    continue;
                }
            };
            let given = given.or_else(|| words.next());
            let given = given.ok_or_else(|| format!("{option} needs a value"))?;
            if place.replace(given.to_owned()).is_some() {
                return Err(format!("{option} is there twice"));
            }
        }
        let does = match (&rest[..], to, data) {
            ([raw], None, None) if is_raw(raw) => Does::Raw(hex(raw)?),
            ([], to, Some(data)) => Does::Data {
                to,
                data: hex(&data)?,
            },
            ([], Some(target), None) => Does::Call(CallText {
                target,
                function: None,
            }),
            ([target, function @ ..], None, None) => Does::Call(CallText {
                target: (*target).to_owned(),
                function: function.split_first().map(|(signature, args)| Function {
                    signature: (*signature).to_owned(),
                    args: args.iter().map(|it| (*it).to_owned()).collect(),
                }),
            }),
            ([], None, None) => return Err("there is no transaction in an empty line".into()),
            _ => {
                return Err(format!(
                    "`{line}` has both a function and --to or --data: give one of them"
                ));
            }
        };
        Ok(Self { does, from, value })
    }

    /// The transactions of a bundle, one on each line. An empty line and one
    /// that starts with `#` are none. They run on what those before them left,
    /// so a line that is wrong takes all of them.
    pub fn read_all(text: &str) -> Result<Vec<Self>, String> {
        let lines = text.lines().map(str::trim).enumerate();
        let lines = lines.filter(|(_, line)| !line.is_empty() && !line.starts_with('#'));
        let mut all = Vec::new();
        for (at, line) in lines {
            if all.len() == MOST_TRIED {
                return Err(format!("a bundle has at most {MOST_TRIED} transactions"));
            }
            all.push(Self::read(line).map_err(|it| format!("line {}: {it}", at + 1))?);
        }
        match all.is_empty() {
            true => Err("there is no transaction in the bundle".into()),
            false => Ok(all),
        }
    }
}

/// Whether a word can only be a whole transaction. No address is as long.
fn is_raw(word: &str) -> bool {
    word.starts_with("0x") && word.len() > 100
}

/// Reads hex, such as the calldata of a transaction.
pub fn hex(text: &str) -> Result<Bytes, String> {
    let start: String = text.chars().take(20).collect();
    let digits = text.strip_prefix("0x");
    digits
        .and_then(|it| alloy_primitives::hex::decode(it).ok())
        .map(Bytes::from)
        .ok_or_else(|| format!("`{start}` is no hex that starts with 0x"))
}

/// Reads a signed transaction, with its sender by its signature and all that
/// its code can read of it. Its nonce is no part of that: it is tried as the
/// next one of its sender.
pub(super) fn signed(raw: &[u8], chain_id: u64) -> Result<Unsent, String> {
    let mut rest = raw;
    let read = TxEnvelope::decode_2718(&mut rest).ok();
    let read = read.filter(|_| rest.is_empty());
    let read = read.ok_or("this is no signed transaction: --tx takes one as it is sent")?;
    match &read {
        TxEnvelope::Eip4844(_) => {
            return Err("a transaction with blobs cannot be tried here".into());
        }
        TxEnvelope::Eip7702(_) => {
            return Err("a transaction that sets the code of accounts cannot be tried here".into());
        }
        _ => {}
    }
    if let Some(other) = read.chain_id().filter(|it| *it != chain_id) {
        return Err(format!(
            "the transaction is signed for chain {other}, and this is chain {chain_id}"
        ));
    }
    let from = read.recover_signer();
    let from = from.map_err(|_| "the signature of the transaction is of nobody")?;
    Ok(Unsent {
        from,
        to: read.to(),
        value: read.value(),
        data: read.input().clone(),
        gas: Some(read.gas_limit()),
        gas_price: Some(match read.max_priority_fee_per_gas() {
            Some(tip) => GasPrice::Capped {
                most: read.max_fee_per_gas(),
                tip,
            },
            None => GasPrice::Flat(read.max_fee_per_gas()),
        }),
        access_list: read.access_list().map_or_else(Vec::new, |all| {
            let entry = |it: &AccessListItem| AccessEntry {
                address: it.address,
                storage_keys: it.storage_keys.clone(),
            };
            all.iter().map(entry).collect()
        }),
    })
}

/// State that is taken to be another than it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Override<'a> {
    /// `balance:<address>=<amount>`: the ETH of an account.
    Balance { account: &'a str, amount: &'a str },
    /// `slot:<address>:<slot>=<value>`: one slot.
    Slot {
        account: &'a str,
        slot: U256,
        value: U256,
    },
    /// `code:<address>=<hex>`: the code of an account.
    Code { account: &'a str, code: Bytes },
    /// `<contract>.<getter>(<args>)=<value>`: the slot that a getter returns.
    Getter {
        contract: &'a str,
        function: &'a str,
        args: Vec<String>,
        value: &'a str,
    },
}

impl<'a> Override<'a> {
    pub(super) fn read(text: &'a str) -> Result<Self, String> {
        let wrong = || {
            format!(
                "`{text}` is no override: it is balance:<address>=<amount>, slot:<address>:<slot>=<value>, code:<address>=<hex> or '<contract>.<getter>(<args>)=<value>'"
            )
        };
        let (what, value) = text.rsplit_once('=').ok_or_else(wrong)?;
        let (what, value) = (what.trim(), value.trim());
        if what.is_empty() || value.is_empty() {
            return Err(wrong());
        }
        if let Some(account) = what.strip_prefix("balance:") {
            let amount = value;
            return Ok(Self::Balance { account, amount });
        }
        if let Some(account) = what.strip_prefix("code:") {
            let code = hex(value)?;
            return Ok(Self::Code { account, code });
        }
        if let Some(place) = what.strip_prefix("slot:") {
            let (account, slot) = place.rsplit_once(':').ok_or_else(wrong)?;
            return Ok(Self::Slot {
                account,
                slot: word(slot).ok_or_else(wrong)?,
                value: word(value).ok_or_else(wrong)?,
            });
        }
        let (before, args) = what.split_once('(').ok_or_else(wrong)?;
        let args = args.strip_suffix(')').ok_or_else(wrong)?;
        // An ENS name has points of its own.
        let (contract, function) = before.rsplit_once('.').ok_or_else(wrong)?;
        let args = match args.trim() {
            "" => Vec::new(),
            args => split(args, |it| it == ',').ok_or_else(wrong)?,
        };
        Ok(Self::Getter {
            contract,
            function,
            args: args.into_iter().map(|it| it.trim().to_owned()).collect(),
            value,
        })
    }
}

/// A word as hex or as a whole number.
fn word(text: &str) -> Option<U256> {
    match text.strip_prefix("0x") {
        Some(digits) if !digits.is_empty() => U256::from_str_radix(digits, 16).ok(),
        Some(_) => None,
        None => {
            let digits = text.replace([',', '_'], "");
            U256::from_str_radix(&digits, 10)
                .ok()
                .filter(|_| !digits.is_empty())
        }
    }
}

#[cfg(test)]
mod tests {
    use alloy_primitives::B256;

    use super::*;

    #[test]
    fn a_line_of_a_bundle_is_what_follows_the_command() {
        let read = TxText::read("USDC 'approve(address, uint256)' @c1 '100e6'").unwrap();
        let Does::Call(call) = read.does else {
            panic!("a call")
        };
        let function = call.function.unwrap();
        assert_eq!(function.signature, "approve(address, uint256)");
        assert_eq!(function.args, ["@c1", "100e6"]);

        let line = "USDC approve(address,uint256) @c1 100e6 --from vitalik.eth";
        let read = TxText::read(line).unwrap();
        assert_eq!(read.from.as_deref(), Some("vitalik.eth"));
        let Does::Call(call) = read.does else {
            panic!("a call")
        };
        assert_eq!(call.function.unwrap().args, ["@c1", "100e6"]);

        let read = TxText::read("--to WETH --value=1ether").unwrap();
        assert_eq!(read.value.as_deref(), Some("1ether"));
        assert!(matches!(read.does, Does::Call(call) if call.function.is_none()));
        let read = TxText::read("--to WETH --data 0xd0e30db0 --value 1ether").unwrap();
        assert!(matches!(read.does, Does::Data { data, .. } if data.len() == 4));

        for line in ["", "--to WETH f", "USDC f --gas 1", "USDC f --from", "f (1"] {
            assert!(TxText::read(line).is_err(), "{line}");
        }
    }

    /// Each one runs on what the others left, so none can be left out.
    #[test]
    fn a_line_that_is_wrong_takes_the_whole_bundle() {
        let all = TxText::read_all("# one\nUSDC f\n\nWETH g --value 1\n").unwrap();
        assert_eq!(all.len(), 2);
        let error = TxText::read_all("USDC f\nWETH g (1").unwrap_err();
        assert!(error.starts_with("line 2: "), "{error}");
        assert!(TxText::read_all("# nothing\n").is_err());
        let many = "USDC f\n".repeat(MOST_TRIED + 1);
        assert!(TxText::read_all(&many).is_err());
    }

    #[test]
    fn an_override_says_what_it_is() {
        let read = Override::read("balance:vitalik.eth=10ether").unwrap();
        let (account, amount) = ("vitalik.eth", "10ether");
        assert_eq!(read, Override::Balance { account, amount });
        let read = Override::read("slot:USDC:0x9=1,000").unwrap();
        let (slot, value) = (U256::from(9), U256::from(1000));
        let account = "USDC";
        assert_eq!(
            read,
            Override::Slot {
                account,
                slot,
                value
            }
        );
        let read = Override::read("a.eth.allowance(@c1, b.eth) = 5e6").unwrap();
        assert_eq!(
            read,
            Override::Getter {
                contract: "a.eth",
                function: "allowance",
                args: vec!["@c1".into(), "b.eth".into()],
                value: "5e6"
            }
        );
        for wrong in [
            "USDC",
            "balance:a=",
            "slot:a=1",
            "slot:a:x=1",
            "code:a=zz",
            "f(1)=2",
        ] {
            assert!(Override::read(wrong).is_err(), "{wrong}");
        }
    }

    /// The example that EIP-155 itself gives.
    #[test]
    fn a_signed_transaction_says_who_sends_it() {
        let raw = alloy_primitives::hex!(
            "f86c098504a817c800825208943535353535353535353535353535353535353535880de0b6b3a76400008025a028ef61340bd939bc2195fe537567866003e1a15d3c71ff63e1590620aa636276a067cbe9d8997f761aecb703304b3800ccf555c9f3dc64214b297fb1966a3b6d83"
        );
        let read = signed(&raw, 1).unwrap();
        let from = "0x9d8A62f656a8d1615C1294fd71e9CFb3E4855A4F";
        assert_eq!(read.from.to_string(), from);
        assert_eq!(read.value, U256::from(10).pow(U256::from(18)));
        assert_eq!(read.gas_price, Some(GasPrice::Flat(20_000_000_000)));
        assert!(signed(&raw, 8453).unwrap_err().contains("chain 1"));
        assert!(signed(&raw[..50], 1).is_err());
    }

    /// Signed with the key 1, which is nobody's. A contract sees the price,
    /// and the list changes what the transaction costs.
    #[test]
    fn a_signed_transaction_keeps_its_price_and_its_access_list() {
        let raw = alloy_primitives::hex!(
            "02f8c80180843b9aca008506fc23ac00830186a094a0b86991c6218b36c1d19d4a2e9eb0ce3606eb480780f85bf85994a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48f842a00000000000000000000000000000000000000000000000000000000000000001a0000000000000000000000000000000000000000000000000000000000000000280a0f01d6b9018ab421dd410404cb869072065522bf85734008f105cf385a023a80fa01e9c9217f2fe133150ec692329f8f994bec9ee660e0847513e7ce4da21daf5b6"
        );
        let read = signed(&raw, 1).unwrap();
        let from = "0x7E5F4552091A69125d5DfCb7b8C2659029395Bdf";
        assert_eq!(read.from.to_string(), from);
        let price = GasPrice::Capped {
            most: 30_000_000_000,
            tip: 1_000_000_000,
        };
        assert_eq!(read.gas_price, Some(price));
        assert_eq!((read.gas, read.value), (Some(100_000), U256::from(7)));
        let [listed] = &read.access_list[..] else {
            panic!("{:?}", read.access_list)
        };
        assert_eq!(Some(listed.address), read.to);
        assert_eq!(listed.storage_keys, [1, 2].map(B256::with_last_byte));
    }
}
