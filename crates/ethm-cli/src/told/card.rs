//! One card for each kind of answer.

mod heard;
mod tried;

use std::collections::BTreeMap;

use ethm_providers::{ChainId, NameOrigin};
use ethm_query::proven::Thing;
use ethm_query::{
    ActivityCard, Answer, At, Authorized, BlockCard, Called, CodeCard, ContractCard, Data,
    DecodedError, DecodedEvent, EnsCard, Followed, Found, Further, GroupKey, NamedView, Older,
    Primary, ProxyCard, Recent, Returned, Shown, SourceCard, SourceFound, SourcePart, StorageRoot,
    Tailed, TransactionCard, USUAL_BLOCKS, WalletCard, panic_words,
};
use ethm_state::Chain;
use ethm_views::{Output, Value, ViewCall};

use super::{Extra, amount, hex, joined, money, named, native, output, party, value, values};
use crate::{
    line::{self, Line, Page, Style},
    source::{self as of_source, Form, Rows},
    text::{RERUN, plural},
    words::{Room, escaped, grouped, label, label_of_name, quoted},
};

/// The most characters of one note.
const NOTE: usize = 160;
/// The most characters of the arguments of one call among others.
const ARGUMENTS: usize = 60;
/// The widest name of an output that the others are lined up with.
const NAMES: usize = 28;
/// The most wallets that a transaction gives code to, one on a line.
const SIGNED: usize = 4;
/// The most kinds of events that are counted by name.
const KINDS: usize = 6;
/// The least that is left free for the line that says what was left out: what
/// it takes when only the ends of lines are.
const LAST: usize = 13 + ENDS.len() + 3 + RERUN.len() + 1;
const ENDS: &str = "the ends of some lines";
/// That there is more, in the fewest words.
const MORE: &str = "… more: --all";
/// The shortest that a line is cut to when a card has too little room.
const SHORTEST: usize = 40;

/// An answer as lines, in at most `cap` characters.
pub(crate) fn card(answer: &Answer, extra: Extra<'_>, cap: Option<usize>) -> Vec<Line> {
    let mut card = Card {
        chain: answer.chain,
        page: Page::new(cap),
        cap,
        rows: Vec::new(),
        what: "line",
        left_out: Vec::new(),
        not_shown: Vec::new(),
        kept: BTreeMap::new(),
        alarm: None,
        first: None,
    };
    let writes = |has_change_lists: bool| match extra.writes {
        Some(writes) => heard::writes(writes),
        None if has_change_lists && Chain::of(answer.chain).is_some() => {
            vec![title("writes").text("not read here: --writes has them, each with its proof")]
        }
        None => Vec::new(),
    };
    match &answer.data {
        Data::Contract(it) => card.contract(answer, it),
        Data::Wallet(it) => card.wallet(answer, it),
        Data::Block(it) => card.block(answer, it, extra.ago),
        Data::Transaction(it) => card.transaction(answer, it),
        Data::Calls { calls, round_trips } => card.calls(answer, calls, *round_trips),
        Data::Event(it) => card.one_event(answer, it),
        Data::Logs(it) => card.logs(answer, it),
        Data::Tail(it) => card.tail(
            answer,
            it,
            writes(it.has_change_lists && !it.targets.is_empty()),
        ),
        Data::Diff(it) => card.diff(answer, it, writes(it.has_change_lists)),
        Data::Simulation(it) => card.simulation(answer, it, extra),
        Data::Path(it) => card.reverted(answer, it),
        Data::Why(it) => card.why(answer, it),
        Data::Source(it) => card.source(answer, it, extra.form),
    }
    let lines = card.end(answer);
    match cap {
        None => line::in_full(lines),
        Some(_) => lines,
    }
}

/// The View of a call. One that somebody else makes is none.
fn view_of(call: &Called) -> Option<Thing> {
    let view = call.view.clone().filter(|_| call.from.is_none())?;
    Some(Thing::View(Box::new(NamedView {
        call: view,
        names: call.names,
        resolved: call.resolved.clone(),
    })))
}

