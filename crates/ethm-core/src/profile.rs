//! Profile 1: which keys the search tries, at which positions, in which
//! order.
//!
//! The profile is data. [`search`](crate::search) runs the [`STAGES`] below
//! in order and knows nothing else about them, so the table here and the one
//! in `docs/format-v1.md` are the same table. Every bound is a count, never
//! time, so two machines stop at the same place and give the same bytes.
//!
//! The profile is part of the stream format: any change to this file bumps
//! [`FORMAT`](crate::FORMAT).

use ethm_eip8317::HashOrder;

/// A slot below this is a fixed position. It is where a hash is added to,
/// never the result of one, so it is no target.
pub(crate) const FIXED_BELOW: u64 = 1 << 32;
/// How far past a hash a slot may sit and still be placed by it: a struct
/// member or an array element. No two hashes of one block are this close by
/// chance.
pub(crate) const SPAN: u64 = 1 << 24;
/// 32-byte words read from one log's data.
pub(crate) const LOG_WORDS: usize = 16;
/// 32-byte words read from calldata, after the selector.
pub(crate) const CALLDATA_WORDS: usize = 64;
/// Calldata bytes scanned for addresses packed with no padding.
pub(crate) const PACKED_SCAN: usize = 4096;
/// Values written in a transaction that are tried as keys.
pub(crate) const WRITTEN_WORDS: usize = 32;
/// Byte strings taken from one transaction, and the longest one.
pub(crate) const TEXTS: usize = 4;
pub(crate) const TEXT_BYTES: usize = 256;
/// Small signed integers taken from one transaction as the centres of
/// [`Class::Near`].
pub(crate) const NEAR_SEEDS: usize = 4;
/// The magnitudes that count as a small signed integer: past the integers
/// tried everywhere, up to an `int24`.
pub(crate) const NEAR_MAGNITUDE: core::ops::Range<u64> = 256..1 << 23;
/// Found places one transaction searches inside of, lowest hash first.
pub(crate) const INSIDE_PLACES: usize = 64;
/// 32-byte constants read from one account's code.
pub(crate) const CODE_CONSTANTS: usize = 16;

/// Keys a block shows, by where it shows them. The number is the most taken
/// from one transaction, in the order [`keys`](crate::keys) lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Class {
    /// Who a transaction names: its senders, the account it calls, and the
    /// emitter and indexed topics of each log.
    Named(usize),
    /// Every other word it shows whole.
    Shown(usize),
    /// Parts of the shown words: an address or an integer packed in one.
    Parts(usize),
    /// Hashes of what it shows.
    Hashes(usize),
    /// What the accounts it wrote to logged, after its first two names.
    Own(usize),
    /// The same with the topics only.
    OwnTopics(usize),
    /// Every integer this close to a small one its own accounts logged,
    /// which finds the ticks a swap crossed. Inside a found place, only when
    /// an account that touched the place logged it.
    Near(u64),
    /// The block's number and time.
    Clock,
    /// Integers from 0.
    Small(u64),
    /// Every account of the Change List.
    Accounts,
    /// The accounts the Change List lists with no change, lowest address
    /// first: they were called or read, and any transaction may have done
    /// it.
    Untied(usize),
}

/// Where a stage starts to hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum At {
    /// The fixed positions in `from..to`.
    Low(u64, u64),
    /// The mappings inside known ERC-7201 namespaces: [`NAMESPACES`].
    Names,
    /// Every slot that is the hash of a known string: [`fixed_roots`].
    ///
    /// [`fixed_roots`]: crate::search
    Roots,
    /// The first slots of each place found so far.
    Inside(u64),
    /// The first slots after each constant in an account's code.
    Code(u64),
}

/// What is hashed there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Form {
    /// Nothing: the slot is a hash already.
    Itself,
    /// `keccak256(slot)`: the data of a dynamic array.
    Array,
    /// Mapping levels, outermost first, each with the keys tried at it.
    Map(HashOrder, &'static [&'static [Class]]),
    /// One mapping level keyed by each byte string the transaction shows.
    Text(HashOrder),
}

/// One pass over the transactions of a block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stage {
    /// `true` when only transactions with an unplaced write take part, and a
    /// key places only the writes of transactions that show it.
    pub(crate) open: bool,
    pub(crate) at: &'static [At],
    pub(crate) form: Form,
}

const fn all(at: &'static [At], form: Form) -> Stage {
    Stage {
        open: false,
        at,
        form,
    }
}

const fn open(at: &'static [At], form: Form) -> Stage {
    Stage {
        open: true,
        at,
        form,
    }
}

