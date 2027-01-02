//! The cards of what contracts emitted: `logs`, `tail`, `diff` and one event.

use ethm_providers::ChainId;
use ethm_query::{
    ActivityLine, Answer, BlockLine, Blocks, DecodedEvent, DiffCard, Flow, Followed, Found, Group,
    GroupKey, Kind, LogsCard, MOST_EVENTS, Money, NetLine, Reading, Recent, Shown, Subject,
    TailBlock, TailCard, TailTransaction, Tailed,
};

use super::{Card, KINDS, LAST, code, duration, event, title};
use crate::{
    line::{Line, Style},
    text::{self, plural},
    told::{
        Writes, Written, amount, count, item, money, named, native, of_token, pair, party, plain,
        price, rate, symbol, value, values,
    },
    words::{Room, escaped, grouped, label, label_of_name},
};
use ethm_query::proven::Thing;

/// The room that the lines after the rows take: what to do next, and what was
/// left out.
const AFTER: usize = LAST + 130;
/// How much a `tail` says of each block, the most first: how many of its
/// transactions, and how many kinds of events and calls.
const EACH: [Detail; 5] = [
    Detail::of(3, 3),
    Detail::of(1, 3),
    Detail::of(0, 3),
    Detail::of(0, 2),
    Detail::of(0, 1),
];
/// The most targets that a first line names.
const TARGETS: usize = 3;
/// The most tokens of what one transaction moved.
const SUMS: usize = 4;
/// The most values of a View that are printed on one line.
const VALUES: usize = 2;
/// The most blocks that a line of writes has, and the most places with a name.
const WRITTEN: usize = 4;
/// The most fields of an event that are all printed among others.
const FIELDS: usize = 4;

#[derive(Clone, Copy)]
struct Detail {
    transactions: usize,
    kinds: usize,
    /// How many tokens of what an account gained and lost.
    sums: usize,
    /// Whether a View that moved has the value before too. The block before it
    /// says that as well.
    has_before: bool,
}

impl Detail {
    const ALL: Self = Self {
        transactions: usize::MAX,
        kinds: usize::MAX,
        sums: usize::MAX,
        has_before: true,
    };

    const fn of(transactions: usize, kinds: usize) -> Self {
        Self {
            transactions,
            kinds,
            sums: kinds,
            has_before: transactions > 0,
        }
    }
}

/// The characters of lines.
fn width(lines: &[Line]) -> usize {
    lines.iter().map(|it| it.width() + 1).sum()
}

fn number(it: u64) -> String {
    grouped(&it.to_string())
}

/// Blocks with the time they took.
pub(super) fn span(it: &Blocks) -> String {
    let blocks = match it.from == it.to {
        true => format!("block {}", number(it.to)),
        false => format!("blocks {}..{}", number(it.from), number(it.to)),
    };
    match it.seconds.filter(|it| *it > 0) {
        Some(seconds) => format!("{blocks} ({})", duration(seconds)),
        None => blocks,
    }
}

fn kind(it: &Kind) -> String {
    match &it.name {
        Some(name) => named(name, it.origin),
        None => "that nobody knows".into(),
    }
}

/// How many there are of each kind.
pub(super) fn kinds(all: &[(Kind, usize)], most: usize) -> String {
    let mut parts: Vec<String> = all
        .iter()
        .take(most)
        .map(|(it, count)| format!("{} {}", grouped(&count.to_string()), kind(it)))
        .collect();
    let more: usize = all.iter().skip(most).map(|(_, count)| count).sum();
    if more > 0 {
        parts.push(format!("{} of other kinds", grouped(&more.to_string())));
    }
    parts.join(" · ")
}

