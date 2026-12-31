//! What `sim` is answered with, as types.

use alloy_primitives::{Address, Bytes, U256};
use ethm_core::Fact;
use ethm_providers::{AccessEntry, GasPrice, Pinned, StateOverrides, Unsent};
use ethm_views::{Frame, FrameKind};
use serde::{Deserialize, Serialize};

use super::Compared;
use crate::{
    answer::{CallCard, DecodedError, DecodedEvent, Money, Moved, Party, ResolvedName, Returned},
    badge::NameWord,
    engine::Command,
};

/// All that a simulation starts from, so that it can be run again. The names
/// in the question were looked up by then, and stay beside it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimSpec {
    /// The block whose state it starts from.
    pub at: Pinned,
    transactions: Vec<Tx>,
    balances: Vec<(Address, U256)>,
    codes: Vec<(Address, Bytes)>,
    slots: Vec<(Address, U256, U256)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    resolved: Vec<ResolvedName>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Tx {
    from: Address,
    to: Option<Address>,
    value: U256,
    data: Bytes,
    gas: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gas_price: Option<GasPrice>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    access_list: Vec<AccessEntry>,
}

impl SimSpec {
    pub(super) fn new<'t>(
        at: Pinned,
        transactions: impl Iterator<Item = &'t Unsent>,
        taken: &StateOverrides,
        resolved: &[ResolvedName],
    ) -> Self {
        let tx = |it: &Unsent| Tx {
            from: it.from,
            to: it.to,
            value: it.value,
            data: it.data.clone(),
            gas: it.gas,
            gas_price: it.gas_price,
            access_list: it.access_list.clone(),
        };
        let slots = taken.slots.iter();
        Self {
            at,
            transactions: transactions.map(tx).collect(),
            balances: taken.balances.iter().map(|(at, it)| (*at, *it)).collect(),
            codes: taken
                .codes
                .iter()
                .map(|(at, it)| (*at, it.clone()))
                .collect(),
            slots: slots.map(|((at, slot), it)| (*at, *slot, *it)).collect(),
            resolved: resolved.to_vec(),
        }
    }

    /// The ENS names that addresses in it were given by.
    pub fn resolved(&self) -> &[ResolvedName] {
        &self.resolved
    }

    pub(super) fn parts(&self) -> (Vec<Unsent>, StateOverrides) {
        let unsent = |it: &Tx| Unsent {
            from: it.from,
            to: it.to,
            value: it.value,
            data: it.data.clone(),
            gas: it.gas,
            gas_price: it.gas_price,
            access_list: it.access_list.clone(),
        };
        let slots = self.slots.iter();
        let taken = StateOverrides {
            balances: self.balances.iter().copied().collect(),
            codes: self.codes.iter().cloned().collect(),
            slots: slots.map(|(at, slot, it)| ((*at, *slot), *it)).collect(),
        };
        (self.transactions.iter().map(unsent).collect(), taken)
    }

    /// How many things are taken to be another than they are.
    pub fn overrides(&self) -> usize {
        self.balances.len() + self.codes.len() + self.slots.len()
    }
}

/// What transactions would do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimulationCard {
    /// What it starts from.
    pub spec: SimSpec,
    /// Each transaction that ran, in order.
    pub transactions: Vec<TriedCard>,
    /// Why the one after those cannot be sent.
    pub stopped: Option<Stopped>,
    /// What each account gains and loses by all of them, the senders first.
    pub moved: Vec<Moved>,
    /// What accounts allow others after all of them, where that changed.
    pub approvals: Vec<Approval>,
    /// The slots that hold another value after. None where nothing ran here.
    #[serde(with = "facts")]
    pub writes: Option<Vec<Fact>>,
    /// The price of gas that the block before burned, in wei. None on a chain
    /// where a transaction pays for more than its gas.
    pub base_fee: Option<U256>,
    /// Whether the node and the run here say the same.
    pub compared: Compared,
}

/// One transaction that was tried.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriedCard {
    /// Who would send it.
    pub from: Party,
    /// Whom it calls. None when it makes a contract.
    pub to: Option<Party>,
    /// What it sends, in wei.
    pub value: U256,
    /// What it calls. None when it calls nothing.
    pub call: Option<CallCard>,
    /// How it ends.
    pub ended: Ended,
    /// The gas it uses.
    pub gas_used: u64,
    /// What it emits, in order.
    pub events: Vec<DecodedEvent>,
    /// The calls down to the one that failed. Empty when it did not fail, or
    /// when nothing ran here.
    pub path: Vec<FrameCard>,
}

/// How a run ends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ended {
    /// It succeeds, and returns this.
    Succeeded(Returned),
    /// It reverts.
    Reverted {
        /// What it reverts with.
        data: Bytes,
        /// What that says.
        error: Option<DecodedError>,
    },
    /// It breaks a rule of the EVM, or runs out of gas.
    Halted(String),
}

impl Ended {
    /// Whether what it did stays.
    pub fn is_success(&self) -> bool {
        matches!(self, Self::Succeeded(_))
    }

    pub(crate) fn name(&self) -> Option<NameWord> {
        match self {
            Self::Reverted {
                error: Some(error), ..
            } => error.origin.and_then(NameWord::of),
            _ => None,
        }
    }
}

/// Why a transaction cannot be sent at all.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stopped {
    /// Its sender has less than it sends.
    NotEnough {
        /// Who sends it.
        sender: Address,
        /// What the sender has, in wei.
        has: U256,
        /// What it sends, in wei.
        value: U256,
        /// That with the gas it may use, at the price it names.
        needs: U256,
    },
    /// It breaks another rule for transactions.
    Invalid(String),
}