use At::{Code, Inside, Low, Names, Roots};
use Class::{Clock, Hashes, Named, Near, Own, OwnTopics, Parts, Shown, Small, Untied};
use Form::{Array, Itself, Map, Text};
use HashOrder::{KeySlot, SlotKey};

/// The stages that need nothing but the block, in order.
///
/// `keccak256(a ‖ b)` is key `a` at position `b` in Solidity and key `b` at
/// position `a` in Vyper, and the hash cannot say which. So every stage in
/// Solidity's order comes before any in Vyper's.
#[rustfmt::skip]
pub(crate) const STAGES: &[Stage] = &[
    all(&[Roots], Itself),
    all(&[Low(0, 64)], Array),
    all(&[Low(0, 16), Names], Map(KeySlot, &[&[Named(512), Small(256)]])),
    open(&[Low(16, 320)], Map(KeySlot, &[&[Named(512), Small(16)]])),
    open(&[Low(0, 32), Names], Map(KeySlot, &[&[Shown(512)]])),
    open(&[Low(0, 16)], Map(KeySlot, &[&[Parts(512), Hashes(256)]])),
    open(&[Low(0, 64)], Text(KeySlot)),
    open(&[Inside(24)], Array),
    open(&[Inside(8)], Map(KeySlot, &[&[Own(32), Clock, Small(16)]])),
    open(&[Low(0, 16), Names], Map(KeySlot, &[&[Own(12)], &[Own(12), Clock]])),
    open(&[Low(0, 16)], Map(KeySlot, &[&[Near(64)]])),
    open(&[Inside(6)], Map(KeySlot, &[&[Near(128)]])),
    open(&[Low(0, 4)], Map(KeySlot, &[&[Named(6)], &[Named(6)], &[Named(6)]])),
    open(&[Low(0, 16)], Map(KeySlot, &[&[Own(32)], &[Own(32), Clock]])),
    open(&[Low(0, 8)], Map(KeySlot, &[&[Near(256)]])),
    open(&[Low(0, 6)], Map(KeySlot, &[&[OwnTopics(8)], &[Parts(512), Shown(512)]])),
    open(&[Low(0, 12)], Map(KeySlot, &[&[Named(24)], &[Named(24)]])),
    open(&[Low(0, 12)], Map(KeySlot, &[&[OwnTopics(5)], &[Untied(512)]])),
    open(&[Low(0, 32)], Map(SlotKey, &[&[Named(512), Shown(512), Small(16)]])),
    open(&[Low(0, 64)], Text(SlotKey)),
    open(&[Inside(8)], Map(SlotKey, &[&[Own(16), Small(16)]])),
    open(&[Low(0, 32)], Map(SlotKey, &[&[OwnTopics(8)], &[OwnTopics(8)]])),
];

/// The stages that run after those when the caller supplies code.
#[rustfmt::skip]
pub(crate) const CODE_STAGES: &[Stage] = &[
    open(&[Code(4)], Map(KeySlot, &[&[Named(512), Shown(512), Small(16)]])),
    open(&[Code(4)], Map(KeySlot, &[&[Own(12)], &[Own(12), Clock]])),
    open(&[Code(4)], Array),
    open(&[Inside(24)], Array),
    open(&[Inside(8)], Map(KeySlot, &[&[Own(32), Clock, Small(16)]])),
];

/// ERC-7201 namespaces with the struct slots that hold mappings.
pub(crate) const NAMESPACES: [(&str, &[u64]); 8] = [
    ("openzeppelin.storage.ERC20", &[0, 1]),
    ("openzeppelin.storage.ERC721", &[2, 3, 4, 5]),
    ("openzeppelin.storage.ERC1155", &[0, 1]),
    ("openzeppelin.storage.AccessControl", &[0]),
    ("openzeppelin.storage.Nonces", &[0]),
    ("openzeppelin.storage.ERC721Enumerable", &[0, 1, 3]),
    ("openzeppelin.storage.ERC4626", &[0]),
    ("openzeppelin.storage.Votes", &[0, 1]),
];
/// ERC-7201 namespaces that hold plain values.
pub(crate) const PLAIN_NAMESPACES: [&str; 6] = [
    "openzeppelin.storage.Ownable",
    "openzeppelin.storage.Ownable2Step",
    "openzeppelin.storage.Pausable",
    "openzeppelin.storage.ReentrancyGuard",
    "openzeppelin.storage.Initializable",
    "openzeppelin.storage.EIP712",
];
/// Strings whose plain hash is a slot.
pub(crate) const KECCAK_ROOTS: [&str; 4] = [
    "org.zeppelinos.proxy.implementation",
    "org.zeppelinos.proxy.admin",
    "org.zeppelinos.proxy.owner",
    "diamond.standard.diamond.storage",
];

