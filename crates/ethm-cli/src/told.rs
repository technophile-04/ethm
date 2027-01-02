//! The cards of the told path: what `show` and `call` print of an answer that
//! a node gave.
//!
//! The first line says where the values and the names came from, and nothing
//! below it repeats that. A symbol, a revert reason and a name out of a
//! signature database are text that anybody could have chosen, so they are
//! quoted. An amount is cut to a few places here, and `--json` has all of it.

mod card;
mod json;

use alloy_primitives::{Address, U256, U512, hex};
use ethm_core::{Class, Fact};
use ethm_eip8317::Root;
use ethm_providers::{ChainId, NameOrigin};
use ethm_query::proven::{BlockLine, Standing, Thing};
use ethm_query::{
    Amount, Answer, Compared, Data, Money, Party, Price, Reading, Returned, Shown, SimulationCard,
    Token,
};
use ethm_views::{Output, Value};

use crate::{
    failure::Failure,
    line::{self, Line},
    scope::Strict,
    source::Form,
    text::{plural, scaled},
    why,
    words::{self, Room, WHOLE_BYTES, grouped, label, quoted},
};

pub(crate) use card::{card, next};
pub(crate) use json::{answer as object, chain};

/// The most digits after the point of an amount that is one or more, and the
/// most digits that count of a smaller one.
const PLACES: usize = 6;

/// What `--strict` says of an answer that a node gave.
pub(crate) fn refusal(answer: &Answer, policy: Strict) -> Option<Failure> {
    if let Data::Simulation(it) = &answer.data {
        return refusal_of_run(answer, it, policy);
    }
    let word = answer.trust.values.word();
    (!answer.trust.is_strict()).then(|| {
        Failure::strict(format!(
            "the values are {word}: a node said so, and no trusted header was held against it"
        ))
    })
}

/// The same of a simulation. It passes when what it started from is proven, no
/// other run says something else, and its writes pass the policy.
fn refusal_of_run(answer: &Answer, it: &SimulationCard, policy: Strict) -> Option<Failure> {
    if let Compared::Differ(all) = &it.compared {
        let what: Vec<&str> = all.iter().map(|it| it.about.words()).collect();
        return Some(Failure::strict(format!(
            "the node's run and the run here differ: {}",
            what.join(", ")
        )));
    }
    if !answer.trust.is_strict() {
        return Some(Failure::strict(
            "what it started from is told: a node said so, and no trusted header was held against it".into(),
        ));
    }
    let Some(writes) = &it.writes else {
        return Some(Failure::strict("what it writes is not known".into()));
    };
    let of = |is_wrong: fn(Option<Class>) -> bool| {
        writes.iter().filter(|it| is_wrong(it.class())).count() as u64
    };
    let (count, what) = match policy {
        Strict::Unverified => return None,
        Strict::Unnamed => (of(|it| it != Some(Class::Named)), "without a proven name"),
        Strict::Dark => (of(|it| it == Some(Class::Dark)), "that nothing places"),
    };
    (count > 0).then(|| Failure::strict(format!("{} {what}", plural(count, "write"))))
}

/// The exit code's failure of a batch in which some calls have no answer. A
/// call that is wrong goes before one that the node did not answer.
pub(crate) fn unanswered(answer: &Answer) -> Option<Failure> {
    let Data::Calls { calls, .. } = &answer.data else {
        return None;
    };
    let failed: Vec<_> = calls
        .iter()
        .filter_map(|it| match &it.returned {
            Returned::Failed(wrong) => Some(wrong),
            _ => None,
        })
        .collect();
    let first = failed.iter().find(|it| it.is_usage).or(failed.first())?;
    Some(Failure::of_batch(
        first.is_usage,
        &format!(
            "{} of {} calls have no answer, the first: {}",
            failed.len(),
            calls.len(),
            first.problem
        ),
    ))
}

/// What an answer has beside what a node said.
#[derive(Clone, Copy, Default)]
pub(crate) struct Extra<'a> {
    /// How many seconds ago its block was, when that means something.
    pub(crate) ago: Option<u64>,
    /// What was written in its blocks.
    pub(crate) writes: Option<&'a Writes>,
    /// Whether each write of a simulation is listed.
    pub(crate) lists_writes: bool,
    /// Whether it was asked what is behind a simulation: the class and the
    /// place of each write, and where all of it is from.
    pub(crate) is_inspect: bool,
    /// How the part of a source is given.
    pub(crate) form: Form<'a>,
}

