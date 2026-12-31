//! What a caller may add to a block: layouts and prior values.
//!
//! Both are optional. Each has a root that the stream header pins, so a
//! stream says exactly what it was made from.

use alloc::{collections::BTreeMap, vec::Vec};

use alloy_primitives::{Address, B256, Bytes, U256, keccak256};
use alloy_rlp::{Encodable, Header};
use ethm_eip8317::{EnvelopeError, Layout, LayoutEnvelope, LayoutId};

/// One layout in use for an account from a block access index on.
#[derive(Clone, Debug)]
pub(crate) struct Assignment {
    account: Address,
    pub(crate) from_idx: u32,
    pub(crate) layout: Layout,
    /// At most one per file the layout was read from, sorted by that file.
    envelopes: Vec<LayoutEnvelope>,
}

impl Assignment {
    /// The evidence for the file `part` of the layout.
    pub(crate) fn envelope(&self, part: LayoutId) -> Option<&LayoutEnvelope> {
        self.envelopes
            .binary_search_by_key(&part, LayoutEnvelope::layout)
            .ok()
            .map(|position| &self.envelopes[position])
    }
}

/// Why a layout was not assigned.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AssignError {
    /// An envelope is for another Layout File, or claims what its own file
    /// rules out.
    #[error(transparent)]
    Envelope(#[from] EnvelopeError),
    /// Two envelopes are for the same Layout File, so its grades would depend
    /// on which one is read.
    #[error("two envelopes are for the layout {0}")]
    EnvelopeTwice(B256),
}

/// Which layout describes which account. A proxy that is upgraded inside a
/// block has one assignment before the upgrade and one from it on.
#[derive(Clone, Debug, Default)]
pub struct LayoutSet {
    /// Sorted by account, then by `from_idx`.
    assignments: Vec<Assignment>,
}

impl LayoutSet {
    /// A set with no layout: the bare stream.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Uses `layout` for `account` from block access index `from_idx` on,
    /// with the evidence in `envelopes`.
    ///
    /// Every envelope is checked here with [`LayoutEnvelope::check`], so no
    /// name grade is ever read from evidence for another file. A layout
    /// joined by [`Layout::compose`] takes one envelope per part, and an
    /// entry is graded by the envelope of the part it was read from. A file
    /// with no envelope has earned no name grade.
    ///
    /// Whether the layout applies to the account is the caller's check, see
    /// [`Layout::applies`]. An assignment for the same account and index
    /// replaces the earlier one.
    pub fn assign(
        mut self,
        account: Address,
        from_idx: u32,
        layout: Layout,
        envelopes: impl IntoIterator<Item = LayoutEnvelope>,
    ) -> Result<Self, AssignError> {
        let mut envelopes: Vec<LayoutEnvelope> = envelopes.into_iter().collect();
        envelopes.sort_by_key(LayoutEnvelope::layout);
        for (position, envelope) in envelopes.iter().enumerate() {
            envelope.check(&layout)?;
            if position > 0 && envelopes[position - 1].layout() == envelope.layout() {
                return Err(AssignError::EnvelopeTwice(envelope.layout().0));
            }
        }
        let assignment = Assignment {
            account,
            from_idx,
            layout,
            envelopes,
        };
        match self
            .assignments
            .binary_search_by_key(&(account, from_idx), |a| (a.account, a.from_idx))
        {
            Ok(position) => self.assignments[position] = assignment,
            Err(position) => self.assignments.insert(position, assignment),
        }
        Ok(self)
    }

    /// Whether the set holds no layout.
    pub fn is_empty(&self) -> bool {
        self.assignments.is_empty()
    }

    /// The layout in use for `account` at block access index `idx`.
    pub fn at(&self, account: Address, idx: u32) -> Option<&Layout> {
        self.assigned(account, idx).map(|a| &a.layout)
    }

    /// The evidence for the file `part` of the layout in use for `account`
    /// at block access index `idx`. `part` is the file an entry was read
    /// from, see [`Layout::parts`].
    pub fn envelope(&self, account: Address, idx: u32, part: LayoutId) -> Option<&LayoutEnvelope> {
        self.assigned(account, idx)?.envelope(part)
    }