/// Values that are not the same, before and after. Those that mean an amount
/// or a price come first: `slot0` has seven, and one of them is the price.
pub(super) fn moved(
    chain: ChainId,
    line: Line,
    before: &[Shown],
    after: &[Shown],
    most: usize,
) -> Line {
    let both = before.iter().zip(after);
    let mut both: Vec<_> = both
        .filter(|(one, other)| one.value != other.value)
        .collect();
    both.sort_by_key(|(_, it)| !means_much(it));
    let mut line = line;
    for (at, (one, other)) in both.iter().take(most).enumerate() {
        if at > 0 {
            line = line.text(" · ");
        }
        if !other.name.is_empty() && after.len() > 1 {
            line = line.text(format!("{} ", label(&other.name)));
        }
        line = match of_one_unit(chain, one, other) {
            Some(both) => line.then(both),
            None => {
                // Two long numbers can be the same where they are cut.
                let text = |it: &Shown| plain(&it.value, Room::Ends).plain();
                let room = match text(one) == text(other) {
                    true => Room::Whole,
                    false => Room::Ends,
                };
                let line = value(chain, line, one, room).text(" → ");
                value(chain, line, other, room)
            }
        };
    }
    match both.len().saturating_sub(most) {
        0 if both.is_empty() && before.len() != after.len() => {
            line.text("returned nothing at one end")
        }
        0 => line,
        more => line.text(format!(" · {more} more")),
    }
}

/// Only what a View returns now, by the value that means the most.
fn now<'s>(chain: ChainId, line: Line, changed: impl Iterator<Item = &'s Shown>) -> Line {
    let first = changed.min_by_key(|it| !means_much(it));
    match first {
        Some(it) => match &it.reading {
            Some(Reading::Price(of)) => line.then(price(chain, of)),
            _ => value(chain, line, it, Room::Ends),
        },
        None => line.text("nothing"),
    }
}

fn means_much(it: &Shown) -> bool {
    matches!(it.reading, Some(Reading::Amount(_) | Reading::Price(_)))
}

/// Two amounts of one token, or two prices of one pair, with their unit once.
/// None when that is not what they are, or when what differs is in the digits
/// that a price goes without.
fn of_one_unit(chain: ChainId, one: &Shown, other: &Shown) -> Option<Line> {
    let both = |one: String, other: String| Line::from(format!("{one} → {other} "));
    match (one.reading.as_ref()?, other.reading.as_ref()?) {
        (Reading::Amount(one), Reading::Amount(other)) if one.token == other.token => {
            let unit = symbol(chain, &one.token);
            let [before, after] = [one, other].map(count);
            Some(match before == after {
                false => both(before, after).then(unit),
                true => both(one.scaled(), other.scaled()).then(unit),
            })
        }
        (Reading::Price(one), Reading::Price(other))
            if (&one.of, &one.per) == (&other.of, &other.per) =>
        {
            let [before, after] = [one, other].map(rate);
            (before != after).then(|| both(before, after).then(pair(chain, one)))
        }
        _ => None,
    }
}

/// The fields of an event that are amounts or prices, and how many others there
/// are. An event with a few fields has all of them.
fn telling(chain: ChainId, line: Line, fields: &[Shown]) -> Line {
    let much: Vec<&Shown> = fields.iter().filter(|it| means_much(it)).collect();
    if fields.len() <= FIELDS || much.is_empty() {
        return values(chain, line, fields, ", ");
    }
    let mut line = line;
    for it in &much {
        line = line.text(format!("{} ", label(&it.name)));
        line = match &it.reading {
            Some(Reading::Price(of)) => line.then(price(chain, of)),
            _ => value(chain, line, it, Room::Ends),
        }
        .text(", ");
    }
    line.text(plural((fields.len() - much.len()) as u64, "more field"))
}

/// An event without the contract that emitted it.
fn said(chain: ChainId, line: Line, it: &DecodedEvent, with_name: bool, room: Room) -> Line {
    let name = it.name.as_ref().map(|name| named(name, it.origin));
    match (&name, &it.fields) {
        (Some(name), Some(fields)) => {
            let line = if with_name {
                line.text(format!("{name} "))
            } else {
                line
            };
            match room {
                Room::Ends => telling(chain, line, fields),
                Room::Whole => values(chain, line, fields, ", "),
            }
        }
        (Some(name), None) => line.text(format!("{name}, and its fields cannot be read")),
        (None, _) => match it.topics.first() {
            Some(topic) => line.text("topic ").hash(*topic),
            None => line.text(format!("no topic, {} bytes", it.data.len())),
        },
    }
}