/// The commands that go on from an answer. Only those that work on its chain
/// are named, and only those about `things`: the rest has no handle.
pub(crate) fn next(answer: &Answer, things: &[Thing]) -> Vec<Line> {
    let has = |thing: &Thing| things.contains(thing);
    let is_provable = Chain::of(answer.chain).is_some();
    let of = |before: &str, thing: &Thing, after: &str| {
        Line::from(before).again(thing.clone()).text(after)
    };
    match &answer.data {
        Data::Contract(it) if has(&Thing::Account(it.account.address)) => {
            let account = Thing::Account(it.account.address);
            // What the card did not wait for is the first thing to ask for.
            let all = || Some(format!(" --last {USUAL_BLOCKS}"));
            let events = it.recent.as_ref().map_or_else(all, further);
            let has_events = events.is_some();
            let events = events.map(|after| of("ethm logs ", &account, &after));
            let source = it.source.is_some().then(|| match has_events {
                true => of("ethm source ", &account, " --abi"),
                false => of("ethm source ", &account, ""),
            });
            let inspect = (is_provable && !has_events).then(|| of("ethm inspect ", &account, ""));
            events.into_iter().chain(inspect).chain(source).collect()
        }
        Data::Contract(_) => Vec::new(),
        Data::Source(it) if has(&Thing::Account(it.account.address)) => {
            let account = Thing::Account(it.account.address);
            let function = of_source::telling_function(&it.part);
            vec![match (&it.part, function) {
                (SourcePart::Abi(_), Some(name)) => {
                    of("ethm source ", &account, &format!(" --fn {name}"))
                }
                (SourcePart::Abi(_), None) => of("ethm source ", &account, ""),
                _ => of("ethm source ", &account, " --abi"),
            }]
        }
        Data::Source(_) => Vec::new(),
        Data::Wallet(it) => {
            let activity = it.activity.iter().flat_map(|it| &it.transactions);
            let newest = activity.map(|it| Thing::Transaction(it.hash)).find(has);
            let newest = newest.map(|it| of("ethm show ", &it, ""));
            newest.into_iter().collect()
        }
        Data::Event(it) => {
            let hash = Thing::Transaction(it.transaction);
            let emitter = Thing::Account(it.emitter.address);
            let all = [hash, emitter].into_iter().filter(has);
            all.map(|it| of("ethm show ", &it, "")).collect()
        }
        Data::Logs(it) => match &it.found {
            Found::Events(events) => {
                let event = heard::event_things(events).find(has);
                let by = events.iter().map(|it| Thing::Transaction(it.transaction));
                let event = event.map(|it| of("ethm inspect ", &it, ""));
                let by = by.into_iter().find(has).map(|it| of("ethm show ", &it, ""));
                event.into_iter().chain(by).collect()
            }
            Found::Groups { groups, .. } => {
                let keys = groups.iter().flat_map(|it| &it.key);
                let first = keys.filter_map(|key| match key {
                    GroupKey::Transaction { hash, .. } => Some(Thing::Transaction(*hash)),
                    GroupKey::Contract(it) => Some(Thing::Account(it.address)),
                    GroupKey::Field(it) => match it.value {
                        Value::Address(it) => Some(Thing::Account(it)),
                        _ => None,
                    },
                    _ => None,
                });
                let first = first.into_iter().find(has);
                first
                    .map(|it| of("ethm show ", &it, ""))
                    .into_iter()
                    .collect()
            }
            Found::Net { flows, .. } => {
                let lines = || flows.iter().flat_map(|it| it.lost.iter().chain(&it.gained));
                let by = lines().map(|it| Thing::Transaction(it.by)).find(has);
                let who = lines()
                    .map(|it| Thing::Account(it.account.address))
                    .find(has);
                let all = by.into_iter().chain(who);
                all.map(|it| of("ethm show ", &it, "")).collect()
            }
        },
        Data::Tail(it) => {
            let moved = |it: &&Followed| {
                let values =
                    |all: &[Shown]| all.iter().map(|it| it.value.clone()).collect::<Vec<_>>();
                values(&it.before) != values(&it.after)
            };
            let view = it.followed.iter().find(moved);
            let view = view.map(|it| Thing::View(Box::new(it.view.clone())));
            let why = view.filter(|it| is_provable && it_has_lists(answer) && has(it));
            let why = why.map(|it| of("ethm why ", &it, ""));
            let account = match &it.targets[..] {
                [one] => Some(Thing::Account(one.account.address)).filter(has),
                _ => None,
            };
            let writes = account.filter(|_| is_provable && it.has_change_lists);
            let writes = writes.map(|it| of("ethm tail ", &it, " --writes"));
            let first = match &it.found {
                Tailed::Targets(blocks) => {
                    let all = blocks.iter().flat_map(|it| &it.transactions);
                    all.map(|it| Thing::Transaction(it.hash)).find(has)
                }
                Tailed::Blocks(blocks) => {
                    let all = blocks
                        .iter()
                        .rev()
                        .filter_map(|it| it.block.outcome.as_ref());
                    let all = all.flat_map(|it| &it.busiest);
                    all.map(|(it, _)| Thing::Account(it.address))
                        .into_iter()
                        .find(has)
                }
            };
            let first = first.map(|it| of("ethm show ", &it, ""));
            why.into_iter().chain(first).chain(writes).take(2).collect()
        }
        Data::Diff(it) => {
            let account = Thing::Account(it.after.account.address);
            let by = it.runs.as_ref().and_then(|it| it.by);
            let by = by.map(|(_, hash)| Thing::Transaction(hash)).filter(has);
            let by = by.map(|it| of("ethm show ", &it, ""));
            let event = heard::event_things(&it.samples).find(has);
            let event = event.map(|it| of("ethm inspect ", &it, ""));
            let writes = (is_provable && it.has_change_lists && has(&account))
                .then(|| of("ethm diff ", &account, " --writes"));
            by.into_iter().chain(event).chain(writes).take(2).collect()
        }
        Data::Block(it) => {
            let number = answer.at.filter(|_| is_provable).map(|at| at.number);
            let writes = number.map(|it| Line::from(format!("ethm show {it} --writes")));
            let busiest = it.outcome.iter().flat_map(|it| &it.busiest).next();
            let busiest = busiest.map(|(it, _)| Thing::Account(it.address));
            let busiest = busiest.filter(has).map(|it| of("ethm show ", &it, ""));
            writes.into_iter().chain(busiest).collect()
        }
        Data::Transaction(it) if it.replay.is_some() && has(&Thing::Transaction(it.hash)) => {
            let hash = Thing::Transaction(it.hash);
            let inspect = is_provable.then(|| of("ethm inspect ", &hash, ""));
            let why = [of("ethm why ", &hash, "")];
            why.into_iter().chain(inspect).collect()
        }
        Data::Path(it) => {
            let hash = Some(Thing::Transaction(it.hash)).filter(has);
            let to = it.to.as_ref().map(|it| Thing::Account(it.address));
            let all = hash.into_iter().chain(to.filter(has));
            all.map(|it| of("ethm show ", &it, "")).collect()
        }
        Data::Simulation(it) => {
            let own = Thing::Simulation(Box::new(it.spec.clone()));
            let own = Some(own).filter(has);
            let to = it.transactions.first().and_then(|it| it.to.as_ref());
            let to = to.map(|it| Thing::Account(it.address)).filter(has);
            let inspect = own.map(|it| of("ethm inspect ", &it, ""));
            let show = to.map(|it| of("ethm show ", &it, ""));
            inspect.into_iter().chain(show).collect()
        }
        Data::Why(it) => {
            let view = Some(Thing::View(Box::new(it.view.clone()))).filter(has);
            let is_exact = is_provable && it.has_change_lists && !it.moves.is_empty();
            let view = view.map(|it| match is_exact {
                true => of("ethm why ", &it, " --verify"),
                false => of("ethm call ", &it, ""),
            });
            let by = it.moves.iter().rev().flat_map(|it| &it.transactions);
            let by = by.map(|it| Thing::Transaction(*it)).find(has);
            let by = by.map(|it| of("ethm show ", &it, ""));
            by.into_iter().chain(view).collect()
        }
        Data::Transaction(it)
            if is_provable && answer.at.is_some() && has(&Thing::Transaction(it.hash)) =>
        {
            let hash = Thing::Transaction(it.hash);
            vec![
                of("ethm show ", &hash, " --writes"),
                of("ethm inspect ", &hash, ""),
            ]
        }
        Data::Transaction(_) => Vec::new(),
        Data::Calls { calls, .. } => {
            let Some(view) = calls.iter().filter_map(view_of).find(has) else {
                return Vec::new();
            };
            let why = is_provable.then(|| of("ethm why ", &view, ""));
            why.into_iter()
                .chain([of("ethm call ", &view, "")])
                .collect()
        }
    }
}

