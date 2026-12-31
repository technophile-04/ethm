//! Whether a node and a run here say the same of a transaction (ADR 0019).
//!
//! Both had the same state, the same clock and the same gas. So every
//! difference is a mistake of one of them, or a node that means another block,
//! and none is left out of an answer.

use std::collections::BTreeMap;

use alloy_primitives::{Address, Bytes, U256, U512, address, b256, hex};
use ethm_providers::{Called, ETH, Simulated, SimulatedLog};
use ethm_views::{NotSent, Outcome, Ran};
use serde::{Deserialize, Serialize};

/// The account that ETH moves are logged by from the fork on in which the EVM
/// itself does so (EIP-7708).
pub(super) const SYSTEM: Address = address!("fffffffffffffffffffffffffffffffffffffffe");
const TRANSFER: alloy_primitives::B256 =
    b256!("ddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef");

/// Which runs there were of the transactions, and how they compare.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Compared {
    /// The node's run and the one here say the same.
    Agree,
    /// They do not.
    Differ(Vec<Difference>),
    /// Only the node ran them, and this is why.
    OnlyNode(String),
    /// Only this program did, and this is why.
    OnlyHere(String),
}

/// One thing that the two runs say differently.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Difference {
    /// The place of the transaction, from 0.
    pub transaction: usize,
    /// What it is about.
    pub about: Differs,
    /// What the node says.
    pub node: String,
    /// What the run here says.
    pub here: String,
}

/// What two runs can say differently.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Differs {
    /// Whether it succeeds.
    Status,
    /// The bytes it returns or reverts with.
    Returned,
    /// What it emits.
    Events,
    /// What the accounts gain and lose.
    Movements,
}

impl Differs {
    /// In words.
    pub fn words(self) -> &'static str {
        match self {
            Self::Status => "whether it succeeds",
            Self::Returned => "the bytes it ends with",
            Self::Events => "the events",
            Self::Movements => "what moved",
        }
    }
}

/// How a run ended, in the same form wherever it was.
pub(super) fn ended(outcome: &Outcome) -> Called {
    match outcome {
        Outcome::Returned(bytes) => Called::Returned(bytes.clone()),
        Outcome::Reverted(bytes) => Called::Reverted(bytes.clone()),
        // A node has no more to say of these than that they failed.
        Outcome::Halted(_) => Called::Reverted(Bytes::new()),
    }
}

/// Whether a log is ETH that moved, and nothing that a contract emitted.
pub(super) fn is_eth(log: &SimulatedLog) -> bool {
    (log.address == ETH || log.address == SYSTEM)
        && log.topics.len() == 3
        && log.topics[0] == TRANSFER
}

/// The logs that say what moved. A node that has ETH in its EVM's own logs and
/// in its trace says one move twice, and that is one. What only one of the two
/// has stays: then they do not say the same.
pub(super) fn moves(logs: &[SimulatedLog]) -> Vec<&SimulatedLog> {
    let mut by_system: Vec<&SimulatedLog> = logs.iter().collect();
    by_system.retain(|it| it.address == SYSTEM && is_eth(it));
    let mut is_said = |it: &SimulatedLog| {
        let same = |by: &&SimulatedLog| (&by.topics, &by.data) == (&it.topics, &it.data);
        let at = by_system.iter().position(same);
        at.map(|at| by_system.swap_remove(at)).is_some()
    };
    let mut moves: Vec<&SimulatedLog> = logs.iter().collect();
    moves.retain(|it| it.topics.first() == Some(&TRANSFER));
    moves.retain(|it| it.address != ETH || !is_said(it));
    moves
}

type Net = BTreeMap<(Address, Address, U256), (U512, U512)>;

/// What each account got and gave of each thing. That is all that is compared:
/// the order of ETH among the events is not for a node to say.
fn net(logs: &[SimulatedLog]) -> Net {
    let mut net = Net::new();
    for log in moves(logs) {
        let who = |at: usize| log.topics.get(at).map(|it| Address::from_word(*it));
        let (Some(from), Some(to)) = (who(1), who(2)) else {
            continue;
        };
        let (item, count) = match log.topics.get(3) {
            Some(id) => (U256::from_be_bytes(id.0), U256::ONE),
            None => (
                U256::ZERO,
                U256::try_from_be_slice(&log.data).unwrap_or_default(),
            ),
        };
        let token = if is_eth(log) { ETH } else { log.address };
        net.entry((from, token, item)).or_default().1 += U512::from(count);
        net.entry((to, token, item)).or_default().0 += U512::from(count);
    }
    net.retain(|_, (got, gave)| got != gave);
    for (got, gave) in net.values_mut() {
        let least = (*got).min(*gave);
        *got -= least;
        *gave -= least;
    }
    net
}