fn handle_of(it: &DecodedEvent) -> Thing {
    Thing::Event {
        block: it.block_hash,
        transaction: it.transaction,
        index: it.index,
    }
}

/// The amount without what it is of, for a card that says that once.
fn bare(it: &Money) -> Line {
    match it {
        Money::Amount(it) => {
            let sign = if it.negative { "-" } else { "+" };
            format!("{sign}{}", amount(it.raw, it.token.decimals)).into()
        }
        Money::Raw { raw, negative, .. } => {
            let sign = if *negative { "-" } else { "+" };
            format!("{sign}{}", grouped(&raw.to_string())).into()
        }
        Money::Item { id, negative, .. } => {
            let sign = if *negative { "-" } else { "+" };
            Line::from(format!("{sign}#")).then(item(*id))
        }
    }
}

impl Card {
    fn targets(&self, all: &[Subject]) -> Line {
        let mut line = self.header();
        if all.is_empty() {
            return line.text("every contract");
        }
        for (at, it) in all.iter().take(TARGETS).enumerate() {
            if at > 0 {
                line = line.text(", ");
            }
            line = match &it.ens_name {
                Some(name) => line.text(format!("{} ", label_of_name(name))).account(
                    self.chain,
                    it.account.address,
                    true,
                ),
                None => party(self.chain, line, &it.account),
            };
        }
        match all.len().saturating_sub(TARGETS) {
            0 => line,
            more => line.text(format!(" and {more} more")),
        }
    }

    /// Notes what is not printed. The last line says it.
    pub(super) fn not_shown(&mut self, count: usize, what: &'static str) {
        match self.not_shown.iter_mut().find(|it| it.1 == what) {
            Some((all, _)) => *all += count,
            None => self.not_shown.push((count, what)),
        }
    }

    /// The room of one event among others.
    fn each(&self) -> Room {
        match self.cap {
            None => Room::Whole,
            Some(_) => Room::Ends,
        }
    }

    /// The characters that rows can have, when there is a limit.
    fn room(&self, answer: &Answer) -> Option<usize> {
        let notes: usize = answer
            .trust
            .notes
            .iter()
            .map(|it| it.len().min(160) + 10)
            .sum();
        let left = self.page.room?;
        Some(left.saturating_sub(AFTER + notes))
    }

    // --- logs ---

    pub(super) fn logs(&mut self, answer: &Answer, it: &LogsCard) {
        let mut header = self.targets(&it.targets);
        if let Some(event) = &it.event {
            header = header.text(format!(" · {}", label(event)));
        }
        let header = header.text(format!(" · {}", span(&it.blocks)));
        self.page.push(super::badge(header, answer));
        let mut found = format!(
            "{} in {}",
            plural(it.count as u64, "event"),
            plural(it.transactions as u64, "transaction")
        );
        if it.event.is_none() && !it.kinds.is_empty() {
            found += &format!(" · {}", kinds(&it.kinds, KINDS));
        }
        match &it.found {
            _ if it.count == 0 => self.page.push(found),
            Found::Events(events) => {
                self.page.push(found);
                // A line of addresses and handles is more tokens than other
                // text of its length.
                self.cap = self.cap.map(|cap| cap - cap / 7);
                self.events(it, events);
            }
            Found::Groups {
                fields,
                groups,
                total,
            } => {
                let of: Vec<String> = fields.iter().map(|it| label(it)).collect();
                self.page.push(format!(
                    "{found} · {} by {}",
                    plural(*total as u64, "group"),
                    of.join(", ")
                ));
                for group in groups {
                    self.rows.push(self.group(group));
                }
                self.what = "group";
                if *total > groups.len() {
                    self.not_shown(total - groups.len(), "group");
                }
            }
            Found::Net { flows, tokens } => {
                self.page.push(found);
                let room = self.room(answer);
                for (at, flow) in flows.iter().enumerate() {
                    // What one token does not take is there for those after.
                    let left = room.map(|room| room.saturating_sub(width(&self.rows)));
                    self.flow(flow, left.map(|it| it / (flows.len() - at)), at > 0);
                }
                if *tokens > flows.len() {
                    self.not_shown(tokens - flows.len(), "token");
                }
            }
        }
        if let Some(asked) = it.blocks.asked {
            let blocks = format!("{}..{}", number(asked), number(it.blocks.from - 1));
            let most = grouped(&MOST_EVENTS.to_string());
            let line = Line::new().styled(
                Style::Warn,
                match &it.stopped {
                    None => format!("!! cut at {most} events: blocks {blocks} were not read"),
                    Some(why) => format!("!! blocks {blocks} were not read: {}", escaped(why)),
                },
            );
            self.left_out.push(line);
            if it.stopped.is_some() {
                let wider = match it.targets.is_empty() {
                    true => {
                        "a contract before the event lets a node read far more blocks, and --timeout gives it longer"
                    }
                    false => "--timeout gives the node longer, and --rpc names another",
                };
                self.left_out
                    .push(title("hint").styled(Style::Faint, wider));
            }
        }
    }