/// Whether the blocks of an answer can be proven.
fn it_has_lists(answer: &Answer) -> bool {
    matches!(&answer.data, Data::Tail(it) if it.has_change_lists)
}

/// The rest of a `logs` command that looks at the most frequent event of a
/// contract. None when its name is not one that a command line takes as it is.
fn further(it: &Recent) -> Option<String> {
    let (kind, _) = it.kinds.first()?;
    let is_word = |it: &str| {
        !it.is_empty()
            && it.len() <= 40
            && it.chars().all(|it| it.is_ascii_alphanumeric() || it == '_')
    };
    let name = kind.name.as_deref().filter(|it| is_word(it))?;
    let how = match it.further.as_ref()? {
        Further::Net => "--net".to_owned(),
        Further::Group(field) if is_word(field) => format!("--group {field}"),
        Further::Group(_) => return None,
    };
    Some(format!(" {name} --last {USUAL_BLOCKS} {how} --top 5"))
}

struct Card {
    chain: ChainId,
    page: Page,
    /// The most characters of all of it.
    cap: Option<usize>,
    /// Lines that are printed as far as there is room.
    rows: Vec<Line>,
    /// What one of them is.
    what: &'static str,
    /// What was left out of it, each on a line of its own.
    left_out: Vec<Line>,
    /// What the card has no line for: how many, and what one is.
    not_shown: Vec<(usize, &'static str)>,
    /// Which lines of the page are there in any room that has more than two
    /// lines, by their place, with what stands for each in the fewest words.
    kept: BTreeMap<usize, Option<Line>>,
    /// What the first line has to say in any room.
    alarm: Option<String>,
    /// The number of the first row, when they are lines of a file.
    first: Option<usize>,
}

fn title(name: &str) -> Line {
    Line::from(format!("{name:<9}"))
}

fn place(at: Option<At>) -> String {
    match at {
        Some(at) => format!(" at block {}", grouped(&at.number.to_string())),
        None => String::new(),
    }
}

/// The two words of the Trust Badge.
fn badge(line: Line, answer: &Answer) -> Line {
    let line = line.text(match answer.trust.basis {
        // What would happen is no fact of the chain. What it starts from is.
        Some(basis) => format!(
            " · {} on {} state",
            answer.trust.values.word(),
            basis.word()
        ),
        None => format!(" · {}", answer.trust.values.word()),
    });
    match answer.trust.names {
        Some(word) => line.text(format!(" · {}", word.word())),
        None => line,
    }
}

fn is_final(line: Line, at: Option<At>) -> Line {
    match at.and_then(|at| at.is_final) {
        Some(true) => line.text(" · final"),
        Some(false) => line.text(" · not final"),
        None => line,
    }
}

fn size(bytes: usize) -> String {
    #[allow(clippy::cast_precision_loss, reason = "code is some kilobytes")]
    let kilobytes = bytes as f64 / 1024.0;
    format!("{kilobytes:.1} KB")
}

/// Whether an account keeps something of its own. Code that it runs and that
/// finds nothing there has no owner, no key and no setting to go by.
fn storage(it: StorageRoot) -> Line {
    title("storage").text(match it.is_empty() {
        true => "empty",
        false => "non-empty",
    })
}

fn code(it: &CodeCard) -> Line {
    Line::new()
        .hash(it.hash)
        .text(format!(" · {}", size(it.size)))
}

fn gas(gas: u64) -> String {
    match gas {
        0..1_000_000 => grouped(&gas.to_string()),
        _ => format!(
            "{}.{}M",
            grouped(&(gas / 1_000_000).to_string()),
            gas / 100_000 % 10
        ),
    }
}

fn duration(seconds: u64) -> String {
    match seconds {
        0..120 => format!("{seconds} s"),
        120..7_200 => format!("{} min", seconds / 60),
        7_200..172_800 => format!("{} h", seconds / 3_600),
        _ => format!("{} days", grouped(&(seconds / 86_400).to_string())),
    }
}

/// A line of a card while it is made to fit.
struct Fitted {
    line: Line,
    /// What stands for it in the fewest words. Only one that is
    /// [`Card::kept`] can have that, and it is never cut in its place.
    short: Option<Line>,
    is_kept: bool,
}

impl From<Line> for Fitted {
    fn from(line: Line) -> Self {
        Self {
            line,
            short: None,
            is_kept: false,
        }
    }
}

impl Fitted {
    /// The least it can be made to take.
    fn least(&self) -> usize {
        let width = self.line.width();
        let shortest = self.short.as_ref().map_or(SHORTEST, Line::width);
        width.min(shortest)
    }

