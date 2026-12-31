//! What a run read, and whether a block touched any of it.

use std::collections::BTreeSet;

use alloy_eips::eip7928::AccountChanges;
use alloy_primitives::{Address, U256};
use ethm_core::{ChangeList, Fact, FactKind};
use ethm_state::Listed;
use revm::bytecode::opcode;
use serde::{Deserialize, Serialize};

/// The facts about its own block that a run asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EnvReads(u8);

impl EnvReads {
    /// The block time. The beacon chain's slot number counts as this too: it
    /// is the same clock in other units.
    pub const TIMESTAMP: Self = Self(1);
    /// The block number.
    pub const NUMBER: Self = Self(2);
    /// The base fee.
    pub const BASEFEE: Self = Self(4);
    /// The randomness of the beacon chain.
    pub const PREVRANDAO: Self = Self(8);
    /// The address that gets the block's fees.
    pub const COINBASE: Self = Self(16);
    /// The gas limit.
    pub const GASLIMIT: Self = Self(32);
    /// The base fee of blobs.
    pub const BLOBBASEFEE: Self = Self(64);
    /// The hash of an earlier block.
    pub const BLOCKHASH: Self = Self(128);

    /// Every one, with the words for it.
    pub const NAMES: [(Self, &'static str); 8] = [
        (Self::TIMESTAMP, "block time"),
        (Self::NUMBER, "block number"),
        (Self::BASEFEE, "base fee"),
        (Self::PREVRANDAO, "randomness"),
        (Self::COINBASE, "fee recipient"),
        (Self::GASLIMIT, "gas limit"),
        (Self::BLOBBASEFEE, "blob base fee"),
        (Self::BLOCKHASH, "block hash"),
    ];

    /// What an instruction asks of the block.
    pub(crate) fn of(instruction: u8) -> Self {
        match instruction {
            opcode::TIMESTAMP => Self::TIMESTAMP,
            opcode::SLOTNUM => Self::TIMESTAMP,
            opcode::NUMBER => Self::NUMBER,
            opcode::BASEFEE => Self::BASEFEE,
            opcode::DIFFICULTY => Self::PREVRANDAO,
            opcode::COINBASE => Self::COINBASE,
            opcode::GASLIMIT => Self::GASLIMIT,
            opcode::BLOBBASEFEE => Self::BLOBBASEFEE,
            opcode::BLOCKHASH => Self::BLOCKHASH,
            _ => Self::default(),
        }
    }

    /// Both together.
    pub fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Whether every one of `other` is here.
    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether the run asked nothing.
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The bits, as they are written down.
    pub fn bits(self) -> u8 {
        self.0
    }

    /// What was asked, in words.
    pub fn names(self) -> impl Iterator<Item = &'static str> {
        Self::NAMES
            .into_iter()
            .filter(move |(one, _)| self.contains(*one))
            .map(|(_, name)| name)
    }
}

/// Everything a run read. The EVM is deterministic, so while all of this
/// stays the same the run gives the same answer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadSet {
    /// Storage slots.
    pub slots: BTreeSet<(Address, U256)>,
    /// Accounts whose balance was read.
    pub balances: BTreeSet<Address>,
    /// Accounts whose code was read or run. A contract that creates another
    /// one reads its own nonce, and that counts here.
    pub codes: BTreeSet<Address>,
    /// Accounts that were not there. Any change of one can make it exist.
    pub absent: BTreeSet<Address>,
    /// What was read of the block.
    pub env: EnvReads,
}

impl ReadSet {
    /// Every account something was read of.
    pub fn accounts(&self) -> BTreeSet<Address> {
        self.slots
            .iter()
            .map(|(account, _)| *account)
            .chain(self.balances.iter().copied())
            .chain(self.codes.iter().copied())
            .chain(self.absent.iter().copied())
            .collect()
    }

    /// Whether a Fact is a change of something here.
    pub fn holds(&self, fact: &Fact) -> bool {
        let account = fact.account;
        self.absent.contains(&account)
            || match &fact.kind {
                FactKind::Storage(storage) => self.slots.contains(&(account, storage.slot)),
                FactKind::Balance => self.balances.contains(&account),
                FactKind::Nonce | FactKind::Code => self.codes.contains(&account),
            }
    }

    /// The block access indices at which a list changes something here.
    pub fn touched_at(&self, list: &ChangeList) -> BTreeSet<u32> {
        let changed = list.accounts().iter();
        changed.flat_map(|one| self.touched_by(one)).collect()
    }

    /// Whether a list changes anything here.
    pub fn is_touched(&self, list: &ChangeList) -> bool {
        let mut changed = list.accounts().iter();
        changed.any(|one| self.touched_by(one).next().is_some())
    }

    /// The accounts in a list that have something here changed.
    pub fn touched_accounts(&self, list: &ChangeList) -> BTreeSet<Address> {
        list.accounts()
            .iter()
            .filter(|changed| self.touched_by(changed).next().is_some())
            .map(|changed| changed.address)
            .collect()
    }

    /// The block access index of each change of something here, for one
    /// account.
    fn touched_by<'a>(&'a self, changed: &'a AccountChanges) -> impl Iterator<Item = u32> + 'a {
        let account = changed.address;
        let absent = self.absent.contains(&account);
        let balance = absent || self.balances.contains(&account);
        let code = absent || self.codes.contains(&account);
        let slots = changed
            .storage_changes
            .iter()
            .filter(move |slot| absent || self.slots.contains(&(account, slot.slot)))
            .flat_map(|slot| &slot.changes)
            .map(|change| change.block_access_index);
        let balances = changed.balance_changes.iter().filter(move |_| balance);
        let nonces = changed.nonce_changes.iter().filter(move |_| code);
        let codes = changed.code_changes.iter().filter(move |_| code);
        slots
            .chain(balances.map(|change| change.block_access_index))
            .chain(nonces.map(|change| change.block_access_index))
            .chain(codes.map(|change| change.block_access_index))
            // A list with an index that does not fit is refused when it is
            // read.
            .filter_map(|idx| u32::try_from(idx.0).ok())
    }
}

/// Whether a run has to be made again after a block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Staleness {
    /// Nothing it read changed, so it would give the same answer.
    Fresh,
    /// The block wrote to something it read.
    Touched,
    /// It reads the block itself, which is another one every time.
    Volatile,
}

/// Whether a run that read `reads` has to be made again after `block`, which
/// comes right after the block it was made at.
pub fn staleness(reads: &ReadSet, block: &Listed) -> Staleness {
    if !reads.env.is_empty() {
        Staleness::Volatile
    } else if reads.is_touched(&block.change_list) {
        Staleness::Touched
    } else {
        Staleness::Fresh
    }
}
