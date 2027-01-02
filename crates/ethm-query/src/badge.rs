//! The Trust Badge: where the values and the names of an answer came from.
//! These are two claims and are never added up, see ADR 0015.

use ethm_providers::{AskedArchive, NameOrigin};
use serde::{Deserialize, Serialize};

use crate::answer::{
    CallCard, Called, ContractCard, DecodedEvent, DiffCard, Found, GroupKey, Kind, LogsCard, Party,
    Returned, TailCard, Tailed, TransactionCard, WalletCard,
};
use crate::replay::ReplayCard;

/// Where values came from, the weakest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueWord {
    /// A node said so, and nothing checked it.
    Rpc,
    /// A run that was never sent gave it.
    Simulated,
    /// A trusted header commits to it.
    Proven,
}

impl ValueWord {
    /// The word on the badge.
    pub fn word(self) -> &'static str {
        match self {
            Self::Rpc => "rpc",
            Self::Simulated => "simulated",
            Self::Proven => "proven",
        }
    }
}

/// Where names came from, the strongest first. A Label is no word: it names an
/// address, and says nothing of the code there or of what its functions are
/// called.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NameWord {
    /// A build artifact on this machine with the same deployed bytecode.
    LocalAbi,
    /// Source that matches all but its metadata.
    PartialAbi,
    /// A file the user gave. Nothing was compared with the code.
    GivenAbi,
    /// A signature database.
    #[serde(rename = "4byte")]
    FourByte,
    /// Nothing describes it.
    NoAbi,
}

impl NameWord {
    /// The word for a name from there. Exact source has none, and neither has
    /// a Label. This is the one place that says so.
    pub fn of(origin: NameOrigin) -> Option<Self> {
        match origin {
            NameOrigin::Exact | NameOrigin::Label => None,
            NameOrigin::LocalAbi => Some(Self::LocalAbi),
            NameOrigin::GivenAbi => Some(Self::GivenAbi),
            NameOrigin::PartialAbi => Some(Self::PartialAbi),
            NameOrigin::FourByte => Some(Self::FourByte),
        }
    }

    /// The word on the badge.
    pub fn word(self) -> &'static str {
        match self {
            Self::LocalAbi => "local abi",
            Self::GivenAbi => "given abi",
            Self::PartialAbi => "partial abi",
            Self::FourByte => "4byte",
            Self::NoAbi => "no abi",
        }
    }
}

impl NameWord {
    /// The word for the name of an account. One without a name claims
    /// nothing.
    pub(crate) fn of_party(party: &Party) -> Option<Self> {
        Self::of(party.name.as_ref()?.origin)
    }

    /// The word for the function of a call. What calls nothing has none.
    pub(crate) fn of_call(call: Option<&CallCard>) -> Option<Self> {
        match &call?.function {
            Some(function) => Self::of(function.origin),
            None => Some(Self::NoAbi),
        }
    }
}

impl ContractCard {
    /// The words for its names. Code that nothing describes has none to show.
    pub(crate) fn names(&self) -> Vec<Option<NameWord>> {
        let of_code = match &self.source {
            Some(source) => NameWord::of(source.origin),
            None => Some(NameWord::NoAbi),
        };
        let mut names = vec![of_code, NameWord::of_party(&self.account)];
        let recent = self.recent.iter().flat_map(|it| &it.kinds);
        names.extend(recent.map(|(kind, _)| kind.word()));
        names
    }
}

impl WalletCard {
    /// The words for its names.
    pub(crate) fn names(&self) -> Vec<Option<NameWord>> {
        let named = [Some(&self.account), self.delegate.as_ref()];
        let mut names: Vec<_> = named
            .into_iter()
            .flatten()
            .map(NameWord::of_party)
            .collect();
        for it in self.activity.iter().flat_map(|it| &it.transactions) {
            names.push(it.call.as_ref().and_then(Kind::word));
            names.push(NameWord::of_party(&it.from));
            names.extend(it.to.as_ref().map(NameWord::of_party));
        }
        names
    }
}

impl Called {
    /// The words for the names around a call.
    pub(crate) fn names(&self) -> Vec<Option<NameWord>> {
        let of_result = match &self.returned {
            Returned::Bytes(bytes) if !bytes.is_empty() => Some(NameWord::NoAbi),
            Returned::Reverted {
                error: Some(error), ..
            } => error.origin.and_then(NameWord::of),
            _ => None,
        };
        let of_function = self.names.and_then(NameWord::of);
        let of_contract = self.contract.as_ref().and_then(NameWord::of_party);
        vec![of_result, of_function, of_contract]
    }
}