    /// Every top-level entry some supplied evidence has contradicted, with
    /// the file it is in.
    pub(crate) fn contradicted(&self) -> impl Iterator<Item = (LayoutId, &str)> {
        self.assignments
            .iter()
            .flat_map(|a| &a.envelopes)
            .flat_map(|envelope| {
                envelope
                    .contradictions()
                    .iter()
                    .map(|known| (envelope.layout(), known.entry.as_str()))
            })
    }

    /// What describes `account` at block access index `idx`.
    pub(crate) fn assigned(&self, account: Address, idx: u32) -> Option<&Assignment> {
        // The last one that starts at or before `idx`.
        let after = self
            .assignments
            .partition_point(|a| (a.account, a.from_idx) <= (account, idx));
        self.assignments[..after]
            .last()
            .filter(|a| a.account == account)
    }

    /// Every account with a layout. One can come up more than once.
    pub(crate) fn accounts(&self) -> impl Iterator<Item = Address> {
        self.assignments.iter().map(|a| a.account)
    }

    /// Every layout assigned to `account`, earliest first.
    pub(crate) fn of(&self, account: Address) -> impl Iterator<Item = &Layout> {
        let from = self.assignments.partition_point(|a| a.account < account);
        self.assignments[from..]
            .iter()
            .take_while(move |a| a.account == account)
            .map(|a| &a.layout)
    }

    /// `keccak256` of the sorted `(account, from idx, LayoutId, envelope
    /// digests)` assignments. The envelopes are in the root because name
    /// grades are read from them: their digests, 32 bytes each, in the order
    /// of the files they are for.
    pub fn root(&self) -> B256 {
        let mut payload = Vec::new();
        for a in &self.assignments {
            let mut digests = Vec::with_capacity(a.envelopes.len() * 32);
            for envelope in &a.envelopes {
                digests.extend_from_slice(envelope.digest().as_slice());
            }
            let fields: [&dyn Encodable; 4] = [
                &a.account,
                &a.from_idx,
                &a.layout.id().0,
                &digests.as_slice(),
            ];
            alloy_rlp::encode_list::<_, dyn Encodable>(&fields, &mut payload);
        }
        keccak256(listed(payload))
    }
}

fn listed(payload: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 9);
    Header {
        list: true,
        payload_length: payload.len(),
    }
    .encode(&mut out);
    out.extend_from_slice(&payload);
    out
}

/// Values from before the block, supplied by the caller: the old value of a
/// slot, and the code of an account.
///
/// `decode` works with any subset. A slot that is not here has `old: None`,
/// never a guess.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Prestate {
    slots: BTreeMap<(Address, U256), U256>,
    codes: BTreeMap<Address, Bytes>,
}

impl Prestate {
    /// No prior values.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Adds the value `slot` of `account` held before the block.
    pub fn with_slot(mut self, account: Address, slot: U256, value: U256) -> Self {
        self.slots.insert((account, slot), value);
        self
    }

    /// Adds the code `account` had before the block. The search reads the
    /// 32-byte constants in it as possible namespace bases.
    pub fn with_code(mut self, account: Address, code: Bytes) -> Self {
        self.codes.insert(account, code);
        self
    }

    /// The value `slot` of `account` held before the block.
    pub fn slot(&self, account: Address, slot: U256) -> Option<U256> {
        self.slots.get(&(account, slot)).copied()
    }

    /// The code `account` had before the block.
    pub fn code(&self, account: Address) -> Option<&Bytes> {
        self.codes.get(&account)
    }

    /// Whether the code of any account is here.
    pub(crate) fn has_code(&self) -> bool {
        !self.codes.is_empty()
    }

    /// `keccak256` of the sorted `(account, slot, value)` and `(account,
    /// code hash)` lists.
    pub fn root(&self) -> B256 {
        let mut slots = Vec::new();
        for ((account, slot), value) in &self.slots {
            let fields: [&dyn Encodable; 3] = [account, slot, value];
            alloy_rlp::encode_list::<_, dyn Encodable>(&fields, &mut slots);
        }
        let mut codes = Vec::new();
        for (account, code) in &self.codes {
            let fields: [&dyn Encodable; 2] = [account, &keccak256(code)];
            alloy_rlp::encode_list::<_, dyn Encodable>(&fields, &mut codes);
        }
        let mut payload = listed(slots);
        payload.extend_from_slice(&listed(codes));
        keccak256(listed(payload))
    }
}