/// What contracts wrote in some blocks, by the Change Lists of those.
#[derive(Clone, Debug)]
pub(crate) struct Writes {
    pub(crate) found: Written,
    /// Whether a trusted header commits to every one of the lists.
    pub(crate) is_proven: bool,
}

#[derive(Clone, Debug)]
pub(crate) enum Written {
    /// How many writes there are in each block that has some, oldest first.
    Counts(Vec<(u64, u64)>),
    /// What is another value now than before the blocks.
    Moved {
        /// How many writes there are.
        writes: u64,
        /// How many places hold another value.
        places: usize,
        /// The last write of each place that has a name.
        named: Vec<Fact>,
    },
}

/// Whether a place has a name that is more than somebody's claim: a proven one,
/// or the one of a slot that ERC-1967 defines.
fn has_name(fact: &Fact) -> bool {
    let path = fact.storage().and_then(|it| it.path.as_ref());
    let is_standard = path.is_some_and(|it| matches!(it.root(), Root::Erc1967(_)));
    is_standard || fact.class() == Some(Class::Named)
}

impl Writes {
    /// None when not every block was read, or something in them is wrong. The
    /// command for writes alone says what.
    pub(crate) fn of(answer: ethm_query::proven::Answer) -> Option<Self> {
        let is_checked = |it: &BlockLine| it.standing == Standing::Checked;
        match answer {
            ethm_query::proven::Answer::Tail(tail) if tail.skipped.is_none() => {
                let blocks = tail.blocks.iter();
                let counts = blocks.map(|it| (it.block.number, it.coverage.writes));
                Some(Self {
                    is_proven: tail.blocks.iter().all(|it| is_checked(&it.block)),
                    found: Written::Counts(counts.filter(|it| it.1 > 0).collect()),
                })
            }
            ethm_query::proven::Answer::Diff(range) if range.contradictions.is_empty() => {
                let mut places = range.facts;
                places.retain(|it| it.storage().is_some());
                let count = places.len();
                places.retain(has_name);
                Some(Self {
                    is_proven: is_checked(&range.after) && is_checked(&range.to),
                    found: Written::Moved {
                        writes: range.writes,
                        places: count,
                        named: places,
                    },
                })
            }
            _ => None,
        }
    }
}

/// What gets a handle in the object of an answer: what does on its whole card.
pub(crate) fn things(answer: &Answer, extra: Extra<'_>) -> Vec<Thing> {
    line::things(&card(answer, extra, None))
}

/// The chain's own coin. On a chain that nobody described it can be any.
fn coin(chain: ChainId) -> &'static str {
    chain.profile().coin.unwrap_or("native")
}

/// An amount to read. Digits are left off and never rounded, so it does not
/// say more than there is.
fn amount(raw: U512, decimals: u8) -> String {
    let whole = scaled(raw, decimals);
    let Some((units, part)) = whole.split_once('.') else {
        return whole;
    };
    let zeros = part.len() - part.trim_start_matches('0').len();
    let most = match units {
        "0" => zeros + PLACES,
        _ => PLACES,
    };
    let part = &part[..part.len().min(most)];
    match part.trim_end_matches('0') {
        "" => units.into(),
        part => format!("{units}.{part}"),
    }
}

fn symbol(chain: ChainId, token: &Token) -> Line {
    match (token.is_native(), token.symbol.as_str()) {
        (true, _) => coin(chain).into(),
        (_, "") => ends(token.address),
        (_, symbol) => quoted(symbol).into(),
    }
}

/// An address that has no handle.
fn ends(account: Address) -> Line {
    Line::new().either(words::address(account), account.to_string())
}

fn native(chain: ChainId, wei: U256) -> String {
    format!("{} {}", amount(U512::from(wei), 18), coin(chain))
}

/// An amount without what it is of.
fn count(it: &Amount) -> String {
    let sign = if it.negative { "-" } else { "" };
    format!("{sign}{}", amount(it.raw, it.token.decimals))
}

fn of_token(chain: ChainId, it: &Amount) -> Line {
    Line::from(count(it) + " ").then(symbol(chain, &it.token))
}