    /// Makes it take less, by as much as `over` where it has that.
    fn give(&mut self, over: usize) {
        let line = std::mem::take(&mut self.line);
        self.line = match self.short.take() {
            Some(short) => short,
            None => {
                let without = line.width().saturating_sub(over);
                let half = line.width() / 2;
                line.cut(without.max(half).max(SHORTEST))
            }
        };
    }
}

/// Cuts the longest lines until all of them take at most `most` characters.
/// Those that a card keeps in any room give way last. Whether any was cut.
fn fit(lines: &mut [Fitted], most: usize) -> bool {
    let mut is_cut = false;
    loop {
        let all: usize = lines.iter().map(|it| it.line.width() + 1).sum();
        if all <= most {
            return is_cut;
        }
        let can_give = lines.iter_mut().filter(|it| it.line.width() > it.least());
        // Those that are kept come after all others, and then the longest.
        let next = can_give.max_by_key(|it| (!it.is_kept, it.line.width()));
        let Some(next) = next else {
            return is_cut;
        };
        next.give(all - most);
        is_cut = true;
    }
}

/// A card in a room that does not have its first line and its last: what the
/// answer is of, how far to trust it and that there is more, each as far as it
/// goes. An alarm is before all of them.
fn smallest(
    lines: Vec<Line>,
    left_out: &str,
    alarm: Option<&str>,
    answer: &Answer,
    cap: usize,
) -> Vec<Line> {
    let Some(header) = lines.into_iter().next().filter(|_| cap > 1) else {
        return Vec::new();
    };
    let rest = match left_out.is_empty() {
        true => MORE.into(),
        false => format!("… not shown: {left_out} · --all"),
    };
    let fits = |rest: &String| header.width() + 1 + rest.chars().count() < cap;
    let rest = Some(rest).filter(fits).unwrap_or_else(|| MORE.into());
    let rest = Some(Line::new().styled(Style::Faint, rest));
    // A room of a few words has only the first line.
    let rest = rest.filter(|rest| cap >= SHORTEST + rest.width());
    let room = cap - 1 - rest.as_ref().map_or(0, |it| it.width() + 1);
    let badge = badge(Line::new(), answer);
    let within = |header: Line, room: usize| match room.checked_sub(badge.width()) {
        // The end of the line is what says how far to trust the rest.
        Some(room) if room > badge.width() => header.cut(room).then(badge.clone()),
        _ => header.cut(room),
    };
    let header = match alarm {
        _ if header.width() <= room => header,
        None => within(header, room),
        Some(alarm) => {
            let alarm = Line::new().styled(Style::Bad, alarm);
            match room.checked_sub(alarm.width() + 3) {
                Some(room) if room > 0 => alarm.text(" · ").then(within(header, room)),
                _ => alarm.cut(room),
            }
        }
    };
    [header].into_iter().chain(rest).collect()
}

impl Card {
    fn header(&self) -> Line {
        Line::new()
            .styled(Style::Strong, self.chain.to_string())
            .text(" ")
    }

    /// Adds what fits, what does not, what is missing and what to do next.
    fn end(mut self, answer: &Answer) -> Vec<Line> {
        let widths = |lines: &[Line]| lines.iter().map(|it| it.width() + 1).sum::<usize>();
        let next = |lines: &[Line]| {
            let next = next(answer, &line::things(lines)).into_iter();
            let next = next.reduce(|line, more| line.text(" · ").then(more));
            next.map(|it| title("next").then(it))
        };
        let notes = answer.trust.notes.iter().map(|note| {
            let note: String = escaped(note).chars().take(NOTE).collect();
            title("note").styled(Style::Faint, note)
        });
        let mut notes: Vec<Line> = notes.collect();
        let last = std::mem::take(&mut self.left_out);
        let mut lines = std::mem::take(&mut self.page.lines);

        let whole = [&lines[..], &self.rows[..]].concat();
        let after = widths(&last) + widths(next(&whole).as_slice());
        let all = widths(&whole) + widths(&notes) + after;
        // What the line about the rest takes, with a count of rows and one of
        // lines that may still come to it.
        let more = [(9_999, self.what), (99, "line")];
        let counts = self.not_shown.iter().chain(&more);
        let counts = counts.map(|(count, what)| plural(*count as u64, what).len() + 2);
        // That says which lines come next, by their numbers.
        let least = LAST + self.first.map_or(0, |_| 50);
        let of_rest = match self.not_shown.is_empty() {
            true => least,
            false => least.max(least - ENDS.len() + counts.sum::<usize>()),
        };
        let count_of_rows = self.rows.len();
        let mut cut = 0;
        let mut is_cut = false;
        let mut has_next = true;
        // How many lines went that a card always has where there is room.
        let mut gone = 0;
        if let Some(cap) = self.cap.filter(|cap| all > *cap) {
            // What a card always has goes before its rows, and is cut only
            // where it takes all the room there is. The first line is whole
            // in any room: it says how far to trust the rest.
            let mut room = cap.saturating_sub(after + of_rest);
            // In a small room the next commands go first, then the last lines,
            // then the notes, and then those that are kept: each line has some
            // characters or is not there.
            let mut kept = std::mem::take(&mut self.kept);
            let fitted = |(at, line): (usize, Line)| {
                let short = kept.remove(&at);
                Fitted {
                    line,
                    is_kept: short.is_some(),
                    short: short.flatten(),
                }
            };
            let mut all: Vec<Fitted> = lines.into_iter().enumerate().map(fitted).collect();
            let mut asides: Vec<Fitted> = notes.into_iter().map(Fitted::from).collect();
            let least = |all: &[Fitted], asides: &[Fitted]| {
                let first = all.first().map_or(0, |it| it.line.width() + 1);
                let rest = all.iter().skip(1).chain(asides);
                first + rest.map(|it| it.least() + 1).sum::<usize>()
            };
            if least(&all, &asides) > room {
                has_next = false;
                room = cap.saturating_sub(widths(&last) + of_rest);
            }
            while least(&all, &asides) > room {
                let ordinary = all.iter().skip(1).rposition(|it| !it.is_kept);
                if let Some(at) = ordinary {
                    all.remove(at + 1);
                } else if asides.pop().is_none() {
                    if all.len() < 2 {
                        break;
                    }
                    all.pop();
                }
                gone += 1;
            }
            let count = all.len();
            all.append(&mut asides);
            if let Some((first, rest)) = all.split_first_mut() {
                is_cut = fit(rest, room.saturating_sub(first.line.width() + 1));
            }
            lines = all.into_iter().map(|it| it.line).collect();
            notes = lines.split_off(count);
            let mut page = Page::new(Some(room.saturating_sub(widths(&lines) + widths(&notes))));
            for row in std::mem::take(&mut self.rows) {
                // One that comes after a row that was cut would look like the
                // next one.
                if cut + gone > 0 || !page.offer(vec![row]) {
                    cut += 1;
                }
            }
            lines.append(&mut page.lines);
        } else {
            lines.append(&mut self.rows);
        }
        let next = next(&lines).filter(|_| has_next);
        let rerun = match self.first {
            Some(first) if cut > 0 => of_source::rest_of_file(first, count_of_rows - cut),
            _ => RERUN.into(),
        };
        let mut page = Page::new(None);
        for line in lines.into_iter().chain(notes).chain(next) {
            page.push(line);
        }
        match (gone, cut) {
            (0, 0) => {}
            (0, cut) => self.not_shown(cut, self.what),
            (gone, cut) => {
                if cut > 0 {
                    self.not_shown(cut, self.what);
                }
                self.not_shown(gone, "line");
            }
        }
        let not_shown = self.not_shown.iter();
        let mut left_out: Vec<String> = not_shown
            .map(|(count, what)| plural(*count as u64, what))
            .collect();
        if left_out.is_empty() && is_cut {
            left_out.push(ENDS.into());
        }
        let left_out = left_out.join(", ");
        if !left_out.is_empty() {
            let rest = format!("… not shown: {left_out} · {rerun}");
            page.push(Line::new().styled(Style::Faint, rest));
        }
        for line in last {
            page.push(line);
        }
        match self.cap {
            Some(cap) if widths(&page.lines) > cap => {
                smallest(page.lines, &left_out, self.alarm.as_deref(), answer, cap)
            }
            _ => page.lines,
        }
    }

