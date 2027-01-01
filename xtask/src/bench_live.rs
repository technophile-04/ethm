//! Measures how long each verb takes on public nodes, with no key.
//!
//! It runs the release binary as a user does, in a home of its own, and the
//! nodes are those that `ethm` takes when nobody names one. The times are of
//! today's network and today's nodes, so no test holds them: the tests count
//! round trips on recordings. What one round trip costs is the first row.
//!
//! Each question is asked once, and that time is its first. The home is one for
//! all of them, so a contract that an earlier question named is known by then.
//! After that it is asked again, each time at the block that is the newest
//! then. One chain follows the other, so that they do not share the connection.

use std::{
    env, fs,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use ethm_providers::{ChainRpc, LiveRpc, NodeChoice, RpcCall};
use serde_json::{Value, json};

use crate::{Result, root};

#[derive(clap::Args)]
pub(crate) struct Args {
    /// The chains to measure.
    #[arg(default_values_t = CHAINS.map(String::from))]
    chains: Vec<String>,
    /// How many warm runs the median is of.
    #[arg(long, value_name = "COUNT", default_value_t = 3, value_parser = clap::value_parser!(u64).range(1..=30))]
    runs: u64,
}

const CHAINS: [&str; 4] = ["mainnet", "base", "arbitrum", "optimism"];
const WALLET: &str = "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045";
/// What a daemon can answer with no node: a contract on a chain whose headers
/// commit to the Change Lists, at a block that it has proven.
const KEPT: (&str, &str) = ("hoodi", "0xd5cb9e7e2ddf90c8ff2cff47bbd5cca9a4ddfe1d");
const KEPT_TARGET: Duration = Duration::from_millis(10);

/// A question, and how long its answer may take.
struct Question {
    /// Its words.
    line: &'static str,
    warm: Option<Duration>,
    first: Option<Duration>,
    /// Only mainnet has a header that somebody vouches for.
    on_mainnet: bool,
}

const fn asked(line: &'static str, warm: Option<u64>, first: Option<u64>) -> Question {
    const fn time(it: Option<u64>) -> Option<Duration> {
        match it {
            Some(it) => Some(Duration::from_millis(it)),
            None => None,
        }
    }
    Question {
        line,
        warm: time(warm),
        first: time(first),
        on_mainnet: false,
    }
}

const QUESTIONS: [Question; 9] = [
    asked("call USDC totalSupply", Some(300), None),
    asked("show latest", Some(300), None),
    asked("show USDC", Some(500), Some(1_200)),
    asked(
        "show 0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045",
        Some(500),
        Some(1_200),
    ),
    asked("logs Permit2 --last 50", Some(1_200), None),
    asked("diff USDC --last 10", None, None),
    asked("tail USDC --last 5", None, None),
    asked(
        "sim USDC approve Permit2 100e6 --from 0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045",
        Some(800),
        None,
    ),
    Question {
        on_mainnet: true,
        ..asked(
            "call UniswapV3QuoterV2 quoteExactInputSingle (WETH,USDC,1000ether,500,0) --verify",
            Some(1_000),
            None,
        )
    },
];

/// How long one question took on one chain.
struct Took {
    first: Duration,
    warm: Duration,
}

type Cell = std::result::Result<Took, String>;

/// What was measured on one chain.
struct Measured {
    chain: String,
    node: String,
    round_trip: Duration,
    /// One for each question. None for one that is not asked there.
    cells: Vec<Option<Cell>>,
}

pub(crate) fn run(args: &Args) -> Result {
    let built = Command::new(env!("CARGO"))
        .args(["build", "--release", "--locked", "-p", "ethm-cli"])
        .current_dir(root())
        .status()?;
    if !built.success() {
        return Err("the release build failed".into());
    }
    let mut all = Vec::new();
    for chain in &args.chains {
        eprintln!("{chain}");
        let measured = measure(chain, args.runs);
        all.push(measured.map_err(|error| format!("{chain}: {error}"))?);
    }
    print!("{}", table(&all, args.runs));
    match kept(args.runs) {
        Ok(took) => println!(
            "`inspect <contract>` again on {}, with no node asked: {} (target: about {})",
            KEPT.0,
            ms(took),
            ms(KEPT_TARGET)
        ),
        Err(error) => println!("{}: {error}", KEPT.0),
    }
    Ok(())
}

/// The newest block that a user sees.
fn newest(user: &User) -> Result<String> {
    let (_, newest) = user.timed(&["show", "latest", "--json"])?;
    let newest: Value = serde_json::from_str(&newest)?;
    let newest = newest["at"]["block"].as_str();
    Ok(newest.ok_or("the newest block has no number")?.into())
}

/// How long an answer takes that the daemon has all of: the same again at the
/// head it trusts. A new head in between is one of the runs and not the median.
fn kept(runs: u64) -> Result<Duration> {
    let user = User::new(KEPT.0)?;
    let ask = || user.timed(&["inspect", KEPT.1]);
    ask()?;
    let times = (0..runs).map(|_| ask().map(|(took, _)| took));
    Ok(median(times.collect::<std::result::Result<_, _>>()?))
}

/// A user with an empty home, and nothing else in the environment.
struct User {
    home: PathBuf,
    chain: String,
}

impl User {
    fn new(chain: &str) -> Result<Self> {
        let home = env::temp_dir().join(format!("ethm-live-{}-{chain}", std::process::id()));
        fs::create_dir_all(&home)?;
        Ok(Self {
            home,
            chain: chain.into(),
        })
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(root().join("target/release/ethm"));
        command
            .args(args)
            .current_dir(&self.home)
            .env_clear()
            .env("ETHM_HOME", self.home.join("h"))
            .env("ETHM_CHAIN", &self.chain)
            .stdin(Stdio::null());
        command
    }

    /// Runs it and gives what it printed, with the time until it was done.
    fn timed(&self, args: &[&str]) -> std::result::Result<(Duration, String), String> {
        let start = Instant::now();
        let output = self.command(args).output();
        let took = start.elapsed();
        let output = output.map_err(|error| error.to_string())?;
        if output.status.success() {
            return Ok((took, String::from_utf8_lossy(&output.stdout).into_owned()));
        }
        let said = String::from_utf8_lossy(&output.stderr).into_owned();
        Err(said.lines().next().unwrap_or("it says nothing").into())
    }
}

impl Drop for User {
    fn drop(&mut self) {
        let _ = self.command(&["daemon", "stop"]).output();
        let _ = fs::remove_dir_all(&self.home);
    }
}

fn measure(chain: &str, runs: u64) -> Result<Measured> {
    let node = NodeChoice::new(Some(chain.parse()?), None, |_| None)?;
    let node = LiveRpc::new(node.url());
    let round_trip = round_trip(&node, runs)?;
    let user = User::new(chain)?;
    // The daemon starts with it, which is no part of an answer.
    newest(&user)?;

    let mut cells = Vec::new();
    for question in &QUESTIONS {
        if question.on_mainnet && chain != "mainnet" {
            cells.push(None);
            continue;
        }
        let words: Vec<&str> = question.line.split(' ').collect();
        let ask = || user.timed(&words).map(|(took, _)| took);
        let took = ask().and_then(|first| {
            let warm = (0..runs)
                .map(|_| ask())
                .collect::<std::result::Result<_, _>>()?;
            Ok(Took {
                first,
                warm: median(warm),
            })
        });
        cells.push(Some(took));
    }
    Ok(Measured {
        chain: chain.into(),
        node: node.name(),
        round_trip,
        cells,
    })
}

/// One small question on a connection that is open.
fn round_trip(node: &LiveRpc, runs: u64) -> Result<Duration> {
    let call = [RpcCall {
        method: "eth_chainId",
        params: json!([]),
    }];
    let ask = || {
        let start = Instant::now();
        let said = node.send(&call).remove(0);
        said.map(|_| start.elapsed())
    };
    ask()?;
    let times = (0..runs).map(|_| ask());
    Ok(median(times.collect::<std::result::Result<_, _>>()?))
}

fn median(mut times: Vec<Duration>) -> Duration {
    times.sort_unstable();
    times[times.len() / 2]
}

/// The times as a table of Markdown, and under it what went wrong.
fn table(all: &[Measured], runs: u64) -> String {
    let row = |cells: Vec<String>| format!("| {} |\n", cells.join(" | "));
    let names = all.iter().map(|it| it.chain.clone());
    let mut text = row(["warm (first)".into(), "target".into()]
        .into_iter()
        .chain(names)
        .collect());
    text += &row(vec!["---".into(); all.len() + 2]);
    let trips = all.iter().map(|it| ms(it.round_trip));
    text += &row(["one round trip".into(), String::new()]
        .into_iter()
        .chain(trips)
        .collect());
    let mut failures = String::new();
    for (at, question) in QUESTIONS.iter().enumerate() {
        let line = question.line.replace(WALLET, "<wallet>");
        let target = match (question.warm, question.first) {
            (Some(warm), Some(first)) => format!("{} ({})", ms(warm), ms(first)),
            (Some(warm), None) => ms(warm),
            _ => String::new(),
        };
        let cells = all.iter().map(|one| match &one.cells[at] {
            None => String::new(),
            Some(Ok(took)) => {
                let over = |time: Duration, most: Option<Duration>| {
                    let mark = if most.is_some_and(|most| time > most) {
                        " *"
                    } else {
                        ""
                    };
                    format!("{}{mark}", ms(time))
                };
                let (warm, first) = (
                    over(took.warm, question.warm),
                    over(took.first, question.first),
                );
                format!("{warm} ({first})")
            }
            Some(Err(error)) => {
                failures += &format!("{}: `{line}`: {error}\n", one.chain);
                "failed".into()
            }
        });
        let cells: Vec<String> = cells.collect();
        text += &row([format!("`{line}`"), target]
            .into_iter()
            .chain(cells)
            .collect());
    }
    text += &format!(
        "\n`*` is over its target. Warm is the median of {runs} runs, one after the other. First is the run before them, which has what the rows above left.\n"
    );
    let nodes: Vec<&str> = all.iter().map(|it| it.node.as_str()).collect();
    text += &format!("Nodes, with no key: {}\n", nodes.join(", "));
    text + &failures
}

fn ms(time: Duration) -> String {
    format!("{} ms", time.as_millis())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_over_its_target_is_marked_and_a_failure_is_named() {
        let took = |warm, first| {
            Some(Ok(Took {
                first: Duration::from_millis(first),
                warm: Duration::from_millis(warm),
            }))
        };
        let mut cells: Vec<Option<Cell>> = QUESTIONS.iter().map(|_| took(9, 9)).collect();
        cells[0] = took(301, 2_000);
        cells[2] = took(500, 1_201);
        cells[3] = Some(Err("the node is away".into()));
        cells[8] = None;
        let text = table(
            &[Measured {
                chain: "base".into(),
                node: "https://node.example".into(),
                round_trip: Duration::from_millis(20),
                cells,
            }],
            3,
        );
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[2], "| one round trip |  | 20 ms |");
        assert_eq!(
            lines[3],
            "| `call USDC totalSupply` | 300 ms | 301 ms * (2000 ms) |"
        );
        assert!(lines[5].ends_with("| 500 ms (1200 ms) | 500 ms (1201 ms *) |"));
        assert!(lines[6].ends_with("| failed |"), "{}", lines[6]);
        assert!(text.ends_with("base: `show <wallet>`: the node is away\n"));
        assert!(lines[11].ends_with("| 1000 ms |  |"), "{}", lines[11]);
    }
}