    fn events(&mut self, it: &LogsCard, events: &[DecodedEvent]) {
        for event in events {
            let line = Line::new()
                .handle(handle_of(event))
                .text(format!(" block {}  ", number(event.block)));
            let line = match it.targets.len() == 1 {
                true => line,
                false => party(self.chain, line, &event.emitter).text("  "),
            };
            let line = said(self.chain, line, event, it.event.is_none(), self.each());
            self.rows.push(
                line.text(" ·")
                    .either("", format!(" {}", event.transaction))
                    .handle_again(Thing::Transaction(event.transaction)),
            );
        }
        self.what = "event";
        if it.count > events.len() {
            self.not_shown(it.count - events.len(), "event");
        }
    }

    fn group(&self, it: &Group) -> Line {
        let mut line = Line::from(format!("  {:>5}  ", grouped(&it.count.to_string())));
        for (at, key) in it.key.iter().enumerate() {
            if at > 0 {
                line = line.text(" · ");
            }
            line = match key {
                GroupKey::Field(it) => value(self.chain, line, it, Room::Ends),
                GroupKey::Contract(it) => party(self.chain, line, it),
                GroupKey::Transaction { hash, block } => line
                    .text(format!("block {} ", number(*block)))
                    .tx(self.chain, *hash),
                GroupKey::Block(block) => line.text(format!("block {}", number(*block))),
                GroupKey::Event(it) => line.text(kind(it)),
            };
        }
        for (field, sum) in &it.sums {
            line = line.text(format!("  {} ", label(field)));
            line = line.then(of_token(self.chain, sum));
        }
        line
    }

    fn flow(&mut self, it: &Flow, room: Option<usize>, is_after: bool) {
        let head = |shown: usize| {
            let line = Line::from("net of ");
            let line = party(self.chain, line, &it.token);
            line.text(format!(
                " · {} moved by {}{}",
                plural(it.accounts as u64, "account"),
                plural(it.events as u64, "event"),
                match it.gained.len().max(it.lost.len()).min(shown) {
                    0 => String::new(),
                    1 => " · the largest each way".into(),
                    shown => format!(" · the {shown} largest each way"),
                }
            ))
        };
        let line = |it: &NetLine| {
            let line = Line::from("  ").then(bare(&it.net)).text("  ");
            let line = party(self.chain, line, &it.account);
            let line = match it.net == it.largest {
                true => line.text(" · in"),
                false => line.text(" · largest ").then(bare(&it.largest)),
            };
            line.either("", format!(" · {}", it.by))
                .handle_again(Thing::Transaction(it.by))
        };
        let rows = |shown: usize| -> Vec<Line> {
            let lines = it
                .gained
                .iter()
                .take(shown)
                .chain(it.lost.iter().take(shown));
            std::iter::once(head(shown))
                .chain(lines.map(line))
                .collect()
        };
        let all = it.gained.len().max(it.lost.len());
        // Both ways are shown, however little room there is.
        let least = usize::from(!is_after).min(all);
        let fits = |shown: &usize| room.is_none_or(|room| width(&rows(*shown)) <= room);
        let shown = (least..=all).rev().find(fits);
        let Some(shown) = shown.or((!is_after).then_some(least)) else {
            self.not_shown(1, "token");
            return;
        };
        self.rows.extend(rows(shown));
        self.what = "line";
        let printed = it.gained.len().min(shown) + it.lost.len().min(shown);
        if it.accounts > printed {
            self.not_shown(it.accounts - printed, "account");
        }
    }