impl TransactionCard {
    /// The words for its names. An event that nobody names is counted and not
    /// named, so it claims nothing.
    pub(crate) fn names(&self) -> Vec<Option<NameWord>> {
        let of_call = NameWord::of_call(self.call.as_ref());
        let of_events = self
            .events
            .iter()
            .map(|it| it.origin.and_then(NameWord::of));
        let parties = [&self.to, &self.delegate, &self.created];
        let parties = parties.into_iter().flatten().chain([&self.from]);
        let authorized = self.authorizations.iter();
        let parties = parties.chain(authorized.flat_map(|it| {
            let both = [&it.authority, &it.delegate];
            both.into_iter().flatten()
        }));
        let parties = parties
            .chain(self.moved.iter().map(|it| &it.account))
            .chain(self.events.iter().map(|it| &it.emitter));
        let mut names = vec![of_call];
        names.extend(of_events);
        names.extend(parties.map(NameWord::of_party));
        names.extend(self.replay.iter().flat_map(ReplayCard::names));
        names
    }
}

impl DecodedEvent {
    /// The words for its names.
    pub(crate) fn names(&self) -> [Option<NameWord>; 2] {
        [
            self.origin.and_then(NameWord::of),
            NameWord::of_party(&self.emitter),
        ]
    }
}

impl Kind {
    pub(crate) fn word(&self) -> Option<NameWord> {
        self.origin.and_then(NameWord::of)
    }
}

impl LogsCard {
    /// The words for its names.
    pub(crate) fn names(&self) -> Vec<Option<NameWord>> {
        let targets = self
            .targets
            .iter()
            .map(|it| NameWord::of_party(&it.account));
        let mut names: Vec<Option<NameWord>> = targets.collect();
        names.extend(self.kinds.iter().map(|(kind, _)| kind.word()));
        match &self.found {
            Found::Events(events) => names.extend(events.iter().flat_map(DecodedEvent::names)),
            Found::Groups { groups, .. } => {
                let keys = groups.iter().flat_map(|it| &it.key);
                names.extend(keys.map(|it| match it {
                    GroupKey::Contract(party) => NameWord::of_party(party),
                    GroupKey::Event(kind) => kind.word(),
                    _ => None,
                }));
            }
            Found::Net { flows, .. } => {
                for flow in flows {
                    names.push(NameWord::of_party(&flow.token));
                    let lines = flow.gained.iter().chain(&flow.lost);
                    names.extend(lines.map(|it| NameWord::of_party(&it.account)));
                }
            }
        }
        names
    }
}

impl TailCard {
    /// The words for its names.
    pub(crate) fn names(&self) -> Vec<Option<NameWord>> {
        let targets = self
            .targets
            .iter()
            .map(|it| NameWord::of_party(&it.account));
        let mut names: Vec<Option<NameWord>> = targets.collect();
        let views = self.followed.iter().filter_map(|it| it.view.names);
        names.extend(views.map(NameWord::of));
        match &self.found {
            Tailed::Blocks(blocks) => {
                let outcomes = blocks.iter().filter_map(|it| it.block.outcome.as_ref());
                let busiest = outcomes.flat_map(|it| &it.busiest);
                names.extend(busiest.map(|(party, _)| NameWord::of_party(party)));
            }
            Tailed::Targets(blocks) => {
                for block in blocks {
                    let kinds = block.kinds.iter().chain(&block.calls);
                    names.extend(kinds.map(|(kind, _)| kind.word()));
                    for it in &block.transactions {
                        names.extend(it.events.iter().flat_map(DecodedEvent::names));
                        names.push(it.call.as_ref().and_then(Kind::word));
                        names.push(NameWord::of_party(&it.from));
                        names.extend(it.to.as_ref().map(NameWord::of_party));
                    }
                }
            }
        }
        names
    }
}

impl DiffCard {
    /// The words for its names.
    pub(crate) fn names(&self) -> Vec<Option<NameWord>> {
        let mut names = self.after.names();
        names.extend(self.kinds.iter().map(|(kind, _)| kind.word()));
        names.extend(self.samples.iter().flat_map(DecodedEvent::names));
        let runs = self.runs.iter().flat_map(|it| [&it.before, &it.after]);
        names.extend(runs.flatten().map(NameWord::of_party));
        names
    }
}