    // --- A contract ---

    fn contract(&mut self, answer: &Answer, it: &ContractCard) {
        let chain = self.chain;
        let header = match &it.ens_name {
            Some(name) => self
                .header()
                .text(format!("{} ", label_of_name(name)))
                .account(chain, it.account.address, true),
            None => party(chain, self.header(), &it.account),
        };
        self.page.push(badge(header.text(place(answer.at)), answer));
        let line = title("code");
        self.page.push(match &it.proxy {
            None => line
                .text("its own · ")
                .then(code(&it.code))
                .text(" · no proxy"),
            Some(proxy) => behind(chain, line, proxy),
        });
        self.page.push(match &it.source {
            Some(it) => source(it),
            None => title("source").text("none: nobody has the source of this code"),
        });
        self.page
            .push(title("holds").text(native(chain, it.balance)));
        self.page.lines.extend(it.storage.map(storage));
        if let Some(recent) = &it.recent {
            self.page.push(self.recent(recent));
        }
        for (at, read) in it.reads.iter().enumerate() {
            let line = title(if at == 0 { "reads" } else { "" });
            let line = line.text(format!("{}() ", label(&read.function)));
            self.rows.push(values(chain, line, &read.outputs, " · "));
        }
        self.what = "read";
        if it.readable > it.reads.len() && self.cap.is_none() {
            self.rows.push(title("").text(format!(
                "{} of {} functions without arguments answered",
                it.reads.len(),
                it.readable
            )));
        }
    }

    // --- Its source ---

    fn source(&mut self, answer: &Answer, it: &SourceFound, form: Form<'_>) {
        let chain = self.chain;
        let header = party(chain, self.header(), &it.account);
        self.page.push(badge(header.text(place(answer.at)), answer));
        if let Some(proxy) = &it.proxy {
            self.page.push(behind(chain, title("code"), proxy));
        }
        self.page.push(source(&it.source));
        let part = Rows::of(&it.part, form, self.cap);
        for title in of_source::lines(part.titles) {
            self.page.push(title);
        }
        self.rows = of_source::lines(part.rows);
        self.what = part.what;
        self.first = part.first;
    }

    // --- A wallet ---

    fn wallet(&mut self, answer: &Answer, it: &WalletCard) {
        let chain = self.chain;
        // A name that the user wrote is theirs. One that the chain gave for
        // the address can be any text.
        let is_told = it.ens.as_ref().is_some_and(|it| it.resolver.is_none());
        let written = if is_told { quoted } else { label_of_name };
        let header = match &it.ens_name {
            Some(name) => self.header().text(format!("{} ", written(name))).account(
                chain,
                it.account.address,
                true,
            ),
            None => party(chain, self.header(), &it.account),
        };
        self.page.push(badge(header.text(place(answer.at)), answer));
        if let Some(ens) = &it.ens {
            self.page.push(self.ens(ens, it.ens_name.is_some()));
        }
        let line = title("account").text(format!("nonce {}", grouped(&it.nonce.to_string())));
        self.page.push(match &it.delegate {
            Some(to) => {
                let line = line.text(" · delegates to ");
                party(chain, line, to).text(" (EIP-7702)")
            }
            None => line.text(" · no code"),
        });
        self.page.lines.extend(it.storage.map(storage));
        let mut holds = title("holds").text(native(chain, it.balance));
        let mut left_out = 0;
        for token in &it.tokens {
            let more = money(chain, holds.clone().text(" · "), token, false);
            // A line of a terminal, and the rest with `--all`.
            if self.cap.is_some() && more.width() > 120 {
                left_out += 1;
            } else {
                holds = more;
            }
        }
        if left_out > 0 {
            holds = holds.text(format!(" · {left_out} more"));
        }
        self.page.push(holds);
        if it.checked > 0 {
            let silent = match it.silent {
                0 => String::new(),
                silent => format!(" · {silent} gave no answer"),
            };
            let recent = match it.checked_recent {
                0 => String::new(),
                recent => format!(" and {recent} that moved lately"),
            };
            self.page.push(title("tokens").text(format!(
                "{}{recent} were checked, and no other{silent}",
                plural(it.checked as u64, "known token")
            )));
        }
        if let Some(activity) = &it.activity {
            self.happened(activity);
        }
        if left_out > 0 {
            let cut = plural(left_out, "token");
            self.left_out
                .push(Line::new().styled(Style::Faint, format!("… not shown: {cut} · {RERUN}")));
        }
    }