    // --- tail ---

    pub(super) fn tail(&mut self, answer: &Answer, it: &TailCard, writes: Vec<Line>) {
        let header = self.targets(&it.targets);
        if it.blocks.count() == 0 {
            let header = header.text(format!(" · no new block since {}", number(it.last.number)));
            return self.page.push(super::badge(header, answer));
        }
        let header = header.text(format!(" · {}", span(&it.blocks)));
        self.page.push(super::badge(header, answer));
        for followed in &it.followed {
            self.page.push(self.followed(followed));
        }
        for line in writes {
            self.page.push(line);
        }
        match &it.found {
            Tailed::Blocks(blocks) => {
                let rows = blocks.iter().map(|it| vec![self.block_line(it)]);
                let rows = rows.collect();
                self.newest(rows, self.room(answer));
            }
            Tailed::Targets(blocks) => {
                let room = self.room(answer);
                let mut rows: Vec<Vec<Line>> = Vec::new();
                for each in EACH {
                    let each = match room {
                        None => Detail::ALL,
                        Some(_) => each,
                    };
                    let lines = blocks.iter().map(|block| self.tail_block(it, block, each));
                    rows = lines.collect();
                    if room
                        .is_none_or(|room| rows.iter().map(|it| width(it)).sum::<usize>() <= room)
                    {
                        break;
                    }
                }
                self.newest(rows, room);
                self.what = "line";
                let empty = it.blocks.count().saturating_sub(blocks.len() as u64);
                if empty > 0 {
                    self.rows
                        .push(format!("{} with no events or calls", plural(empty, "block")).into());
                }
            }
        }
    }

    /// Adds the rows of blocks, the oldest first. Those of the newest are what
    /// somebody follows a chain for, so the oldest go when there is no room.
    fn newest(&mut self, blocks: Vec<Vec<Line>>, room: Option<usize>) {
        let mut left = room;
        let has_room = |block: &&Vec<Line>| match &mut left {
            None => true,
            Some(left) => {
                let fits = left.checked_sub(width(block));
                *left = fits.unwrap_or_default();
                fits.is_some()
            }
        };
        let shown = blocks.iter().rev().take_while(has_room).count();
        // There is always one, which is cut when it has to be.
        let older = blocks.len() - shown.max(1).min(blocks.len());
        if older > 0 {
            self.not_shown(older, "earlier block");
        }
        self.rows.extend(blocks.into_iter().skip(older).flatten());
        self.what = "block";
    }

    fn followed(&self, it: &Followed) -> Line {
        let line = title("followed").text(format!("{}()", label(&it.view.call.function.name)));
        let line = line
            .handle(Thing::View(Box::new(it.view.clone())))
            .text("  ");
        if it
            .before
            .iter()
            .map(|it| &it.value)
            .eq(it.after.iter().map(|it| &it.value))
        {
            let first = &it.after[..it.after.len().min(VALUES)];
            return values(self.chain, line, first, " · ").text(" · did not move");
        }
        moved(self.chain, line, &it.before, &it.after, 1)
    }

    fn block_line(&self, it: &BlockLine) -> Line {
        let mut line = Line::from(format!(
            "block {}  {}",
            number(it.number),
            plural(it.block.transactions as u64, "tx")
        ));
        let Some(outcome) = &it.block.outcome else {
            return line;
        };
        if let Some(sent) = &outcome.sent {
            if sent.reverted > 0 {
                line = line.text(format!(", {} reverted", sent.reverted));
            }
            line = line.text(format!(" · {} sent", native(self.chain, sent.sum)));
        }
        for (at, (contract, events)) in outcome.busiest.iter().take(2).enumerate() {
            line = line.text(if at == 0 { " · busiest " } else { ", " });
            line = party(self.chain, line, contract).text(format!(" {events}"));
        }
        line
    }

