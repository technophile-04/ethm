//! What a caller may add to a block: layouts and prior values.
//!
//! Both are optional. Each has a root that the stream header pins, so a
//! stream says exactly what it was made from.

use alloc::{collections::BTreeMap, vec::Vec};

use alloy_primitives::{Address, B256, Bytes, U256, keccak256};
use alloy_rlp::{Encodable, Header};
use ethm_eip8317::{Layout, LayoutEnvelope};

/// One layout in use for an account from a block access index on.
#[derive(Clone, Debug)]
struct Assignment {
    account: Address,
    from_idx: u32,
    layout: Layout,
    envelope: Option<LayoutEnvelope>,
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
    /// with the evidence in `envelope`. A layout with no envelope has earned
    /// no name grade.
    ///
    /// Whether the layout applies to the account is the caller's check, see
    /// [`Layout::applies`]. An assignment for the same account and index
    /// replaces the earlier one.
    pub fn assign(
        mut self,
        account: Address,
        from_idx: u32,
        layout: Layout,
        envelope: Option<LayoutEnvelope>,
    ) -> Self {
        let assignment = Assignment {
            account,
            from_idx,
            layout,
            envelope,
        };
        match self
            .assignments
            .binary_search_by_key(&(account, from_idx), |a| (a.account, a.from_idx))
        {
            Ok(position) => self.assignments[position] = assignment,
            Err(position) => self.assignments.insert(position, assignment),
        }
        self
    }

    /// Whether the set holds no layout.
    pub fn is_empty(&self) -> bool {
        self.assignments.is_empty()
    }

    /// The layout in use for `account` at block access index `idx`.
    pub fn at(&self, account: Address, idx: u32) -> Option<(&Layout, Option<&LayoutEnvelope>)> {
        self.assignments
            .iter()
            .rev()
            .find(|a| a.account == account && a.from_idx <= idx)
            .map(|a| (&a.layout, a.envelope.as_ref()))
    }

    /// Every layout assigned to `account`, earliest first.
    pub(crate) fn of(&self, account: Address) -> impl Iterator<Item = &Layout> {
        self.assignments
            .iter()
            .filter(move |a| a.account == account)
            .map(|a| &a.layout)
    }

    /// `keccak256` of the sorted `(account, from idx, LayoutId, envelope
    /// digest)` assignments. The envelope is in the root because name grades
    /// are read from it.
    pub fn root(&self) -> B256 {
        let mut payload = Vec::new();
        for a in &self.assignments {
            let digest = a.envelope.as_ref().map(LayoutEnvelope::digest);
            let fields: [&dyn Encodable; 4] = [
                &a.account,
                &a.from_idx,
                &a.layout.id().0,
                &digest.as_ref().map_or(&[][..], B256::as_slice),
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