impl Compared {
    /// Compares what a node says of transactions with what a run here gave,
    /// and with why it `stopped`. Each thing is compared whatever the others
    /// are. Gas is no part of it: each client counts what is free in its own
    /// way.
    pub(super) fn of(node: &[Simulated], here: &[Ran], stopped: Option<&NotSent>) -> Self {
        let mut differences = Vec::new();
        for (transaction, (node, here)) in node.iter().zip(here).enumerate() {
            let mut differs = |about, (node, here): (String, String)| {
                differences.push(Difference {
                    transaction,
                    about,
                    node,
                    here,
                });
            };
            let ours = ended(&here.outcome);
            let of = |ended: &Called| match ended {
                Called::Returned(bytes) => ("succeeds", bytes.clone()),
                Called::Reverted(bytes) => ("reverts", bytes.clone()),
            };
            let ((is, said), (is_here, said_here)) = (of(&node.outcome), of(&ours));
            if is != is_here {
                differs(Differs::Status, (is.into(), is_here.into()));
            }
            if said != said_here {
                differs(Differs::Returned, apart(&said, &said_here));
            }
            let (told, ours) = (events(&node.logs), events(&here.logs));
            if told != ours {
                differs(Differs::Events, events_apart(&told, &ours));
            }
            let (told, ours) = (net(&node.logs), net(&here.logs));
            let keys = told.keys().chain(ours.keys());
            if let Some(key) = keys.min_by_key(|key| (told.get(key) == ours.get(key), **key))
                && told.get(key) != ours.get(key)
            {
                let words = |of: &Net| net_words(key, of.get(key).copied());
                differs(Differs::Movements, (words(&told), words(&ours)));
            }
        }
        if node.len() != here.len() {
            let why = match stopped {
                Some(NotSent::NotEnough { has, needs }) => {
                    format!("its sender has {has} wei and needs {needs}")
                }
                Some(NotSent::Invalid(problem)) => problem.clone(),
                None => "it did not run".into(),
            };
            let (can, cannot) = ("it can be sent".into(), format!("it cannot be sent: {why}"));
            let (node_says, here_says) = match node.len() > here.len() {
                true => (can, cannot),
                false => ("it cannot be sent".into(), can),
            };
            differences.push(Difference {
                transaction: node.len().min(here.len()),
                about: Differs::Status,
                node: node_says,
                here: here_says,
            });
        }
        match differences.is_empty() {
            true => Self::Agree,
            false => Self::Differ(differences),
        }
    }
}

/// What contracts emitted.
fn events(logs: &[SimulatedLog]) -> Vec<&SimulatedLog> {
    logs.iter().filter(|it| !is_eth(it)).collect()
}

/// What one side says and the other does not of bytes that differ.
fn apart(one: &Bytes, other: &Bytes) -> (String, String) {
    let both = one.iter().zip(other.iter());
    let same = both.take_while(|(one, other)| one == other).count();
    // The word that differs is what there is to see of a long one.
    let start = same / 32 * 32;
    let words = |it: &Bytes| match it.len() {
        0 => "no bytes".into(),
        // The same number in more bytes is another answer.
        length @ 1..=36 if one.len() != other.len() => {
            let bytes = if length == 1 { "byte" } else { "bytes" };
            format!("{length} {bytes}, {it}")
        }
        // One value, and its zeros in front say nothing.
        32 => format!("{:#x}", U256::from_be_slice(it)),
        1..=36 => it.to_string(),
        length => {
            let word = &it[start.min(length)..(start + 32).min(length)];
            match word.is_empty() {
                true => format!("{length} bytes"),
                false => format!(
                    "{length} bytes, with {} at {start}",
                    hex::encode_prefixed(word)
                ),
            }
        }
    };
    (words(one), words(other))
}

