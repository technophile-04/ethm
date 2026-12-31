//! Expose the production decoder's bytes to the independent Format 1 test.
use alloy_primitives::{Address, Bytes, U256};
use ethm_core::{HintSet, LayoutSet, Prestate, RawBlock, decode};
use ethm_eip8317::{
    Erc1967Role, HashOrder, KeyEnc, Layout, LayoutEnvelope, LayoutPart, PartRole, Root, SlotPath,
    Step,
};
use serde::Deserialize;
use serde_json::Value;
use std::io::{self, Write};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Deserialize)]
struct Path((u8, Value), Vec<Vec<Value>>);

impl Path {
    fn checked(self) -> Result<SlotPath> {
        let Self((tag, value), steps) = self;
        let root = match tag {
            0 => Root::Slot(serde_json::from_value(value)?),
            1 => Root::Erc1967(match value.as_u64() {
                Some(0) => Erc1967Role::Implementation,
                Some(1) => Erc1967Role::Admin,
                Some(2) => Erc1967Role::Beacon,
                _ => return Err("unknown role".into()),
            }),
            2 => Root::Erc7201(serde_json::from_value(value)?),
            3 => Root::Keccak(serde_json::from_value(value)?),
            _ => return Err("unknown root".into()),
        };
        let mut path = Vec::new();
        for step in steps {
            path.push(match step.as_slice() {
                [tag, key, enc, order] if tag == 0 => Step::Key {
                    key: serde_json::from_value(key.clone())?,
                    enc: match serde_json::from_value::<[u8; 1]>(enc.clone())? {
                        [0] => KeyEnc::Word,
                        [1] => KeyEnc::Raw,
                        [2] => KeyEnc::Hashed,
                        _ => return Err("unknown key encoding".into()),
                    },
                    order: match serde_json::from_value::<[u8; 1]>(order.clone())? {
                        [0] => HashOrder::KeySlot,
                        [1] => HashOrder::SlotKey,
                        _ => return Err("unknown hash order".into()),
                    },
                },
                [tag] if tag == 1 => Step::Deref,
                [tag, n] if tag == 2 => Step::Add(serde_json::from_value(n.clone())?),
                _ => return Err("unknown path step".into()),
            });
        }
        Ok(SlotPath::new(root, path)?)
    }
}

#[derive(Deserialize)]
struct Assignment(Address, u32, Vec<(Value, Option<Value>)>);

#[derive(Deserialize)]
struct Input {
    #[serde(default)]
    layouts: Vec<Assignment>,
    #[serde(default)]
    hints: Vec<(U256, Path)>,
    chain_id: u64,
    block_hash: alloy_primitives::B256,
    header_rlp: Bytes,
    change_list: Value,
    transactions: Value,
    receipts: Value,
    #[serde(default)]
    code: Vec<(Address, Bytes)>,
    #[serde(default)]
    prior: Vec<(Address, U256, U256)>,
}
fn main() -> Result<()> {
    let data: Input = serde_json::from_reader(io::stdin().lock())?;
    let (block, _) = RawBlock {
        chain_id: data.chain_id,
        hash: data.block_hash,
        header_rlp: &data.header_rlp,
        change_list: &serde_json::to_vec(&data.change_list)?,
        transactions: &serde_json::to_vec(&data.transactions)?,
        receipts: &serde_json::to_vec(&data.receipts)?,
    }
    .check()?;
    let mut prestate = Prestate::empty();
    for (a, code) in data.code {
        prestate = prestate.with_code(a, code);
    }
    for (a, s, v) in data.prior {
        prestate = prestate.with_slot(a, s, v);
    }

    let mut hints = Vec::new();
    for (slot, path) in data.hints {
        hints.push(ethm_core::KeyHint::new(slot, path.checked()?)?);
    }
    let hints = HintSet::new(hints);
    let mut layouts = LayoutSet::empty();
    for Assignment(account, index, parts) in data.layouts {
        let mut files = Vec::new();
        let mut envelopes = Vec::new();
        for (file, evidence) in parts {
            files.push(Layout::parse(&serde_json::to_vec(&file)?)?);
            if let Some(envelope) = evidence {
                envelopes.push(LayoutEnvelope::parse(&serde_json::to_vec(&envelope)?)?);
            }
        }
        let layout = match files.as_slice() {
            [proxy, implementation] => Layout::compose(&[
                LayoutPart {
                    layout: proxy,
                    role: PartRole::Proxy,
                },
                LayoutPart {
                    layout: implementation,
                    role: PartRole::Implementation,
                },
            ])?,
            [_] => files.remove(0),
            _ => return Err("expected a file or a proxy and implementation".into()),
        };
        layouts = layouts.assign(account, index, layout, envelopes)?;
    }
    let stream = decode(&block, &layouts, &hints, &prestate);
    io::stdout().write_all(&stream.encode())?;
    Ok(())
}