/// A price without what it is of.
fn rate(it: &Price) -> String {
    let (units, part) = it.value.split_once('.').unwrap_or((&it.value, ""));
    match &part[..part.len().min(PLACES)] {
        "" => grouped(units),
        part => format!("{}.{part}", grouped(units)),
    }
}

/// What a price is of.
fn pair(chain: ChainId, it: &Price) -> Line {
    let line = symbol(chain, &it.of).text(" per ");
    line.then(symbol(chain, &it.per))
}

fn price(chain: ChainId, it: &Price) -> Line {
    Line::from(rate(it) + " ").then(pair(chain, it))
}

/// A name by whom it comes from: what a database gives is quoted, since
/// anybody can put a signature in one.
fn named(text: &str, origin: Option<NameOrigin>) -> String {
    match origin {
        Some(NameOrigin::FourByte) => quoted(text),
        _ => label(text),
    }
}

/// An account with its name in front, and its handle.
fn party(chain: ChainId, line: Line, it: &Party) -> Line {
    let line = match &it.name {
        Some(name) => line.text(format!("{} ", named(&name.text, Some(name.origin)))),
        None => line,
    };
    line.account(chain, it.address, true)
}

/// What an account gained or lost.
fn money(chain: ChainId, line: Line, it: &Money, signs: bool) -> Line {
    let sign = |negative: bool| match (negative, signs) {
        (true, _) => "-",
        (false, true) => "+",
        (false, false) => "",
    };
    match it {
        Money::Amount(it) => {
            let plus = if it.negative { "" } else { sign(false) };
            line.text(plus).then(of_token(chain, it))
        }
        Money::Raw {
            token,
            raw,
            negative,
        } => {
            let count = grouped(&raw.to_string());
            let line = line.text(format!("{}{count} units of ", sign(*negative)));
            party(chain, line, token)
        }
        Money::Item {
            token,
            id,
            negative,
        } => {
            let line = line.text(format!("{}#", sign(*negative)));
            party(chain, line.then(item(*id)).text(" of "), token)
        }
    }
}

/// The id of a token that is one of a kind. It is a name and no amount, so it
/// is never rounded: one that is too long to read has its ends, as a hash.
fn item(id: U256) -> Line {
    /// The most digits of one that somebody counted.
    const COUNTED: usize = 12;
    let digits = id.to_string();
    match digits.len() {
        0..=COUNTED => digits.into(),
        _ => Line::new().either(words::ends(&format!("{id:x}")), format!("{id:#x}")),
    }
}

fn value(chain: ChainId, line: Line, it: &Shown, room: Room) -> Line {
    match (&it.reading, &it.value) {
        (Some(Reading::Amount(amount)), _) => line.then(of_token(chain, amount)),
        (Some(Reading::Price(of)), raw) => line
            .then(plain(raw, room))
            .text(" = ")
            .then(price(chain, of)),
        (reading, Value::Address(account)) => {
            let line = match reading {
                Some(Reading::Label(name)) => line.text(format!("{} ", label(name))),
                _ => line,
            };
            address(chain, line, *account, room)
        }
        (_, value) => line.then(plain(value, room)),
    }
}

fn address(chain: ChainId, line: Line, account: Address, room: Room) -> Line {
    match (account.is_zero(), room) {
        // It stands for nobody, so there is nothing to ask about it.
        (true, _) => line.text("0x0"),
        (_, Room::Ends) => line.account(chain, account, true),
        (_, Room::Whole) => line
            .text(account.to_string())
            .handle(Thing::Account(account)),
    }
}

/// Bytes by their ends, and all of them in a card that is printed whole.
fn hex(bytes: &[u8]) -> Line {
    Line::new().either(words::raw(bytes), hex::encode_prefixed(bytes))
}

