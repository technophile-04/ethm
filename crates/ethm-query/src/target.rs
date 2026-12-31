//! What a target is, by its form alone.

use alloy_primitives::{Address, B256, hex};
use ethm_providers::BlockRef;
use serde::{Deserialize, Serialize};

/// What a question is about, before anything was looked up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// An address.
    Account(Address),
    /// The hash of a transaction.
    Transaction(B256),
    /// A block.
    Block(BlockAt),
    /// A handle of the session, such as `@c1`.
    Handle(String),
    /// An ENS name. It has a dot.
    Ens(String),
    /// Any other word can only be a Label.
    Label(String),
}

impl Target {
    /// Reads a target. The error says what one looks like.
    ///
    /// A hash of 32 bytes is always a transaction's, so no answer is about
    /// another thing than the one that was meant.
    pub fn read(text: &str) -> Result<Self, String> {
        let text = text.trim();
        if text.starts_with('@') {
            return Ok(Self::Handle(text.into()));
        }
        if let Some(digits) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
            return match hex::decode(digits).as_deref() {
                Ok(bytes) if bytes.len() == 20 => Ok(Self::Account(Address::from_slice(bytes))),
                Ok(bytes) if bytes.len() == 32 => Ok(Self::Transaction(B256::from_slice(bytes))),
                _ => Err(format!(
                    "`{text}` is neither an address of 40 hex digits nor a transaction hash of 64"
                )),
            };
        }
        // `-10` alone is most likely an option that somebody got wrong.
        if let Some(block) = BlockAt::read(text).filter(|_| !text.starts_with('-')) {
            return Ok(Self::Block(block));
        }
        if is_name(text) {
            return Ok(Self::Ens(text.to_ascii_lowercase()));
        }
        let is_word = |it: char| it.is_ascii_alphanumeric() || it == '-' || it == '_';
        let starts_a_word = text.starts_with(|it: char| it.is_ascii_alphanumeric());
        match !starts_a_word || !text.chars().all(is_word) {
            true => Err(format!(
                "`{text}` is no target: give an address, an ENS name, a label such as USDC, a transaction hash, a block number, latest, finalized or a handle such as @c1"
            )),
            false => Ok(Self::Label(text.into())),
        }
    }
}

/// Whether text has the form of an ENS name, and not that of a file. Names
/// outside ASCII have rules this program does not know, and hashing one by
/// other rules would find somebody else.
fn is_name(text: &str) -> bool {
    text.is_ascii()
        && text.contains('.')
        && !text.contains(|it: char| it == '/' || it.is_ascii_whitespace())
        && !text.ends_with(".json")
        && !text.starts_with('.')
        && !text.ends_with('.')
}

/// A whole number: only digits, or groups of three with one kind of separator
/// between them, as a card prints `26,748,996`. A separator anywhere else is
/// most likely a slip, and the number without it would be another block.
fn number(text: &str) -> Option<u64> {
    let is_digits = |it: &str| !it.is_empty() && it.bytes().all(|it| it.is_ascii_digit());
    let separator = text.chars().find(|it| [',', '_'].contains(it));
    let Some(separator) = separator else {
        return is_digits(text).then(|| text.parse().ok())?;
    };
    let (first, rest) = text.split_once(separator)?;
    let is_grouped = is_digits(first)
        && first.len() <= 3
        && rest
            .split(separator)
            .all(|it| it.len() == 3 && is_digits(it));
    is_grouped.then(|| text.replace(separator, "").parse().ok())?
}

/// A block as a question names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockAt {
    /// One that a node can be asked for as it is.
    Is(BlockRef),
    /// The one that is so many before the newest one. Which that is, is found
    /// out in the command that asks, so nobody has to ask for the head first.
    Back(u64),
}

impl Default for BlockAt {
    fn default() -> Self {
        Self::Is(BlockRef::Latest)
    }
}