    fn tail_block(&self, card: &TailCard, it: &TailBlock, each: Detail) -> Vec<Line> {
        let mut line = Line::from(format!("block {}  ", number(it.number)));
        let mut parts = Vec::new();
        if !it.kinds.is_empty() {
            parts.push(Line::from(kinds(&it.kinds, each.kinds)));
        }
        if !it.calls.is_empty() {
            let count: usize = it.calls.iter().map(|(_, count)| count).sum();
            let has_kinds = each.kinds > 1 && (each.transactions == 0 || count > 1);
            parts.push(match has_kinds {
                true => Line::from(format!(
                    "{}: {}",
                    plural(count as u64, "call"),
                    kinds(&it.calls, each.kinds).replace(" · ", ", ")
                )),
                false => Line::from(plural(count as u64, "call")),
            });
        }
        for sums in &it.net {
            let line = match card.targets.len() {
                1 => Line::from("net "),
                _ => party(self.chain, Line::from("net of "), &sums.account).text(" "),
            };
            parts.push(self.sums(line, &sums.net, each.sums));
        }
        for it in &it.moves {
            if let Some(followed) = card.followed.get(it.view) {
                let view = Thing::View(Box::new(followed.view.clone()));
                let line = Line::new().again(view).text(" ");
                let after = it.after.iter().zip(&it.before);
                let after = after.filter(|(one, other)| one.value != other.value);
                parts.push(match each.has_before {
                    true => moved(self.chain, line, &it.before, &it.after, 1),
                    false => now(self.chain, line.text("→ "), after.map(|it| it.0)),
                });
            }
        }
        for (at, part) in parts.into_iter().enumerate() {
            if at > 0 {
                line = line.text(" · ");
            }
            line = line.then(part);
        }
        let shown = it.transactions.iter().take(each.transactions);
        let mut lines = vec![line];
        lines.extend(shown.map(|it| self.tail_transaction(card, it)));
        let more = it.transactions.len().saturating_sub(each.transactions);
        if more > 0 && each.transactions > 0 {
            lines.push(format!("  … {more} more").into());
        }
        lines
    }

    fn sums(&self, line: Line, all: &[Money], most: usize) -> Line {
        let mut line = line;
        for (at, sum) in all.iter().take(most).enumerate() {
            if at > 0 {
                line = line.text(" ");
            }
            line = money(self.chain, line, sum, true);
        }
        match all.len().saturating_sub(most) {
            0 => line,
            more => line.text(format!(" and {}", plural(more as u64, "token"))),
        }
    }

    fn tail_transaction(&self, card: &TailCard, it: &TailTransaction) -> Line {
        let mut line = Line::from(" ")
            .handle(Thing::Transaction(it.hash))
            .either("  ", format!("  {}  ", it.hash));
        if it.succeeded == Some(false) {
            line = line.styled(Style::Bad, "reverted ");
        }
        let is_own = |it: &&DecodedEvent| {
            let mut targets = card.targets.iter();
            targets.any(|target| target.account.address == it.emitter.address)
        };
        let own = it.events.iter().find(is_own);
        line = match own.or(it.events.first()) {
            Some(first) => {
                let line = said(self.chain, line, first, true, self.each());
                let line = line.handle(handle_of(first));
                match it.events.len() - 1 {
                    0 => line,
                    more => line.text(format!(" and {}", plural(more as u64, "more event"))),
                }
            }
            None => match &it.call {
                Some(call) => line.text(format!("call {}", kind(call))),
                None => line.text("a transfer"),
            },
        };
        party(self.chain, line.text(" · from "), &it.from)
    }

    // --- diff ---