/// What stands behind an answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trust {
    /// The weakest word among the values.
    pub values: ValueWord,
    /// What the state was that a simulation started from. None for every other
    /// answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub basis: Option<ValueWord>,
    /// The weakest word among the names. None when all come from exact source,
    /// or when there are none.
    pub names: Option<NameWord>,
    /// The node that was asked, by its scheme and host.
    pub node: String,
    /// The archives that were asked for what that node does not keep any more.
    /// There is none for a node that the user named, see ADR 0020.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub archives: Vec<AskedArchive>,
    /// What the answer goes without, and why.
    pub notes: Vec<String>,
}

impl Trust {
    /// The badge of values and names that have these words.
    pub fn of(
        node: String,
        values: impl IntoIterator<Item = ValueWord>,
        names: impl IntoIterator<Item = Option<NameWord>>,
    ) -> Self {
        Self {
            // An answer that shows no value was still a node's to give.
            values: values.into_iter().min().unwrap_or(ValueWord::Rpc),
            basis: None,
            names: names.into_iter().flatten().max(),
            node,
            archives: Vec::new(),
            notes: Vec::new(),
        }
    }

    /// Takes in who was asked beside the node, and says it.
    pub(crate) fn asked_too(&mut self, archives: Vec<AskedArchive>) {
        let of = |answered: bool| {
            let those = archives.iter().filter(|it| it.answered == answered);
            let hosts: Vec<&str> = those.map(|it| it.node.as_str()).collect();
            let (last, others) = hosts.split_last()?;
            Some(match others {
                [] => (*last).to_owned(),
                _ => format!("{} and {last}", others.join(", ")),
            })
        };
        self.notes.push(match (of(true), of(false)) {
            (None, None) => return,
            (Some(said), None) => format!("{said} answered for what the node does not keep"),
            (Some(said), Some(silent)) => {
                format!("{said} answered for what the node does not keep; asked too: {silent}")
            }
            (None, Some(silent)) => {
                format!("asked for what the node does not keep, with no answer: {silent}")
            }
        });
        self.archives = archives;
    }

    /// Whether the answer passes `--strict`. Every policy asks for proof, so
    /// no answer with a value that was told passes any. A simulation is no
    /// fact of a chain, and passes when the state it started from is proven.
    pub fn is_strict(&self) -> bool {
        let shown = match self.values {
            ValueWord::Simulated => self.basis,
            word => Some(word),
        };
        shown == Some(ValueWord::Proven)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn badge(values: &[ValueWord], names: &[NameOrigin]) -> Trust {
        let names = names.iter().map(|it| NameWord::of(*it));
        Trust::of("node".into(), values.iter().copied(), names)
    }

    #[test]
    fn the_weakest_value_word_wins() {
        use ValueWord::{Proven, Rpc, Simulated};
        for (values, word) in [
            (&[Proven, Proven][..], "proven"),
            (&[Proven, Rpc], "rpc"),
            (&[Proven, Simulated], "simulated"),
            (&[Simulated, Rpc, Proven], "rpc"),
            (&[], "rpc"),
        ] {
            let trust = badge(values, &[]);
            assert_eq!(trust.values.word(), word, "{values:?}");
            assert_eq!(trust.is_strict(), word == "proven", "{values:?}");
        }
    }

    #[test]
    fn the_weakest_name_word_wins_and_exact_source_has_none() {
        use NameOrigin::{Exact, FourByte, GivenAbi, Label, LocalAbi, PartialAbi};
        for (names, word) in [
            (&[][..], None),
            (&[Exact, Exact], None),
            (&[Exact, PartialAbi], Some("partial abi")),
            // A Label takes nothing from exact source, and hides no caveat.
            (&[Exact, Label], None),
            (&[PartialAbi, Label], Some("partial abi")),
            (&[LocalAbi, PartialAbi], Some("partial abi")),
            (&[LocalAbi, GivenAbi], Some("given abi")),
            (&[GivenAbi, PartialAbi], Some("given abi")),
            (&[FourByte, GivenAbi], Some("4byte")),
        ] {
            let trust = badge(&[], names);
            assert_eq!(trust.names.map(NameWord::word), word, "{names:?}");
        }
        // One claim takes nothing from the other.
        let trust = badge(&[ValueWord::Proven], &[FourByte]);
        assert_eq!(trust.values, ValueWord::Proven);
    }
}