/// The same for what was emitted: how many events, and the first that is not
/// the same.
fn events_apart(one: &[&SimulatedLog], other: &[&SimulatedLog]) -> (String, String) {
    let same = one.iter().zip(other).take_while(|(it, is)| it == is);
    let at = same.count();
    let of = |own: &[&SimulatedLog], of_event: Option<String>| match of_event {
        Some(words) => format!("{}, with {words} at place {at}", own.len()),
        None => format!("{}, with none at place {at}", own.len()),
    };
    let (here, there) = (one.get(at), other.get(at));
    let (own, its) = match (here, there) {
        (Some(own), Some(its)) if own.address == its.address => {
            let topics = own.topics.len().max(its.topics.len());
            let differs = (0..topics).find(|it| own.topics.get(*it) != its.topics.get(*it));
            match differs {
                Some(topic) => {
                    let words = |it: &SimulatedLog| match it.topics.get(topic) {
                        Some(word) => format!("the topic {word}"),
                        None => format!("{} topics", it.topics.len()),
                    };
                    (Some(words(own)), Some(words(its)))
                }
                None => {
                    let (own, its) = apart(&own.data, &its.data);
                    (
                        Some(format!("the data {own}")),
                        Some(format!("the data {its}")),
                    )
                }
            }
        }
        (own, its) => {
            let words = |it: &&SimulatedLog| format!("one of {}", it.address);
            (own.map(words), its.map(words))
        }
    };
    (of(one, own), of(other, its))
}