    pub(super) fn diff(&mut self, answer: &Answer, it: &DiffCard, writes: Vec<Line>) {
        let chain = self.chain;
        let header = match &it.after.ens_name {
            Some(name) => self
                .header()
                .text(format!("{} ", label_of_name(name)))
                .account(chain, it.after.account.address, true),
            None => party(chain, self.header(), &it.after.account),
        };
        let header = header.text(format!(
            " · after block {} to {}",
            number(it.from.number),
            number(it.to.number)
        ));
        self.page.push(super::badge(header, answer));
        if let Some(runs) = &it.runs {
            let line = Line::new().styled(Style::Bad, "!! ");
            let line = match runs.by {
                Some((block, hash)) => line
                    .text(format!("block {}", number(block)))
                    .handle(Thing::Transaction(hash))
                    .either("  ", format!("  {hash}  ")),
                None => line,
            };
            let side = |line: Line, it: &Option<ethm_query::Party>| match it {
                Some(it) => party(chain, line, it),
                None => line.text("its own code"),
            };
            let line = side(line.text("runs "), &runs.after);
            let line = match (&runs.before, &runs.after) {
                (Some(one), Some(other)) if one.address == other.address => {
                    let behind = it.after.proxy.as_ref().and_then(|it| it.code.as_ref());
                    let now = behind.unwrap_or(&it.after.code);
                    line.text(", whose code changed to ").then(code(now))
                }
                (None, None) => line.text(", which changed to ").then(code(&it.after.code)),
                _ => side(line.text(", before "), &runs.before),
            };
            self.page.push(line);
        }
        let mut events = title("events");
        if it.count == 0 {
            events = events.text("none");
        }
        for (at, (one, count)) in it.kinds.iter().take(KINDS).enumerate() {
            if at > 0 {
                events = events.text(" · ");
            }
            events = events.text(format!("{} {}", grouped(&count.to_string()), kind(one)));
            let sample = it
                .samples
                .iter()
                .find(|it| it.name == one.name && it.origin == one.origin);
            if let Some(sample) = sample {
                events = events.handle(handle_of(sample));
            }
        }
        if it.kinds.len() > KINDS {
            events = events.text(format!(" · {} more kinds", it.kinds.len() - KINDS));
        }
        self.page.push(events);
        if let Some(asked) = it.blocks.asked {
            self.page.push(title("").styled(
                Style::Warn,
                format!(
                    "!! blocks {}..{} were not read for events",
                    number(asked),
                    number(it.blocks.from - 1)
                ),
            ));
        }
        for line in writes {
            self.page.push(line);
        }
        if it.is_compared {
            self.reads(it);
        }
    }

    /// What it holds and what its functions return, where that changed.
    fn reads(&mut self, it: &DiffCard) {
        let chain = self.chain;
        if it.balance != it.after.balance {
            self.page.push(title("holds").text(format!(
                "{} → {}",
                native(chain, it.balance),
                native(chain, it.after.balance)
            )));
        }
        let all = it.changed.len() + it.same;
        self.page
            .push(title("reads").text(match (it.changed.len(), all) {
                (_, 0) => "no function without arguments answers".into(),
                (0, _) => format!("{} gave the same answer", plural(all as u64, "function")),
                (changed, _) => format!("{changed} of {} changed", plural(all as u64, "function")),
            }));
        for read in &it.changed {
            let line = Line::from(format!("  {}()  ", label(&read.function)));
            self.rows.push(match (&read.before, &read.after) {
                (Some(before), Some(after)) => moved(chain, line, before, after, VALUES),
                (None, Some(after)) => {
                    values(chain, line, after, " · ").text(", and no answer before")
                }
                (Some(_), None) => line.text("gives no answer any more"),
                (None, None) => line,
            });
        }
        self.what = "read";
    }

    // --- One event ---