    fn happened(&mut self, it: &ActivityCard) {
        let blocks = plural(it.blocks.count(), "block");
        let of_blocks = it.transactions.iter();
        let of_blocks = of_blocks
            .filter(|line| line.block >= it.blocks.from)
            .count();
        let before = it.transactions.len() - of_blocks;
        let mut line = title("recent").text(match (of_blocks, it.more) {
            (0, _) => format!("nothing in the last {blocks}"),
            (count, true) => format!("the newest {count} of the last {blocks}"),
            (count, false) => format!(
                "{} in the last {blocks}",
                plural(count as u64, "transaction")
            ),
        });
        if before > 0 {
            line = line.text(format!(" · {before} older of its own"));
        }
        self.page.push(match &it.older {
            None => line,
            Some(Older::NotKept) => {
                line.text(" · older ones need an archive node: give one with --rpc")
            }
            Some(Older::Failed(problem)) => {
                let problem: String = escaped(problem).chars().take(NOTE).collect();
                line.text(format!(" · older ones are not known: {problem}"))
            }
        });
        for one in &it.transactions {
            self.rows.push(self.activity(one));
        }
        self.what = "transaction";
    }

    fn ens(&self, it: &EnsCard, has_name: bool) -> Line {
        let line = title("name");
        let line = match it.resolver {
            Some(resolver) => line
                .text("resolver ")
                .account(self.chain, resolver, true)
                .text(" · "),
            None => line,
        };
        let line = match &it.gateways[..] {
            [] => line,
            hosts => {
                let hosts: Vec<String> = hosts.iter().map(|it| quoted(it)).collect();
                line.text(format!("asked {} · ", hosts.join(", ")))
            }
        };
        line.text(match (&it.primary, has_name && it.resolver.is_some()) {
            (Primary::Same, true) => "primary name matches".into(),
            (Primary::Same, false) => "its primary name".into(),
            (Primary::Other(name), _) => format!("its primary name is {}", quoted(name)),
            (Primary::NotSet, _) => "no primary name set".into(),
            (Primary::Unknown, _) => "its primary name got no answer".into(),
        })
    }

    // --- A block ---

    fn block(&mut self, answer: &Answer, it: &BlockCard, ago: Option<u64>) {
        let chain = self.chain;
        let number = answer.at.map(|at| at.number).unwrap_or_default();
        let hash = answer.at.map(|at| at.hash).unwrap_or_default();
        let mut header = self
            .header()
            .text(format!("block {}", grouped(&number.to_string())));
        if let Some(ago) = ago {
            header = header.text(format!(" · {} ago", duration(ago)));
        }
        self.page.push(is_final(badge(header, answer), answer.at));
        let line = title("hash").hash(hash).text(" · parent ");
        self.page.push(line.hash(it.parent));
        let used = it.gas_used.saturating_mul(100) / it.gas_limit.max(1);
        let mut txs = grouped(&it.transactions.to_string());
        let outcome = it.outcome.as_ref();
        let sent = outcome.and_then(|it| it.sent.as_ref());
        if let Some(reverted) = sent.map(|it| it.reverted).filter(|it| *it > 0) {
            txs += &format!(", {} reverted", grouped(&reverted.to_string()));
        }
        txs += &format!(
            " · gas {} of {} ({used}%)",
            gas(it.gas_used),
            gas(it.gas_limit)
        );
        if let Some(fee) = it.base_fee {
            txs += &format!(
                " · base fee {} gwei",
                amount(alloy_primitives::U512::from(fee), 9)
            );
        }
        self.page.push(title("txs").text(txs));
        // Only receipts say what came of the transactions.
        let Some(outcome) = outcome else { return };
        if let Some(sent) = sent {
            self.page.push(title("moved").text(format!(
                "{} sent by {} · {} of {}",
                native(chain, sent.sum),
                plural(sent.senders as u64, "transaction"),
                plural(sent.token_transfers as u64, "token transfer"),
                plural(sent.tokens as u64, "token")
            )));
        }
        let mut busiest = title("busiest");
        for (at, (contract, events)) in outcome.busiest.iter().enumerate() {
            if at > 0 {
                busiest = busiest.text(" · ");
            }
            busiest = party(chain, busiest, contract);
            busiest = busiest.text(format!(" {}", plural(*events as u64, "event")));
        }
        if !outcome.busiest.is_empty() {
            let more = outcome.emitters.saturating_sub(outcome.busiest.len());
            if more > 0 {
                busiest = busiest.text(format!(" · {} more", grouped(&more.to_string())));
            }
            self.page.push(busiest);
        }
    }

    // --- A transaction ---

    fn transaction(&mut self, answer: &Answer, it: &TransactionCard) {
        self.transaction_header(answer, it);
        let chain = self.chain;
        let mut from = party(chain, title("from"), &it.from).text(" → ");
        from = match (&it.to, &it.created) {
            (Some(to), _) => party(chain, from, to),
            (None, Some(made)) => party(chain, from.text("new contract "), made),
            (None, None) => from.text("a new contract"),
        };
        if let Some(runs) = &it.delegate {
            from = party(chain, from.text(" · runs "), runs).text(" (EIP-7702)");
        }
        if !it.value.is_zero() {
            from = from.text(format!(" · sends {}", native(chain, it.value)));
        }
        self.page.push(from);
        let signed = match self.cap {
            Some(_) => it.authorizations.len().min(SIGNED),
            None => it.authorizations.len(),
        };
        if signed < it.authorizations.len() {
            self.not_shown(it.authorizations.len() - signed, "authorization");
        }
        for (at, one) in it.authorizations[..signed].iter().enumerate() {
            let line = title(if at == 0 { "signed" } else { "" });
            self.page.push(authorized(chain, line, one));
        }
        if let Some(call) = &it.call {
            self.page.push(self.function(title("call"), call, 300));
        }
        if let Some(replay) = &it.replay {
            self.page.push(self.replay(replay));
        }
        let mut paid = Vec::new();
        if let Some(wei) = it.paid {
            paid.push(native(chain, wei));
        }
        let limit = grouped(&it.gas_limit.to_string());
        paid.push(match it.gas_used {
            Some(used) => format!("gas {} of {limit}", grouped(&used.to_string())),
            None => format!("gas up to {limit}"),
        });
        self.page.push(title("paid").text(paid.join(" · ")));
        if !it.events.is_empty() {
            self.page.push(title("events").text(counted(&it.events)));
        }
        for (at, moved) in it.moved.iter().enumerate() {
            let line = title(if at == 0 { "moved" } else { "" });
            let mut line = party(chain, line, &moved.account).text("  ");
            for (at, sum) in moved.net.iter().enumerate() {
                if at > 0 {
                    line = line.text("  ");
                }
                line = money(chain, line, sum, true);
            }
            self.rows.push(line);
        }
        self.what = "account";
        if self.cap.is_none() {
            self.rows
                .extend(it.events.iter().map(|it| heard::whole_event(chain, it)));
        }
    }

