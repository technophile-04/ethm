//! The Slot Path: the place of a storage slot as steps anyone can recompute.

use alloc::{string::String, vec::Vec};

use alloy_primitives::{B256, Bytes, U256, keccak256};

/// Where a Slot Path starts.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Root {
    /// A fixed position.
    Slot(U256),
    /// An ERC-1967 slot, `keccak256(id) - 1`: 0 implementation, 1 admin,
    /// 2 beacon.
    Erc1967(u8),
    /// An ERC-7201 namespace,
    /// `keccak256(abi.encode(uint256(keccak256(id)) - 1)) & ~0xff`.
    Erc7201(String),
    /// `keccak256(id)`: ERC-8042 and the ZeppelinOS proxy slots.
    Keccak(String),
}

/// The identifiers ERC-1967 hashes, indexed by role.
const ERC1967_IDS: [&str; 3] = [
    "eip1967.proxy.implementation",
    "eip1967.proxy.admin",
    "eip1967.proxy.beacon",
];

impl Root {
    /// The slot this root names.
    pub fn eval(&self) -> U256 {
        match self {
            Self::Slot(slot) => *slot,
            Self::Erc1967(role) => {
                let id = ERC1967_IDS[usize::from(*role).min(2)];
                word(keccak256(id.as_bytes())).wrapping_sub(U256::from(1))
            }
            Self::Erc7201(id) => {
                let inner = word(keccak256(id.as_bytes())).wrapping_sub(U256::from(1));
                word(keccak256(inner.to_be_bytes::<32>())) & !U256::from(0xff)
            }
            Self::Keccak(id) => word(keccak256(id.as_bytes())),
        }
    }
}

/// How a mapping key enters the hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum KeyEnc {
    /// A 32-byte padded value.
    Word,
    /// Unpadded bytes: Solidity `string` and `bytes` keys.
    Raw,
    /// `keccak256(key)`: Vyper `String` and `Bytes` keys.
    Hashed,
}

/// The order of key and slot inside the hash of one mapping level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum HashOrder {
    /// `keccak256(key ‖ slot)`, Solidity.
    KeySlot,
    /// `keccak256(slot ‖ key)`, Vyper.
    SlotKey,
}

/// One step from a slot to the next.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Step {
    /// One mapping level.
    Key {
        /// The key bytes, before [`KeyEnc`] is applied.
        key: Bytes,
        /// How the key enters the hash.
        enc: KeyEnc,
        /// Which side of the hash input the key takes.
        order: HashOrder,
    },
    /// `slot = keccak256(slot)`: the data of a dynamic array or a long string.
    Deref,
    /// `slot = slot + n`, modulo 2^256: a struct member or an array element.
    Add(U256),
}

/// Why steps do not form a Slot Path in normal form.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PathFormError {
    /// An `Add(0)` step.
    #[error("an Add step of zero")]
    ZeroAdd,
    /// Two `Add` steps in a row.
    #[error("two Add steps in a row")]
    AdjacentAdds,
    /// An `Add` step directly after a `Slot` root.
    #[error("an Add step after a Slot root must be folded into the root")]
    UnfoldedAdd,
    /// A `Word` key that is not 32 bytes long.
    #[error("a Word key must be 32 bytes, found {0}")]
    KeyWidth(usize),
    /// An ERC-1967 role past 2.
    #[error("ERC-1967 role {0} is not implementation (0), admin (1) or beacon (2)")]
    Role(u8),
}

/// The place of a storage slot: a root followed by mapping keys, array
/// derefs and offsets. It holds no names.
///
/// A value of this type is always in normal form, so two paths to one place
/// by the same steps are equal and encode to the same bytes.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SlotPath {
    root: Root,
    steps: Vec<Step>,
}

impl SlotPath {
    /// A path of no steps.
    pub fn at(root: Root) -> Result<Self, PathFormError> {
        Self::new(root, Vec::new())
    }

    /// A path at a fixed position.
    pub fn slot(slot: U256) -> Self {
        Self {
            root: Root::Slot(slot),
            steps: Vec::new(),
        }
    }