fn plain(value: &Value, room: Room) -> Line {
    match value {
        Value::Uint(number) if room == Room::Whole => grouped(&number.to_string()).into(),
        // A long one is rounded where there is no room.
        Value::Uint(number) if *number != U256::MAX => {
            Line::new().either(words::number(*number), grouped(&number.to_string()))
        }
        Value::Address(account) => ends(*account),
        Value::Bytes(bytes) if bytes.len() > WHOLE_BYTES => Line::new().either(
            format!("{} ({} bytes)", words::raw(bytes), bytes.len()),
            bytes.to_string(),
        ),
        Value::Bytes(bytes) if room == Room::Whole => bytes.to_string().into(),
        Value::Bytes(bytes) if !bytes.is_empty() => hex(bytes),
        Value::List(all) => {
            // How long each of several is would hide what they are.
            let one = |it: &Value| match it {
                Value::Bytes(bytes) if bytes.len() > WHOLE_BYTES => hex(bytes),
                it => plain(it, room),
            };
            let (first, more) = all.split_at(all.len().min(why::IN_LINE));
            let line = Line::from("[").then(joined(first.iter().map(one).collect(), ", "));
            if more.is_empty() {
                return line.text("]");
            }
            let more = more.iter().map(|it| Line::from(", ").then(one(it)));
            more.fold(line, |line, it| line.then(it.only_in_full()))
                .either(format!(", … {} in all", all.len()), "")
                .text("]")
        }
        Value::Tuple(fields) => {
            let fields = fields.iter().map(|it| output(it, room)).collect();
            Line::from("(").then(joined(fields, ", ")).text(")")
        }
        value => why::value(value, room).into(),
    }
}

/// A value with the name an ABI gives it.
fn output(it: &Output, room: Room) -> Line {
    match it.name.as_str() {
        "" => plain(&it.value, room),
        name => Line::from(label(name) + " ").then(plain(&it.value, room)),
    }
}

fn joined(all: Vec<Line>, between: &str) -> Line {
    let all = all.into_iter();
    all.reduce(|line, more| line.text(between).then(more))
        .unwrap_or_default()
}

/// Values with the names an ABI gives them.
fn values(chain: ChainId, line: Line, all: &[Shown], between: &str) -> Line {
    let mut line = line;
    for (at, it) in all.iter().enumerate() {
        if at > 0 {
            line = line.text(between);
        }
        if !it.name.is_empty() {
            line = line.text(format!("{} ", label(&it.name)));
        }
        line = value(chain, line, it, Room::Ends);
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Digits are cut and never rounded: nobody has more than it says.
    #[test]
    fn an_amount_is_cut_and_never_says_more() {
        let of = |raw: u128, decimals| amount(U512::from(raw), decimals);
        assert_eq!(of(1_284_199_999_999_999_999, 18), "1.284199");
        assert_eq!(of(81_234_567_890_123, 18), "0.0000812345");
        assert_eq!(of(2_310_550_000, 6), "2,310.55");
        assert_eq!(of(1_000_000_000_000_000_001, 18), "1");
        assert_eq!(of(0, 18), "0");
    }

    /// The ids of ENS names are hashes. Nobody finds one by its first digits
    /// and how many there are, and an id is no amount.
    #[test]
    fn the_id_of_an_item_is_never_rounded() {
        let small = item(U256::from(1_433_695));
        assert_eq!(small.plain(), "1433695");
        let hash = "0xaf2caa1c2ca1d027f1ac823b529d0a67cd144264b2789fa2ea4d63a67c7103cc";
        let name = item(hash.parse().unwrap());
        assert_eq!(name.plain(), "0xaf2c…03cc");
        for id in [U256::MAX, U256::from(10).pow(U256::from(76))] {
            let text = item(id).plain();
            assert!(text.starts_with("0x") && !text.contains('.'), "{text}");
        }
    }

    /// A token can call itself `ETH`, or write a line of its own.
    #[test]
    fn a_symbol_is_quoted_and_the_coin_is_not() {
        let mainnet = ChainId(1);
        let token = |symbol: &str| Token {
            address: Address::repeat_byte(7),
            decimals: 0,
            symbol: symbol.into(),
        };
        let symbol = |chain, token: &Token| symbol(chain, token).plain();
        assert_eq!(symbol(mainnet, &token("ETH")), "\"ETH\"");
        assert_eq!(symbol(mainnet, &token("a\nb")), "\"a\\u{a}b\"");
        assert_eq!(symbol(mainnet, &token("")), "0x0707…0707");
        let coin = Token {
            address: Address::ZERO,
            ..token("whatever")
        };
        assert_eq!(symbol(mainnet, &coin), "ETH");
        assert_eq!(symbol(ChainId(999), &coin), "native");
    }
}