    /// The first line of a transaction.
    fn transaction_header(&mut self, answer: &Answer, it: &TransactionCard) {
        let chain = self.chain;
        let mut header = self.header().tx(chain, it.hash);
        header = match (answer.at, it.index) {
            (Some(at), Some(index)) => header.text(format!(
                " · block {} index {index}",
                grouped(&at.number.to_string())
            )),
            // The transaction itself says so, and no receipt that is missing.
            _ => header.text(" · in no block yet"),
        };
        header = match it.succeeded {
            Some(true) => header.text(" · succeeded"),
            Some(false) => header.styled(Style::Bad, " · reverted"),
            None if it.lacks_receipt => header.text(" · its receipt is not on this node"),
            None if answer.at.is_some() => header.text(" · nobody says whether it succeeded"),
            None => header,
        };
        self.page.push(is_final(badge(header, answer), answer.at));
    }

    // --- Calls ---

    fn calls(&mut self, answer: &Answer, calls: &[Called], round_trips: Option<usize>) {
        if let [one] = calls {
            return self.one_call(answer, one);
        }
        let header = self.header().text(format!(
            "{}{}",
            plural(calls.len() as u64, "call"),
            place(answer.at)
        ));
        let mut header = badge(header, answer);
        if let Some(trips) = round_trips {
            header = header.text(format!(" · {}", plural(trips as u64, "round trip")));
        }
        self.page.push(header);
        let told_apart = told_apart(calls);
        for (at, (call, arguments)) in calls.iter().zip(told_apart).enumerate() {
            let line = match view_of(call) {
                Some(view) => Line::new().handle(view).text(" "),
                None => Line::from(format!("#{} ", at + 1)),
            };
            let line = match &call.contract {
                // A name says nothing of which contract that is, so the
                // address stands beside it.
                Some(it) => {
                    let line = match &it.name {
                        Some(name) => {
                            line.text(format!("{} ", named(&name.text, Some(name.origin))))
                        }
                        None => line,
                    };
                    line.account(self.chain, it.address, false).text(" ")
                }
                None => line,
            };
            let line = match &call.view {
                Some(view) => {
                    let line = line.text(format!("{}(", label(&view.function.name)));
                    line.then(arguments).text(")  ")
                }
                None => line,
            };
            self.rows.push(self.returned(line, &call.returned));
        }
        self.what = "call";
    }

    fn one_call(&mut self, answer: &Answer, call: &Called) {
        let chain = self.chain;
        let header = match &call.contract {
            Some(it) => party(chain, self.header(), it),
            None => self.header(),
        };
        self.page.push(badge(header.text(place(answer.at)), answer));
        if let Some(view) = &call.view {
            let args = view.args().unwrap_or_default();
            let args = args.iter().map(|it| output(it, Room::Ends)).collect();
            let line = Line::from(format!("{}(", label(&view.function.name)));
            let mut line = line.then(joined(args, ", ")).text(")");
            line = match (view_of(call), call.from) {
                (Some(view), _) => line.handle(view),
                (None, Some(from)) => line.text(" from ").account(chain, from, true),
                (None, None) => line,
            };
            self.page.push(line);
        }
        match &call.returned {
            Returned::Values(all) => {
                self.what = "output";
                let name = |at: usize, it: &Shown| match (it.name.as_str(), all.len()) {
                    ("", 1) => String::new(),
                    ("", _) => format!("{at}  "),
                    (name, _) => format!("{}  ", label(name)),
                };
                let names: Vec<String> = all
                    .iter()
                    .enumerate()
                    .map(|(at, it)| name(at, it))
                    .collect();
                let widths = names.iter().map(|it| it.chars().count());
                let widest = widths.filter(|it| *it <= NAMES).max().unwrap_or_default();
                for (name, it) in names.iter().zip(all) {
                    let line = Line::from(format!("  {name:<widest$}"));
                    self.rows.push(value(chain, line, it, Room::Whole));
                }
            }
            returned => {
                let line = self.returned(Line::from("  "), returned);
                self.page.push(line);
            }
        }
    }

    fn returned(&self, line: Line, returned: &Returned) -> Line {
        match returned {
            Returned::Values(all) => values(self.chain, line, all, " · "),
            Returned::Bytes(bytes) if bytes.is_empty() => line.text("returned nothing"),
            Returned::Bytes(bytes) => line.text("returned ").then(hex(bytes)).text(format!(
                " ({}), and no types say what that is",
                plural(bytes.len() as u64, "byte")
            )),
            Returned::Reverted { data, error } => {
                let line = line.styled(Style::Warn, "reverted ");
                match error {
                    Some(error) => self.error(line, error),
                    None if data.is_empty() => line.text("with no reason"),
                    None => line.text("with ").then(hex(data)),
                }
            }
            Returned::Failed(wrong) => {
                let problem: String = escaped(&wrong.problem).chars().take(NOTE).collect();
                line.styled(Style::Bad, "no answer: ").text(problem)
            }
        }
    }

