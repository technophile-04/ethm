//! Whether a node and a run here say the same of a transaction (ADR 0019).
//!
//! Both had the same state, the same clock and the same gas. So every
//! difference is a mistake of one of them, or a node that means another block,
//! and none is left out of an answer.

use std::collections::BTreeMap;

use alloy_primitives::{Address, Bytes, U256, U512, address, b256};
use ethm_providers::{Called, ETH, Simulated, SimulatedLog};
use ethm_views::{Outcome, Ran};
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

/// The logs that say what moved. A node that logs ETH itself after the fork
/// says each move of it twice.
pub(super) fn moves(logs: &[SimulatedLog]) -> impl Iterator<Item = &SimulatedLog> {
    let by_system = logs.iter().any(|it| it.address == SYSTEM && is_eth(it));
    let is_twice = move |it: &&SimulatedLog| by_system && it.address == ETH;
    logs.iter()
        .filter(move |it| !is_twice(it) && it.topics.first() == Some(&TRANSFER))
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
    /// Compares what a node says of transactions with what a run here gave.
    /// Gas is no part of it: each client counts what is free in its own way.
    pub(super) fn of(node: &[Simulated], here: &[Ran]) -> Self {
        let mut differences = Vec::new();
        for (transaction, (node, here)) in node.iter().zip(here).enumerate() {
            let mut differs = |about, node: String, here: String| {
                differences.push(Difference {
                    transaction,
                    about,
                    node,
                    here,
                });
            };
            let ours = ended(&here.outcome);
            match (&node.outcome, &ours) {
                (Called::Returned(_), Called::Reverted(_)) => {
                    differs(Differs::Status, "succeeds".into(), "reverts".into());
                    continue;
                }
                (Called::Reverted(_), Called::Returned(_)) => {
                    differs(Differs::Status, "reverts".into(), "succeeds".into());
                    continue;
                }
                (Called::Returned(node), Called::Returned(here))
                | (Called::Reverted(node), Called::Reverted(here)) => {
                    if node != here {
                        differs(Differs::Returned, short(node), short(here));
                    }
                }
            }
            let emitted = |logs: &[SimulatedLog]| -> Vec<SimulatedLog> {
                logs.iter().filter(|it| !is_eth(it)).cloned().collect()
            };
            let (told, ours) = (emitted(&node.logs), emitted(&here.logs));
            if told != ours {
                let first = told.iter().zip(&ours).position(|(one, other)| one != other);
                let words = |count: usize| match first {
                    Some(at) => format!("{count}, and another one at place {at}"),
                    None => count.to_string(),
                };
                differs(Differs::Events, words(told.len()), words(ours.len()));
            }
            let (told, ours) = (net(&node.logs), net(&here.logs));
            if told != ours {
                let words = |one: &Net, other: &Net| {
                    let own = one.iter().find(|(key, it)| other.get(key) != Some(it));
                    own.map_or(
                        "nothing more".into(),
                        |((account, token, _), (got, gave))| {
                            format!("{account} gets {got} and gives {gave} of {token}")
                        },
                    )
                };
                differs(Differs::Movements, words(&told, &ours), words(&ours, &told));
            }
        }
        if node.len() != here.len() {
            differences.push(Difference {
                transaction: node.len().min(here.len()),
                about: Differs::Status,
                node: format!("{} can be sent", node.len()),
                here: format!("{} can be sent", here.len()),
            });
        }
        match differences.is_empty() {
            true => Self::Agree,
            false => Self::Differ(differences),
        }
    }
}

fn short(bytes: &Bytes) -> String {
    match bytes.len() {
        0 => "no bytes".into(),
        // One value, and its zeros in front say nothing.
        32 => format!("{:#x}", U256::from_be_slice(bytes)),
        1..=36 => bytes.to_string(),
        length => format!("{}… ({length} bytes)", Bytes::copy_from_slice(&bytes[..36])),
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

    fn about(node: Simulated, here: Ran) -> Vec<Differs> {
        match Compared::of(&[node], &[here]) {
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
        assert_eq!(about(node, here), [Differs::Status]);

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
        assert!(matches!(Compared::of(&[node], &[]), Compared::Differ(_)));
    }

    /// After the fork a node can have each move of ETH twice: from the EVM and
    /// from its own trace.
    #[test]
    fn eth_that_the_evm_logs_is_counted_once() {
        let logs = [log(SYSTEM, 1, 2, 7), log(ETH, 1, 2, 7)];
        assert_eq!(moves(&logs).count(), 1);
        let good = Outcome::Returned(Bytes::new());
        let (node, mut here) = both(&good, &logs);
        here.logs.pop();
        assert_eq!(about(node, here), []);
    }
}