/// What an account allows another one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    /// Whose it is.
    pub owner: Party,
    /// Who may take it.
    pub spender: Party,
    /// What it is of.
    pub token: Party,
    /// The contract that keeps the allowance, when the token does not.
    pub through: Option<Party>,
    /// How much.
    pub allowed: Allowed,
}

/// How much of a token somebody may take.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Allowed {
    /// Nothing any more.
    Nothing,
    /// So much.
    Some(Money),
    /// More than there can be.
    Everything,
    /// This one item of a collection.
    Item(U256),
    /// Every item of a collection that the owner has or will have.
    EveryItem,
}

/// One call on the way to the one that failed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameCard {
    /// How it is made.
    pub kind: Way,
    /// Who makes it.
    pub from: Party,
    /// Whose state it runs on. None for a contract that is being made.
    pub to: Option<Party>,
    /// Whose code it runs, when that is another account's.
    pub code: Option<Party>,
    /// What it calls. None when it calls nothing.
    pub call: Option<CallCard>,
    /// The ETH it is sent, in wei.
    pub value: U256,
    /// How it ends.
    pub ended: Ended,
}

/// How a call is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Way {
    /// A plain call.
    Call,
    /// One that may change nothing.
    Static,
    /// One that runs the code of another on the caller's own state.
    Delegate,
    /// The making of a contract.
    Create,
}

impl From<FrameKind> for Way {
    fn from(kind: FrameKind) -> Self {
        match kind {
            FrameKind::Call => Self::Call,
            FrameKind::Static => Self::Static,
            FrameKind::Delegate => Self::Delegate,
            FrameKind::Create => Self::Create,
        }
    }
}

impl Way {
    /// The word for it, as Solidity has it.
    pub fn word(self) -> &'static str {
        match self {
            Self::Call => "call",
            Self::Static => "staticcall",
            Self::Delegate => "delegatecall",
            Self::Create => "create",
        }
    }
}

impl FrameCard {
    /// The words for its names.
    pub(crate) fn names(&self) -> Vec<Option<NameWord>> {
        let parties = [Some(&self.from), self.to.as_ref(), self.code.as_ref()];
        let parties = parties.into_iter().flatten().map(NameWord::of_party);
        let mut names: Vec<_> = parties.collect();
        names.push(self.ended.name());
        names.push(NameWord::of_call(self.call.as_ref()));
        names
    }
}

impl SimulationCard {
    /// The words for its names. An event and a slot that nobody names are
    /// counted, and claim nothing.
    pub(crate) fn names(&self) -> Vec<Option<NameWord>> {
        let mut names = Vec::new();
        for it in &self.transactions {
            names.push(NameWord::of_party(&it.from));
            names.extend(it.to.as_ref().map(NameWord::of_party));
            names.push(NameWord::of_call(it.call.as_ref()));
            names.push(it.ended.name());
            names.extend(it.events.iter().flat_map(DecodedEvent::names));
            names.extend(it.path.iter().flat_map(FrameCard::names));
        }
        names.extend(self.moved.iter().map(|it| NameWord::of_party(&it.account)));
        for it in &self.approvals {
            names.extend([&it.owner, &it.spender, &it.token].map(NameWord::of_party));
        }
        names
    }
}

impl Command<'_> {
    /// The calls of a path with their names. What a call says that it failed
    /// with is there where it is not what the one inside it said.
    pub(crate) fn frames(&mut self, path: &[Frame]) -> Vec<FrameCard> {
        let selectors = path.iter().filter_map(|it| {
            let (code, selector) = (it.code?, crate::decode::selector(&it.input)?);
            (!self.knows(code, selector)).then_some(ethm_providers::Selector::Function(selector))
        });
        let selectors: std::collections::BTreeSet<_> = selectors.collect();
        let signatures = self.signatures(selectors.into_iter().collect());
        let mut frames = Vec::new();
        for (at, it) in path.iter().enumerate() {
            let code = it.code.filter(|code| Some(*code) != it.to);
            // The names of a proxy are those of the code that it runs.
            let call = it
                .code
                .and_then(|code| self.call_card(code, &it.input, &signatures));
            frames.push(FrameCard {
                kind: it.kind.into(),
                from: self.party(it.from),
                to: it.to.map(|to| self.party(to)),
                code: code.map(|code| self.party(code)),
                call,
                value: it.value,
                ended: self.failed(&it.outcome, &path[at..], it.code),
            });
        }
        frames
    }
}

/// Facts as their canonical bytes.
mod facts {
    use serde::{Deserializer, Serializer, de::Error};

    use super::{Bytes, Deserialize, Fact, Serialize};

    pub(super) fn serialize<S: Serializer>(
        facts: &Option<Vec<Fact>>,
        to: S,
    ) -> Result<S::Ok, S::Error> {
        let bytes =
            |all: &Vec<Fact>| -> Vec<Bytes> { all.iter().map(|it| it.encode().into()).collect() };
        facts.as_ref().map(bytes).serialize(to)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        from: D,
    ) -> Result<Option<Vec<Fact>>, D::Error> {
        let bytes: Option<Vec<Bytes>> = Deserialize::deserialize(from)?;
        let all = bytes.map(|all| all.iter().map(|it| Fact::decode(it)).collect());
        all.transpose().map_err(D::Error::custom)
    }
}