    fn error(&self, line: Line, error: &DecodedError) -> Line {
        match (error.name.as_str(), &error.arguments[..], error.origin) {
            ("Error", [reason], None) => match &reason.value {
                Value::String(text) => line.text(quoted(text)),
                _ => line,
            },
            ("Panic", [code], None) => match &code.value {
                Value::Uint(code) => line.text(match panic_words(*code) {
                    Some(words) => format!("Panic({code:#x}): {words}"),
                    None => format!("Panic({code:#x})"),
                }),
                _ => line,
            },
            (name, all, origin) => {
                let line = line.text(format!("{}(", named(name, origin)));
                values(self.chain, line, all, ", ").text(")")
            }
        }
    }
}

/// A wallet that a transaction gives the code of a contract, by what the wallet
/// signed.
fn authorized(chain: ChainId, line: Line, it: &Authorized) -> Line {
    let line = match &it.authority {
        Some(wallet) => party(chain, line, wallet),
        None => line.styled(Style::Warn, "nobody: the signature is of no key"),
    };
    let line = match &it.delegate {
        Some(code) => party(chain, line.text(" → "), code),
        None => line.text(" → no code"),
    };
    let on = match it.chain {
        None => "every chain".into(),
        Some(on) => format!("chain {on}"),
    };
    let nonce = grouped(&it.nonce.to_string());
    line.text(format!(" · {on} · nonce {nonce} (EIP-7702)"))
}

/// Whose code a contract runs in place of its own.
fn behind(chain: ChainId, line: Line, proxy: &ProxyCard) -> Line {
    let line = line.text(format!("{} proxy → ", proxy.pattern.name()));
    match (&proxy.implementation, &proxy.beacon) {
        (Some(to), _) => {
            let line = party(chain, line, to);
            match &proxy.code {
                Some(behind) => line.text(" · ").then(code(behind)),
                None => line.text(" · no code there"),
            }
        }
        (None, Some(beacon)) => {
            let line = party(chain, line.text("unresolved: the beacon "), beacon);
            line.text(" names no code")
        }
        (None, None) => line.text("unresolved"),
    }
}

fn source(it: &SourceCard) -> Line {
    let mut parts = vec![label(&it.name), source_words(it.origin).into()];
    if !it.compiler.is_empty() {
        parts.push(compiler(&it.compiler));
    }
    if it.files > 0 {
        parts.push(plural(it.files as u64, "file"));
    }
    title("source").text(parts.join(" · "))
}

fn source_words(origin: NameOrigin) -> &'static str {
    match origin {
        NameOrigin::Exact => "exact match",
        NameOrigin::PartialAbi => "partial match",
        NameOrigin::LocalAbi => "built on this machine",
        NameOrigin::GivenAbi => "given with --abi",
        NameOrigin::FourByte => "from a signature database",
        NameOrigin::Label => "from a label",
    }
}

/// A repository says which compiler it was, as text. Only a version is printed
/// without quotes, and the commit after it is left out.
fn compiler(text: &str) -> String {
    let names = ["solc ", "Solidity "];
    let version = names.iter().find_map(|it| text.strip_prefix(it));
    let version = version.unwrap_or(text);
    let version = version.split('+').next().unwrap_or(version);
    let is_version = !version.is_empty()
        && version.len() <= 12
        && version.chars().all(|it| it.is_ascii_digit() || it == '.');
    match is_version {
        true => format!("solc {version}"),
        false => format!("compiler {}", label_of_name(text)),
    }
}

/// How many events there are of each name, the most frequent first.
fn counted<'e>(events: impl IntoIterator<Item = &'e DecodedEvent>) -> String {
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    let mut unknown = 0;
    for it in events {
        match &it.name {
            Some(name) => *kinds.entry(named(name, it.origin)).or_default() += 1,
            None => unknown += 1,
        }
    }
    let mut kinds: Vec<(String, usize)> = kinds.into_iter().collect();
    kinds.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    let more: usize = kinds.iter().skip(KINDS).map(|(_, count)| count).sum();
    let mut parts: Vec<String> = kinds
        .into_iter()
        .take(KINDS)
        .map(|(name, count)| format!("{count} {name}"))
        .collect();
    if more > 0 {
        parts.push(format!("{more} of other kinds"));
    }
    if unknown > 0 {
        parts.push(format!("{unknown} that nobody knows"));
    }
    parts.join(" · ")
}

fn event(chain: ChainId, it: &DecodedEvent) -> Line {
    let line = Line::from(format!("  log {}  ", it.index));
    let line = party(chain, line, &it.emitter).text("  ");
    match (&it.name, &it.fields) {
        (Some(name), Some(fields)) => {
            let line = line.text(format!("{}(", named(name, it.origin)));
            values(chain, line, fields, ", ").text(")")
        }
        (Some(name), None) => line.text(format!("{}(…)", named(name, it.origin))),
        (None, _) => match it.topics.first() {
            Some(topic) => line.text("topic ").hash(*topic),
            None => line.text(format!("no topic, {} bytes", it.data.len())),
        },
    }
}

/// The arguments of a call with the fields of its tuples among them.
fn leaves(view: &ViewCall) -> Vec<Line> {
    fn add(it: &Output, all: &mut Vec<Line>) {
        match &it.value {
            Value::Tuple(fields) => fields.iter().for_each(|it| add(it, all)),
            _ => all.push(output(it, Room::Ends)),
        }
    }
    let mut all = Vec::new();
    for it in view.args().unwrap_or_default() {
        add(&it, &mut all);
    }
    all
}

/// The arguments of each call. Of several calls of one function only those are
/// given that are not the same in all of them.
fn told_apart(calls: &[Called]) -> Vec<Line> {
    let signature = |it: &Called| {
        let function = &it.view.as_ref()?.function;
        Some((function.name.clone(), function.selector()))
    };
    let all: Vec<_> = calls
        .iter()
        .map(|it| {
            (
                signature(it),
                it.view.as_ref().map(leaves).unwrap_or_default(),
            )
        })
        .collect();
    all.iter()
        .map(|(function, mine)| {
            let others: Vec<&Vec<Line>> = all
                .iter()
                .filter(|it| it.0 == *function && it.1.len() == mine.len())
                .map(|it| &it.1)
                .collect();
            let differs = |at: usize| others.iter().any(|it| it[at] != mine[at]);
            let is_alone = others.len() == 1;
            let mut shown = Line::new();
            let mut left_out = false;
            for (at, it) in mine.iter().enumerate() {
                if !is_alone && !differs(at) || shown.width() + it.width() > ARGUMENTS {
                    left_out = true;
                    continue;
                }
                if shown.width() > 0 {
                    shown = shown.text(", ");
                }
                shown = shown.then(it.clone());
            }
            match (left_out, shown.width()) {
                (true, 0) => "…".into(),
                (true, _) => shown.text(", …"),
                _ => shown,
            }
        })
        .collect()
}