/// What an account gets or gives of one thing.
fn net_words(
    (account, token, item): &(Address, Address, U256),
    of: Option<(U512, U512)>,
) -> String {
    let thing = match (*token == ETH, item.is_zero()) {
        (true, _) => "wei".into(),
        (false, true) => format!("of {token}"),
        (false, false) => format!("of item {item} of {token}"),
    };
    match of {
        Some((got, gave)) if gave.is_zero() => format!("{account} gets {got} {thing}"),
        Some((_, gave)) => format!("{account} gives {gave} {thing}"),
        None => format!("{account} gets and gives 0 {thing}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(address: Address, from: u8, to: u8, count: u64) -> SimulatedLog {
        let who = |it: u8| Address::repeat_byte(it).into_word();
        SimulatedLog {
            address,
            topics: vec![TRANSFER, who(from), who(to)],
            data: U256::from(count).to_be_bytes_vec().into(),
        }
    }

    fn both(outcome: &Outcome, logs: &[SimulatedLog]) -> (Simulated, Ran) {
        let node = Simulated {
            outcome: ended(outcome),
            gas_used: 1,
            logs: logs.to_vec(),
        };
        let here = Ran {
            outcome: outcome.clone(),
            gas_used: 2,
            logs: logs.to_vec(),
            writes: Vec::new(),
            preimages: Vec::new(),
            path: Vec::new(),
        };
        (node, here)
    }

    /// The same number in one byte and in a word are not the same bytes, and
    /// both sides of a difference have to look different.
    #[test]
    fn bytes_of_other_lengths_never_look_the_same() {
        let short = Bytes::from(vec![0x2a]);
        let word = Bytes::from(U256::from(0x2a).to_be_bytes_vec());
        let none = Bytes::new();
        let (one, other) = apart(&short, &word);
        assert_eq!(one, "1 byte, 0x2a");
        assert_eq!(other, format!("32 bytes, 0x{:064x}", 0x2a));
        assert_eq!(apart(&none, &word), ("no bytes".into(), other));
        // Two words have only their values to tell them apart.
        let next = Bytes::from(U256::from(0x2b).to_be_bytes_vec());
        assert_eq!(apart(&word, &next), ("0x2a".into(), "0x2b".into()));
        // It is the same for what an event has.
        let with = |data: &Bytes| SimulatedLog {
            data: data.clone(),
            ..log(Address::ZERO, 1, 2, 0)
        };
        let (one, other) = events_apart(&[&with(&short)], &[&with(&word)]);
        assert!(one.contains("the data 1 byte, 0x2a"), "{one}");
        assert!(other.contains("the data 32 bytes, 0x00"), "{other}");
    }

    fn about(node: Simulated, here: Ran) -> Vec<Differs> {
        match Compared::of(&[node], &[here], None) {
            Compared::Differ(all) => all.iter().map(|it| it.about).collect(),
            Compared::Agree => Vec::new(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn each_thing_that_two_runs_say_differently_is_said() {
        let token = Address::repeat_byte(9);
        let good = Outcome::Returned(vec![1].into());
        let logs = [log(token, 1, 2, 5), log(ETH, 1, 2, 7)];

        // Where the ETH is among the events, and the gas, is no difference.
        let (mut node, here) = both(&good, &logs);
        node.logs.reverse();
        assert_eq!(about(node, here), []);

        let (mut node, here) = both(&good, &logs);
        node.outcome = Called::Reverted(Bytes::new());
        node.logs.clear();
        // One that differs in how it ends is not let off the rest.
        let all = [
            Differs::Status,
            Differs::Returned,
            Differs::Events,
            Differs::Movements,
        ];
        assert_eq!(about(node, here), all);

        let (mut node, here) = both(&good, &logs);
        node.outcome = Called::Returned(vec![2].into());
        assert_eq!(about(node, here), [Differs::Returned]);

        let (mut node, here) = both(&good, &logs);
        node.logs[1] = log(ETH, 1, 2, 8);
        assert_eq!(about(node, here), [Differs::Movements]);

        let (mut node, here) = both(&good, &logs);
        node.logs[0].data = U256::from(6).to_be_bytes_vec().into();
        assert_eq!(about(node, here), [Differs::Events, Differs::Movements]);

        // A node says of a run that broke a rule only that it failed.
        let (node, here) = both(&Outcome::Halted("OutOfGas".into()), &[]);
        assert_eq!(about(node, here), []);
        let (node, _) = both(&good, &[]);
        assert!(matches!(
            Compared::of(&[node], &[], None),
            Compared::Differ(_)
        ));
    }

    /// After the fork a node can have each move of ETH twice: from the EVM and
    /// from its own trace.
    #[test]
    fn eth_that_the_evm_logs_is_counted_once() {
        let logs = [log(SYSTEM, 1, 2, 7), log(ETH, 1, 2, 7)];
        assert_eq!(moves(&logs).len(), 1);
        let good = Outcome::Returned(Bytes::new());
        let (node, mut here) = both(&good, &logs);
        here.logs.pop();
        assert_eq!(about(node, here), []);
    }
    /// Two moves that are not the same are no one move, whoever logged them.
    #[test]
    fn eth_that_the_node_says_two_things_of_is_a_difference() {
        let good = Outcome::Returned(Bytes::new());
        let (mut node, here) = both(&good, &[log(ETH, 1, 2, 7)]);
        node.logs.insert(0, log(SYSTEM, 1, 2, 9));
        assert_eq!(moves(&node.logs).len(), 2);
        assert_eq!(about(node, here), [Differs::Movements]);
        // The same twice is two moves, and each is said twice.
        let twice = [SYSTEM, SYSTEM, ETH, ETH].map(|by| log(by, 1, 2, 7));
        assert_eq!(moves(&twice).len(), 2);
    }

    /// Two sides that are said in the same words tell nobody what is wrong.
    #[test]
    fn what_differs_is_what_is_said() {
        let token = Address::repeat_byte(9);
        let long = |last: u8| {
            let mut bytes = vec![0; 96];
            bytes[95] = last;
            Bytes::from(bytes)
        };
        let good = |last: u8| Outcome::Returned(long(last));
        let differ = |node: Simulated, here: Ran| match Compared::of(&[node], &[here], None) {
            Compared::Differ(all) => all,
            other => panic!("{other:?}"),
        };
        let (mut node, here) = both(&good(1), &[log(token, 1, 2, 5)]);
        node.outcome = Called::Returned(long(2));
        node.logs[0].data = long(3);
        node.logs.push(log(token, 3, 4, 6));
        let all = differ(node, here);
        assert_eq!(all.len(), 3, "{all:?}");
        for it in &all {
            assert_ne!(it.node, it.here);
        }
        assert!(all[0].node.ends_with("02 at 64"), "{:?}", all[0]);

        let (node, mut here) = both(&good(1), &[log(token, 1, 2, 5)]);
        here.logs[0].topics[2] = Address::repeat_byte(7).into_word();
        let all = differ(node, here);
        assert_ne!(all[0].node, all[0].here);
        // Both speak of the same account.
        assert_eq!(all[1].node.split(' ').next(), all[1].here.split(' ').next());
    }

    /// Only the other run says that it cannot be sent, so it says why.
    #[test]
    fn one_that_only_the_node_would_send_has_the_reason() {
        let (node, _) = both(&Outcome::Returned(Bytes::new()), &[]);
        let stopped = NotSent::Invalid("too much gas".into());
        let Compared::Differ(all) = Compared::of(&[node], &[], Some(&stopped)) else {
            panic!("they differ")
        };
        assert_eq!((all.len(), all[0].transaction), (1, 0));
        assert!(all[0].here.contains("too much gas"));
    }
}