impl From<BlockRef> for BlockAt {
    fn from(block: BlockRef) -> Self {
        Self::Is(block)
    }
}

impl BlockAt {
    /// Reads a block: its number, its hash, `latest`, `finalized`, or how far
    /// it is before the newest one, as `-10` or `latest-10`.
    pub fn read(text: &str) -> Option<Self> {
        let back = text.strip_prefix("latest").unwrap_or(text);
        if let Some(back) = back.strip_prefix('-') {
            return number(back).map(Self::Back);
        }
        Some(Self::Is(match text {
            "latest" => BlockRef::Latest,
            "finalized" => BlockRef::Finalized,
            hash if hash.starts_with("0x") => BlockRef::Hash(hash.parse().ok()?),
            _ => BlockRef::Number(number(text)?),
        }))
    }

    /// The number of the block, when `head` is the newest one. None when it is
    /// named in a way that only a node can answer, or is before the first.
    pub(crate) fn number(self, head: u64) -> Option<u64> {
        match self {
            Self::Is(BlockRef::Latest) => Some(head),
            Self::Is(BlockRef::Number(number)) => Some(number),
            Self::Is(BlockRef::At(at)) => Some(at.number),
            Self::Is(BlockRef::Finalized | BlockRef::Hash(_)) => None,
            Self::Back(back) => head.checked_sub(back),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_form_says_what_a_target_is() {
        let address = "0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48";
        let hash = format!("0x{}", "ab".repeat(32));
        for (text, target) in [
            (address, Target::Account(address.parse().unwrap())),
            (&hash, Target::Transaction(B256::repeat_byte(0xab))),
            ("latest", Target::Block(BlockRef::Latest.into())),
            ("finalized", Target::Block(BlockRef::Finalized.into())),
            (
                "26748996",
                Target::Block(BlockRef::Number(26_748_996).into()),
            ),
            (
                "26,748,996",
                Target::Block(BlockRef::Number(26_748_996).into()),
            ),
            ("latest-10", Target::Block(BlockAt::Back(10))),
            ("@c1", Target::Handle("@c1".into())),
            ("vitalik.eth", Target::Ens("vitalik.eth".into())),
            ("Vitalik.ETH", Target::Ens("vitalik.eth".into())),
            ("@w3", Target::Handle("@w3".into())),
            ("1inch", Target::Label("1inch".into())),
            ("USDC", Target::Label("USDC".into())),
        ] {
            assert_eq!(Target::read(text), Ok(target), "{text}");
        }
        for wrong in [
            "",
            "0x12",
            "0xzz",
            "a b",
            "a b.eth",
            "\"USDC\"",
            "-1",
            "a/b.eth",
            "x.json",
            ".eth",
            "vital\u{131}k.eth",
            &hash[..65],
        ] {
            assert!(Target::read(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_block_can_be_named_by_how_far_back_it_is() {
        for (text, block) in [
            ("-10", BlockAt::Back(10)),
            ("latest-1,000", BlockAt::Back(1_000)),
            ("-0", BlockAt::Back(0)),
            ("-1_000_000", BlockAt::Back(1_000_000)),
            ("17", BlockRef::Number(17).into()),
            ("latest", BlockRef::Latest.into()),
        ] {
            assert_eq!(BlockAt::read(text), Some(block), "{text}");
        }
        for wrong in [
            "",
            "-",
            "--1",
            "latest+1",
            "latest-",
            "finalized-1",
            "-x",
            "0x12",
            // A separator that is not where a card has it.
            "latest-4,,_",
            "4,,_",
            "1,2",
            "12,34,567",
            "1234,567",
            "1,234_567",
            "1,234,",
            ",123",
            "-1_",
        ] {
            assert_eq!(BlockAt::read(wrong), None, "{wrong}");
        }
        assert_eq!(BlockAt::Back(3).number(10), Some(7));
        assert_eq!(BlockAt::Back(11).number(10), None);
    }
}