/// How a layout guides the search, before the stages above.
pub(crate) mod guide {
    use super::Class::{self, *};

    /// Keys tried at a mapping the layout declares at a known position.
    pub(crate) const FIRST: &[Class] = &[
        Named(512),
        Shown(512),
        Parts(512),
        Hashes(256),
        Near(512),
        Clock,
        Small(256),
        Accounts,
    ];
    /// Keys tried at each level inside another, and at the level above it.
    pub(crate) const INNER: &[Class] = &[Own(24), Named(24), Near(64), Clock, Small(16)];
    /// Hashing steps followed from a known position.
    pub(crate) const DEPTH: u8 = 4;
    /// Hashes spent on one layout of one account.
    pub(crate) const HASHES: usize = 1 << 22;
    /// Key types this narrow are tried whole: at the first level, and at the
    /// levels inside.
    pub(crate) const WHOLE_FIRST: u8 = 2;
    pub(crate) const WHOLE_INNER: u8 = 1;
}

#[cfg(test)]
mod tests {
    use alloc::{format, string::String, vec::Vec};

    use super::*;

    const DOC: &str = include_str!("../../../docs/format-v1.md");

    fn list(items: impl IntoIterator<Item = String>) -> String {
        items.into_iter().collect::<Vec<_>>().join(", ")
    }

    fn keys(classes: &[Class]) -> String {
        format!(
            "[{}]",
            list(classes.iter().map(|class| format!("{class:?}")))
        )
    }

    fn stages(stages: &[Stage]) -> String {
        let mut out = String::from("| # | Runs for | At | Hash |\n| --- | --- | --- | --- |\n");
        for (position, stage) in stages.iter().enumerate() {
            let form = match stage.form {
                Form::Map(order, levels) => format!(
                    "{order:?} {}",
                    levels
                        .iter()
                        .map(|classes| keys(classes))
                        .collect::<Vec<_>>()
                        .join(" × ")
                ),
                Form::Text(order) => format!("{order:?} Text"),
                Form::Array => "Array".into(),
                Form::Itself => "Itself".into(),
            };
            out += &format!(
                "| {} | {} | {} | {form} |\n",
                position + 1,
                if stage.open { "open" } else { "all" },
                list(stage.at.iter().map(|at| format!("{at:?}"))),
            );
        }
        out
    }

    /// The tables of the format document are this profile. A reader who
    /// writes a second decoder has only the document.
    #[test]
    fn the_format_document_shows_this_profile() {
        let bounds = [
            ("FIXED_BELOW", FIXED_BELOW),
            ("SPAN", SPAN),
            ("LOG_WORDS", LOG_WORDS as u64),
            ("CALLDATA_WORDS", CALLDATA_WORDS as u64),
            ("PACKED_SCAN", PACKED_SCAN as u64),
            ("WRITTEN_WORDS", WRITTEN_WORDS as u64),
            ("TEXTS", TEXTS as u64),
            ("TEXT_BYTES", TEXT_BYTES as u64),
            ("NEAR_SEEDS", NEAR_SEEDS as u64),
            ("NEAR_LOWEST", NEAR_MAGNITUDE.start),
            ("NEAR_HIGHEST", NEAR_MAGNITUDE.end - 1),
            ("INSIDE_PLACES", INSIDE_PLACES as u64),
            ("CODE_CONSTANTS", CODE_CONSTANTS as u64),
            ("GUIDE_DEPTH", guide::DEPTH.into()),
            ("GUIDE_HASHES", guide::HASHES as u64),
            ("GUIDE_WHOLE_FIRST", guide::WHOLE_FIRST.into()),
            ("GUIDE_WHOLE_INNER", guide::WHOLE_INNER.into()),
        ];
        let mut parts: Vec<String> = bounds
            .iter()
            .map(|(name, bound)| format!("| `{name}` | {bound} |"))
            .collect();
        parts.push(stages(STAGES));
        parts.push(stages(CODE_STAGES));
        parts.push(format!("| first | {} |", keys(guide::FIRST)));
        parts.push(format!("| inner | {} |", keys(guide::INNER)));
        parts.extend(NAMESPACES.iter().map(|(id, slots)| {
            format!(
                "| `{id}` | {} |",
                list(slots.iter().map(|n| format!("{n}")))
            )
        }));
        parts.extend(PLAIN_NAMESPACES.iter().map(|id| format!("- `{id}`\n")));
        parts.extend(KECCAK_ROOTS.iter().map(|id| format!("- `{id}`\n")));
        let missing: Vec<&String> = parts.iter().filter(|part| !DOC.contains(*part)).collect();
        assert!(
            missing.is_empty(),
            "docs/format-v1.md does not show:\n{}",
            missing
                .iter()
                .map(|part| part.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
}