    /// Builds a path from parts that are already in normal form, and refuses
    /// any that are not.
    pub fn new(root: Root, steps: Vec<Step>) -> Result<Self, PathFormError> {
        if let Root::Erc1967(role) = root
            && role > 2
        {
            return Err(PathFormError::Role(role));
        }
        let mut after_add = false;
        for (position, step) in steps.iter().enumerate() {
            match step {
                Step::Add(n) => {
                    if n.is_zero() {
                        return Err(PathFormError::ZeroAdd);
                    }
                    if after_add {
                        return Err(PathFormError::AdjacentAdds);
                    }
                    if position == 0 && matches!(root, Root::Slot(_)) {
                        return Err(PathFormError::UnfoldedAdd);
                    }
                    after_add = true;
                }
                Step::Key { key, enc, .. } => {
                    if *enc == KeyEnc::Word && key.len() != 32 {
                        return Err(PathFormError::KeyWidth(key.len()));
                    }
                    after_add = false;
                }
                Step::Deref => after_add = false,
            }
        }
        Ok(Self { root, steps })
    }

    /// Where the path starts.
    pub fn root(&self) -> &Root {
        &self.root
    }

    /// The steps after the root.
    pub fn steps(&self) -> &[Step] {
        &self.steps
    }

    /// Extends the path by one mapping level keyed by a 32-byte word.
    pub fn word_key(mut self, key: U256, order: HashOrder) -> Self {
        self.steps.push(Step::Key {
            key: Bytes::copy_from_slice(&key.to_be_bytes::<32>()),
            enc: KeyEnc::Word,
            order,
        });
        self
    }

    /// Extends the path by one mapping level keyed by a byte string.
    /// `enc` must be [`KeyEnc::Raw`] or [`KeyEnc::Hashed`].
    pub fn bytes_key(mut self, key: &[u8], enc: KeyEnc, order: HashOrder) -> Self {
        debug_assert!(enc != KeyEnc::Word);
        self.steps.push(Step::Key {
            key: Bytes::copy_from_slice(key),
            enc,
            order,
        });
        self
    }

    /// Extends the path by `slot = keccak256(slot)`.
    pub fn deref(mut self) -> Self {
        self.steps.push(Step::Deref);
        self
    }

    /// Extends the path by `slot = slot + n`, folding it into what is already
    /// there so that the result stays in normal form.
    pub fn plus(mut self, n: U256) -> Self {
        if n.is_zero() {
            return self;
        }
        match self.steps.last_mut() {
            Some(Step::Add(sum)) => {
                *sum = sum.wrapping_add(n);
                if sum.is_zero() {
                    self.steps.pop();
                }
            }
            Some(_) => self.steps.push(Step::Add(n)),
            None => match &mut self.root {
                Root::Slot(slot) => *slot = slot.wrapping_add(n),
                _ => self.steps.push(Step::Add(n)),
            },
        }
        self
    }

    /// Folds the steps from the root and returns the slot.
    pub fn eval(&self) -> U256 {
        self.steps
            .iter()
            .fold(self.root.eval(), |slot, step| step.apply(slot))
    }

    /// Whether recomputing the path takes at least one hash: a mapping key, a
    /// deref, or a root that is itself a hash of a fixed string.
    pub fn has_hash_step(&self) -> bool {
        !matches!(self.root, Root::Slot(_))
            || self.steps.iter().any(|step| !matches!(step, Step::Add(_)))
    }
}

impl Step {
    /// The slot this step leads to from `slot`.
    pub fn apply(&self, slot: U256) -> U256 {
        match self {
            Self::Key { key, enc, order } => hash_key(slot, key, *enc, *order),
            Self::Deref => word(keccak256(slot.to_be_bytes::<32>())),
            Self::Add(n) => slot.wrapping_add(*n),
        }
    }
}

/// The slot of one mapping level under `base`.
pub fn hash_key(base: U256, key: &[u8], enc: KeyEnc, order: HashOrder) -> U256 {
    let hashed;
    let key = match enc {
        KeyEnc::Word | KeyEnc::Raw => key,
        KeyEnc::Hashed => {
            hashed = keccak256(key);
            hashed.as_slice()
        }
    };
    let mut input = Vec::with_capacity(key.len() + 32);
    match order {
        HashOrder::KeySlot => {
            input.extend_from_slice(key);
            input.extend_from_slice(&base.to_be_bytes::<32>());
        }
        HashOrder::SlotKey => {
            input.extend_from_slice(&base.to_be_bytes::<32>());
            input.extend_from_slice(key);
        }
    }
    word(keccak256(&input))
}

fn word(hash: B256) -> U256 {
    U256::from_be_bytes(hash.0)
}