    pub(super) fn one_event(&mut self, answer: &Answer, it: &DecodedEvent) {
        let chain = self.chain;
        let name = match &it.name {
            Some(name) => named(name, it.origin),
            None => "an event that nobody knows".into(),
        };
        let header = self.header().text(name).handle(handle_of(it));
        let header = header.text(format!(" · block {} log {}", number(it.block), it.index));
        self.page
            .push(super::is_final(super::badge(header, answer), answer.at));
        self.page.push(party(chain, title("emitter"), &it.emitter));
        self.page
            .push(title("tx").transaction(chain, it.transaction.to_string(), it.transaction));
        for (at, field) in it.fields.iter().flatten().enumerate() {
            let line = title(if at == 0 { "fields" } else { "" });
            let line = line.text(match field.name.as_str() {
                "" => format!("{at}  "),
                name => format!("{}  ", label(name)),
            });
            self.rows.push(value(chain, line, field, Room::Whole));
        }
        for (at, topic) in it.topics.iter().enumerate() {
            let line = title(if at == 0 { "topics" } else { "" });
            self.rows.push(line.text(topic.to_string()));
        }
        if !it.data.is_empty() {
            self.rows.push(title("data").text(it.data.to_string()));
        }
        self.what = "line";
    }

    // --- What else a card says of the last blocks ---

    pub(super) fn recent(&self, it: &Recent) -> Line {
        let blocks = plural(it.blocks.count(), "block");
        title("recent").text(match it.count {
            0 => format!("last {blocks}: no events"),
            _ => format!("last {blocks}: {}", kinds(&it.kinds, 4)),
        })
    }

    pub(super) fn activity(&self, it: &ActivityLine) -> Line {
        let line = Line::from(" ").handle(Thing::Transaction(it.hash));
        let line = line.either("", format!("  {}", it.hash));
        let mut line = line.text(format!("  block {}  ", number(it.block)));
        if it.succeeded == Some(false) {
            line = line.styled(Style::Bad, "reverted ");
        }
        line = match &it.to {
            Some(to) => party(self.chain, line, to),
            None => line.text("a new contract"),
        };
        if let Some(call) = &it.call {
            line = line.text(format!(" {}", kind(call)));
        }
        if !it.net.is_empty() {
            line = self.sums(line.text("  "), &it.net, SUMS);
        }
        line
    }
}

pub(super) fn event_things(events: &[DecodedEvent]) -> impl Iterator<Item = Thing> + '_ {
    events.iter().map(handle_of)
}

/// What the Change Lists have. That the node said so is on the first line of the
/// card already, so only a proof is a word here.
pub(super) fn writes(it: &Writes) -> Vec<Line> {
    let title = |text: String| {
        let line = title("writes").text(text);
        match it.is_proven {
            true => line.text(" · proven"),
            false => line,
        }
    };
    match &it.found {
        Written::Counts(blocks) => {
            // The newest first.
            let shown = blocks.iter().rev().take(WRITTEN);
            let one =
                |(block, writes): &(u64, u64)| format!("{writes} in block {}", number(*block));
            let mut parts: Vec<String> = shown.map(one).collect();
            let older = blocks.len().saturating_sub(WRITTEN);
            if older > 0 {
                let writes: u64 = blocks[..older].iter().map(|it| it.1).sum();
                parts.push(format!(
                    "{writes} in {} before",
                    plural(older as u64, "block")
                ));
            }
            vec![title(match parts.is_empty() {
                true => "none".into(),
                false => parts.join(", "),
            })]
        }
        Written::Moved {
            writes,
            places,
            named,
        } => {
            let mut lines = vec![title(match (writes, places) {
                (0, _) => "none".into(),
                (writes, 0) => format!("{writes}, and every place holds what it held"),
                (writes, places) => {
                    format!("{writes}, {} changed", plural(*places as u64, "place"))
                }
            })];
            for fact in named.iter().take(WRITTEN) {
                let bodies = fact.storage().map(|it| text::written(fact, it, Room::Ends));
                for body in bodies.into_iter().flatten() {
                    let line = Line::from(format!("  {body}"));
                    lines.push(line.handle(Thing::Write(Box::new(fact.clone()))));
                }
            }
            let more = named.len().saturating_sub(WRITTEN);
            if more > 0 {
                lines.push(Line::from(format!("  {more} more with a name")));
            }
            lines
        }
    }
}

pub(super) fn whole_event(chain: ChainId, it: &DecodedEvent) -> Line {
    event(chain, it).handle(handle_of(it))
}
