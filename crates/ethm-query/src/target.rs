//! What a target is, by its form alone.

use alloy_primitives::{Address, B256, hex};
use ethm_providers::BlockRef;

/// What a question is about, before anything was looked up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// An address.
    Account(Address),
    /// The hash of a transaction.
    Transaction(B256),
    /// A block.
    Block(BlockRef),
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
        if let Some(block) = block_ref(text) {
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

/// A block as it is named: its number, `latest` or `finalized`.
pub fn block_ref(text: &str) -> Option<BlockRef> {
    match text {
        "latest" => Some(BlockRef::Latest),
        "finalized" => Some(BlockRef::Finalized),
        // `26,748,996` is how a card prints it.
        number if number.starts_with(|it: char| it.is_ascii_digit()) => number
            .replace([',', '_'], "")
            .parse()
            .ok()
            .map(BlockRef::Number),
        _ => None,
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
            ("latest", Target::Block(BlockRef::Latest)),
            ("finalized", Target::Block(BlockRef::Finalized)),
            ("26748996", Target::Block(BlockRef::Number(26_748_996))),
            ("26,748,996", Target::Block(BlockRef::Number(26_748_996))),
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
}
