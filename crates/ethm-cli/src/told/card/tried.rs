//! The cards of what ran here: a simulation, the calls down to a revert, and
//! the blocks in which a View moved.

use std::collections::{BTreeMap, BTreeSet};

use alloy_primitives::U256;
use ethm_core::{Class, Coverage, Fact, StorageFact};
use ethm_providers::NameOrigin;
use ethm_query::proven::Thing;
use ethm_query::{
    Allowed, Answer, Approval, CallCard, Compared, Ended, Ending, FrameCard, Party, ReplayCard,
    Returned, SimulationCard, Stopped, TransactionCard, TriedCard, ViewStep, WhyCard,
};
use ethm_state::Chain;

use super::{Card, KINDS, badge, counted, heard, place, source_words, title};
use crate::{
    cards::{proof, whole},
    line::{Line, Style},
    text::{self, plural},
    told::{Extra, money, named, native, party, values},
    words::{Room, escaped, grades, grouped, label_of_name, path, raw},
};

/// That the node and the run here do not say the same.
const DIFFER: &str = "!! two runs of it differ";
/// The most accounts of what moved, and the most approvals, that a card has.
const MOVED: usize = 6;
const APPROVED: usize = 6;
/// The most characters of the arguments of one call on a path.
const ARGUMENTS: usize = 90;
/// The most values of a View that one line has.
const VALUES: usize = 2;
/// The most transactions beside one move.
const BESIDE: usize = 2;

/// Which contracts wrote, and how many of the writes have a name. What else
/// is known of those that have none is for `inspect`.
fn known_of(facts: &[Fact], is_inspect: bool) -> String {
    let mut contracts: Vec<_> = facts.iter().map(|it| it.account).collect();
    contracts.sort_unstable();
    contracts.dedup();
    let all = Coverage::of(facts);
    let known = match is_inspect {
        true => format!(
            "{} named · {} located · {} dark",
            all.named, all.located, all.dark
        ),
        false => format!("{} named · {} unnamed", all.named, unnamed(facts)),
    };
    format!(
        "{} in {} · {known}",
        plural(facts.len() as u64, "write"),
        plural(contracts.len() as u64, "contract"),
    )
}

/// The class of a write, with the grades that it has it by.
fn class_of(fact: &Fact) -> String {
    let class = match fact.class() {
        Some(Class::Named) => "named",
        Some(Class::Located) => "located",
        Some(Class::Dark) | None => return "dark".into(),
    };
    match grades(fact) {
        grades if grades.is_empty() => class.into(),
        grades => format!("{class} · {grades}"),
    }
}

/// The whole slot of a write with each step to it, and the whole words that
/// it had and has.
fn behind(fact: &Fact, storage: &StorageFact) -> Vec<Line> {
    let old = fact.old.map_or("not known".into(), whole);
    let mut lines = vec![
        Line::from(format!("  slot        {}", whole(storage.slot))),
        Line::from(format!("  old         {old}")),
        Line::from(format!("  new         {}", whole(fact.new))),
    ];
    if let Some(naming) = &storage.naming {
        lines.push(format!("  layout      {}", naming.layout.0).into());
    }
    match &storage.path {
        Some(place) if place.has_hash_step() => lines.extend(proof(place, storage.slot)),
        Some(place) => lines.push(
            format!(
                "  place       {}: a fixed slot, with no hash to check",
                path(place, Room::Whole)
            )
            .into(),
        ),
        None => lines.push("  place       not found: nothing the run hashed leads to it".into()),
    }
    lines
}

/// How many of these have no name that is known to be right.
fn unnamed(facts: &[Fact]) -> usize {
    let named = facts.iter().filter(|it| it.class() == Some(Class::Named));
    facts.len() - named.count()
}

/// Every name on the card of a simulation that somebody gave, with who did.
fn names_in(it: &SimulationCard) -> Vec<(&str, NameOrigin)> {
    let mut parties: Vec<&Party> = Vec::new();
    let mut calls: Vec<&CallCard> = Vec::new();
    let mut names = Vec::new();
    let mut ended = Vec::new();
    for one in &it.transactions {
        parties.extend([Some(&one.from), one.to.as_ref()].into_iter().flatten());
        calls.extend(&one.call);
        ended.push(&one.ended);
        for event in &one.events {
            parties.push(&event.emitter);
            names.extend(event.name.as_deref().zip(event.origin));
        }
        for frame in &one.path {
            let on = [Some(&frame.from), frame.to.as_ref(), frame.code.as_ref()];
            parties.extend(on.into_iter().flatten());
            calls.extend(&frame.call);
            ended.push(&frame.ended);
        }
    }
    parties.extend(it.moved.iter().map(|it| &it.account));
    for it in &it.approvals {
        parties.extend([&it.owner, &it.spender, &it.token]);
        parties.extend(&it.through);
    }
    let of_parties = parties.into_iter().filter_map(|it| it.name.as_ref());
    names.extend(of_parties.map(|it| (it.text.as_str(), it.origin)));
    let of_calls = calls.into_iter().filter_map(|it| it.function.as_ref());
    names.extend(of_calls.map(|it| (it.name.as_str(), it.origin)));
    names.extend(ended.into_iter().filter_map(|it| match it {
        Ended::Reverted { error, .. } => {
            let error = error.as_ref()?;
            Some((error.name.as_str(), error.origin?))
        }
        _ => None,
    }));
    names
}

/// The word for how all of them end.
fn ends(it: &SimulationCard) -> (Style, String) {
    let succeeded = it.transactions.iter().filter(|it| it.ended.is_success());
    let (succeeded, ran) = (succeeded.count(), it.transactions.len());
    match (ran, succeeded, &it.stopped) {
        (0, _, _) => (Style::Bad, "cannot be sent".into()),
        (1, 1, None) => (Style::Strong, "would succeed".into()),
        (1, 0, None) => (Style::Bad, "would revert".into()),
        (2, 2, None) => (Style::Strong, "both would succeed".into()),
        (ran, all, None) if ran == all => (Style::Strong, format!("all {ran} would succeed")),
        (ran, some, _) => {
            let all = ran + usize::from(it.stopped.is_some());
            (Style::Bad, format!("{some} of {all} would succeed"))
        }
    }
}

impl Card {
    // --- sim ---

    pub(super) fn simulation(&mut self, answer: &Answer, it: &SimulationCard, extra: Extra<'_>) {
        let (style, word) = ends(it);
        let header = self
            .header()
            .text("simulation")
            .handle(Thing::Simulation(Box::new(it.spec.clone())))
            .text(place(answer.at).replacen(" at", " on", 1))
            .text(" · ")
            .styled(style, word);
        // A room without a line for either still has both on the first one.
        self.alarm = matches!(it.compared, Compared::Differ(_)).then(|| {
            match it.writes.as_deref().map_or(0, unnamed) {
                0 => DIFFER.into(),
                unnamed => format!("{DIFFER} · {unnamed} unnamed"),
            }
        });
        let header = match &self.alarm {
            Some(alarm) => header.text(" · ").styled(Style::Bad, alarm.clone()),
            None => header,
        };
        self.page.push(badge(header, answer));
        if let Compared::Differ(all) = &it.compared {
            for differs in all {
                self.kept.insert(self.page.lines.len(), None);
                let of = match it.transactions.len() {
                    1 => String::new(),
                    _ => format!(" of #{}", differs.transaction + 1),
                };
                self.page.push(Line::new().styled(
                    Style::Bad,
                    format!(
                        "!! {}{of}: the node says {}, and the run here {}",
                        differs.about.words(),
                        escaped(&differs.node),
                        escaped(&differs.here)
                    ),
                ));
            }
        }
        match &it.transactions[..] {
            [] => {}
            [one] => self.tried(one),
            all => {
                for (at, one) in all.iter().enumerate() {
                    self.page.push(self.tried_among(at, one));
                }
            }
        }
        if let Some(stopped) = &it.stopped {
            self.stopped(it.transactions.len(), stopped);
        }
        self.effects(it);
        self.wrote(it, extra);
        let gas: u64 = it.transactions.iter().map(|it| it.gas_used).sum();
        if !it.transactions.is_empty() {
            let used = title("gas").text(grouped(&gas.to_string()));
            let price = it.base_fee.map(|it| it.saturating_mul(U256::from(gas)));
            self.page.push(match price {
                Some(price) => used.text(format!(" · about {}", native(self.chain, price))),
                None => used,
            });
        }
        let overrides = it.spec.overrides();
        if overrides > 0 {
            self.page.push(title("taken").text(format!(
                "{} to be another value than it is there",
                plural(overrides as u64, "place")
            )));
        }
        self.page
            .push(self.compared(&it.compared, it.stopped.is_some()));
        if extra.is_inspect {
            self.came_from(answer, it);
        }
        if it.transactions.len() > 1 {
            for (at, one) in it.transactions.iter().enumerate() {
                if !one.path.is_empty() {
                    self.rows.push(Line::from(format!("#{}", at + 1)));
                    self.path(&one.path);
                }
            }
        }
        if self.cap.is_none() {
            let events = it.transactions.iter().flat_map(|it| &it.events);
            let events: Vec<Line> = events.map(|it| super::event(self.chain, it)).collect();
            self.rows.extend(events);
        }
        self.what = "line";
    }

    fn tried(&mut self, it: &TriedCard) {
        let mut line = title("call");
        line = match &it.to {
            Some(to) => party(self.chain, line, to),
            None => line.text("a new contract"),
        };
        if let Some(call) = &it.call {
            line = self.function(line.text(" "), call, 300);
        }
        if !it.value.is_zero() {
            line = line.text(format!(" · sends {}", native(self.chain, it.value)));
        }
        self.page.push(line);
        self.page.push(party(self.chain, title("from"), &it.from));
        match &it.ended {
            Ended::Succeeded(Returned::Bytes(bytes)) if bytes.is_empty() => {}
            Ended::Succeeded(Returned::Values(all)) if all.is_empty() => {}
            Ended::Succeeded(returned) => {
                let line = self.returned(title("returns"), returned);
                self.page.push(line);
            }
            ended => self.page.push(self.ended(title("reverts"), ended)),
        }
        // One call alone is the one that the first line has.
        if it.path.len() > 1 {
            self.path(&it.path);
        }
    }

    fn tried_among(&self, at: usize, it: &TriedCard) -> Line {
        let line = Line::from(format!("{:<9}", format!("#{}", at + 1)));
        let mut line = match &it.to {
            Some(to) => party(self.chain, line, to),
            None => line.text("a new contract"),
        };
        if let Some(call) = &it.call {
            line = self.function(line.text(" "), call, ARGUMENTS);
        }
        if !it.value.is_zero() {
            line = line.text(format!(" · sends {}", native(self.chain, it.value)));
        }
        match &it.ended {
            Ended::Succeeded(_) => line,
            ended => self.ended(line.text(" · reverts "), ended),
        }
    }

    fn stopped(&mut self, at: usize, it: &Stopped) {
        let line = match at {
            0 => title("stops"),
            at => title("stops").text(format!("#{} cannot be sent: ", at + 1)),
        };
        self.page.push(match it {
            Stopped::NotEnough {
                sender,
                has,
                value,
                needs,
            } => {
                let with_gas = match needs > value {
                    true => format!(", and with its gas needs {}", native(self.chain, *needs)),
                    false => String::new(),
                };
                line.account(self.chain, *sender, true).text(format!(
                    " has {} and this sends {}{with_gas} · --override balance:<address>=<amount> tries it with more",
                    native(self.chain, *has),
                    native(self.chain, *value)
                ))
            }
            Stopped::Invalid(problem) => {
                let problem: String = escaped(problem).chars().take(super::NOTE).collect();
                line.text(problem)
            }
        });
    }

    /// What moved, what is allowed after, and what was emitted.
    fn effects(&mut self, it: &SimulationCard) {
        if !it.transactions.iter().any(|it| it.ended.is_success()) {
            return;
        }
        let most = |most: usize| match self.cap {
            None => usize::MAX,
            Some(_) => most,
        };
        let (most_moved, most_approved) = (most(MOVED), most(APPROVED));
        for (at, moved) in it.moved.iter().take(most_moved).enumerate() {
            let line = title(if at == 0 { "moves" } else { "" });
            let mut line = party(self.chain, line, &moved.account).text("  ");
            for (at, sum) in moved.net.iter().enumerate() {
                if at > 0 {
                    line = line.text("  ");
                }
                line = money(self.chain, line, sum, true);
            }
            self.page.push(line);
        }
        if it.moved.is_empty() {
            self.page.push(title("moves").text("nothing"));
        }
        if it.moved.len() > most_moved {
            self.not_shown(it.moved.len() - most_moved, "account");
        }
        for (at, approval) in it.approvals.iter().take(most_approved).enumerate() {
            let line = title(if at == 0 { "approval" } else { "" });
            self.page.push(self.approval(line, approval));
        }
        if it.approvals.is_empty() {
            self.page.push(title("approval").text("none changed"));
        }
        if it.approvals.len() > most_approved {
            self.not_shown(it.approvals.len() - most_approved, "approval");
        }
        let events: Vec<_> = it.transactions.iter().flat_map(|it| &it.events).collect();
        if !events.is_empty() {
            self.page.push(title("events").text(counted(events)));
        }
    }

    /// Who may take what of whom. What matters most is first: how much.
    fn approval(&self, line: Line, it: &Approval) -> Line {
        let chain = self.chain;
        let line = party(chain, line, &it.spender).text(" may take ");
        let line = match &it.allowed {
            Allowed::Nothing => party(chain, line.text("no more "), &it.token),
            Allowed::Some(sum) => money(chain, line.text("up to "), sum, false),
            Allowed::Everything => party(
                chain,
                line.styled(Style::Warn, "any amount").text(" of "),
                &it.token,
            ),
            Allowed::Item(id) => {
                let id = crate::words::number(*id);
                party(chain, line.text(format!("#{id} of ")), &it.token)
            }
            Allowed::EveryItem => party(
                chain,
                line.styled(Style::Warn, "every item").text(" of "),
                &it.token,
            ),
        };
        let line = party(chain, line.text(" from "), &it.owner);
        match &it.through {
            Some(keeper) => party(chain, line.text(" by way of "), keeper),
            None => line,
        }
    }

    fn wrote(&mut self, it: &SimulationCard, extra: Extra<'_>) {
        let Some(facts) = &it.writes else {
            self.page.push(
                title("state").text("its storage writes are not known: only a run here says them"),
            );
            return;
        };
        if facts.is_empty() {
            if !it.transactions.is_empty() {
                self.page.push(title("state").text("no writes"));
            }
            return;
        }
        let mut words = known_of(facts, extra.is_inspect);
        let lists = extra.lists_writes || self.cap.is_none();
        if !lists {
            words += " · --writes lists them";
        }
        // A write that nobody can name is said in any room.
        let unnamed = unnamed(facts);
        if unnamed > 0 {
            let short = format!("{unnamed} of {} writes unnamed", facts.len());
            let short = title("state").text(short);
            self.kept.insert(self.page.lines.len(), Some(short));
        }
        self.page.push(title("state").text(words));
        if !lists {
            return;
        }
        let room = match self.cap {
            None => Room::Whole,
            Some(_) => Room::Ends,
        };
        let indented = |line: Line| Line::from("    ").then(line);
        let mut last = None;
        for fact in facts {
            let Some(storage) = fact.storage() else {
                continue;
            };
            if last != Some(fact.account) {
                let account = self.party_of(it, fact.account);
                self.rows.push(Line::from("  ").then(account));
                last = Some(fact.account);
            }
            let bodies = text::written(fact, storage, room).into_iter();
            let bodies = bodies.map(|it| indented(it.into()));
            if !extra.is_inspect {
                self.rows.extend(bodies);
                continue;
            }
            let class = class_of(fact);
            self.rows
                .extend(bodies.map(|it| it.text("  ").styled(Style::Faint, class.clone())));
            let behind = behind(fact, storage).into_iter();
            self.rows.extend(behind.map(indented));
        }
    }

    /// Which block and which node all of it is from, and who gave each name.
    fn came_from(&mut self, answer: &Answer, it: &SimulationCard) {
        if let Some(at) = answer.at {
            self.page.push(title("block").hash(at.hash));
        }
        let node = escaped(&answer.trust.node);
        self.page.push(title("node").text(node));
        let mut names: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
        for (text, origin) in names_in(it) {
            let of = names.entry(source_words(origin)).or_default();
            of.insert(named(text, Some(origin)));
        }
        let given = names.into_iter().map(|(origin, all)| {
            let all: Vec<String> = all.into_iter().collect();
            Line::from(format!("{origin}: {}", all.join(", ")))
        });
        let resolved = it.spec.resolved().iter().map(|it| {
            Line::from(format!("{} is ", label_of_name(&it.name)))
                .account(self.chain, it.address, false)
                .text(": resolved by the node, not checked")
        });
        for (at, line) in given.chain(resolved).enumerate() {
            let first = title(if at == 0 { "names" } else { "" });
            self.page.push(first.then(line));
        }
    }

    /// An account by the name that another part of the card has for it.
    fn party_of(&self, it: &SimulationCard, account: alloy_primitives::Address) -> Line {
        let of_calls = it.transactions.iter().filter_map(|it| it.to.as_ref());
        let of_events = it.transactions.iter().flat_map(|it| &it.events);
        let of_moves = it.moved.iter().map(|it| &it.account);
        let mut all = of_calls
            .chain(of_events.map(|it| &it.emitter))
            .chain(of_moves);
        match all.find(|it| it.address == account) {
            Some(it) => party(self.chain, Line::new(), it),
            None => Line::new().account(self.chain, account, true),
        }
    }

    fn compared(&self, it: &Compared, is_stopped: bool) -> Line {
        let reason = |it: &str| -> String { escaped(it).chars().take(super::NOTE).collect() };
        let line = title("checked");
        match it {
            Compared::Agree => line.text("the node's run and the run here agree"),
            Compared::Differ(all) => line.styled(
                Style::Bad,
                format!(
                    "the node's run and the run here differ in {}",
                    plural(all.len() as u64, "thing")
                ),
            ),
            Compared::OnlyNode(why) => line.text(format!("only the node ran it: {}", reason(why))),
            Compared::OnlyHere(why) if is_stopped => {
                line.text(format!("the node did not run it either: {}", reason(why)))
            }
            Compared::OnlyHere(why) => line.text(format!("it ran only here: {}", reason(why))),
        }
    }

    // --- A call ---

    /// The function of a call with its arguments, as far as they take no more
    /// than `most` characters.
    pub(super) fn function(&self, line: Line, call: &CallCard, most: usize) -> Line {
        let Some(function) = &call.function else {
            let selector = raw(&call.data[..call.data.len().min(4)]);
            return line.text(format!("{selector} · nobody knows this function"));
        };
        let name = named(&function.name, Some(function.origin));
        let Some(all) = &function.arguments else {
            return line.text(format!(
                "{name}(…), and its arguments are not of these types"
            ));
        };
        let arguments = values(self.chain, Line::new(), all, ", ");
        match self.cap.is_some() && arguments.width() > most {
            // A call with much in it would take the card.
            true => line.text(format!(
                "{name}(…) with {}",
                plural(all.len() as u64, "argument")
            )),
            false => line.text(format!("{name}(")).then(arguments).text(")"),
        }
    }

    pub(super) fn ended(&self, line: Line, it: &Ended) -> Line {
        match it {
            Ended::Succeeded(_) => line.text("succeeded"),
            Ended::Reverted { data, error } => match error {
                Some(error) => self.error(line, error),
                None if data.is_empty() => line.text("with no reason"),
                None => line.text(format!("with {}", raw(data))),
            },
            Ended::Halted(rule) if rule.starts_with("OutOfGas") => line.text("out of gas"),
            Ended::Halted(rule) => line.text(format!("because it broke a rule: {}", escaped(rule))),
        }
    }

    /// The calls down to the one that failed, each under the one that made it.
    /// How one ended is said where the one inside it did not end the same.
    pub(super) fn path(&mut self, path: &[FrameCard]) {
        for (depth, it) in path.iter().enumerate() {
            let line = title(if depth == 0 { "path" } else { "" });
            let line = match depth {
                0 => line,
                _ => line.text(format!("{}→ {} ", "  ".repeat(depth - 1), it.kind.word())),
            };
            let line = match &it.to {
                Some(to) => party(self.chain, line, to),
                None => line.text("a new contract"),
            };
            let line = match &it.code {
                Some(code) => party(self.chain, line.text(" by the code of "), code),
                None => line,
            };
            let mut line = match &it.call {
                Some(call) => self.function(line.text(" "), call, ARGUMENTS),
                None => line,
            };
            if !it.value.is_zero() {
                line = line.text(format!(" · sends {}", native(self.chain, it.value)));
            }
            if path
                .get(depth + 1)
                .is_none_or(|next| next.ended != it.ended)
            {
                line = self.ended(line.styled(Style::Bad, " · reverted "), &it.ended);
            }
            self.rows.push(line);
        }
        self.what = "call";
    }

    // --- A transaction that reverted ---

    /// Why it reverted, in one line.
    pub(super) fn replay(&self, it: &ReplayCard) -> Line {
        match &it.ended {
            Ended::Succeeded(_) => title("reverted").text(
                "but it succeeds when it is replayed on the state before its block, so no reason is known",
            ),
            ended => self
                .ended(title("reverted"), ended)
                .text(" · replayed on the state before its block"),
        }
    }

    pub(super) fn reverted(&mut self, answer: &Answer, it: &TransactionCard) {
        self.transaction_header(answer, it);
        let Some(replay) = &it.replay else {
            return;
        };
        self.page.push(self.replay(replay));
        match (replay.is_here, replay.path.is_empty()) {
            (true, false) => self.path(&replay.path),
            (true, true) => {}
            (false, _) => self.page.push(title("path").text(format!(
                "not known: {} runs its transactions by rules of its own, and only the node ran it",
                self.chain
            ))),
        }
    }

    // --- why ---

    pub(super) fn why(&mut self, answer: &Answer, it: &WhyCard) {
        let view = Thing::View(Box::new(it.view.clone()));
        let args = it.view.call.args().unwrap_or_default();
        let args = args.iter().map(|it| crate::told::output(it, Room::Ends));
        let args = crate::told::joined(args.collect(), ", ");
        let header = party(self.chain, self.header(), &it.contract)
            .text(format!(
                " {}(",
                crate::words::label(&it.view.call.function.name)
            ))
            .then(args)
            .text(")")
            .handle(view)
            .text(format!(" · {}", heard::span(&it.blocks)));
        self.page.push(badge(header, answer));
        self.page.push(self.moved_in(it));
        for gap in &it.gaps {
            let blocks = match gap.from == gap.to {
                true => format!("block {}", grouped(&gap.to.to_string())),
                false => format!(
                    "blocks {}..{}",
                    grouped(&gap.from.to_string()),
                    grouped(&gap.to.to_string())
                ),
            };
            let line =
                title("unknown").text(format!("{blocks}: the node did not say what it returned"));
            self.page.push(match gap.moved {
                Some(true) => line.styled(Style::Warn, ", and it moved around there"),
                Some(false) => line.text(", and it is the same on both sides"),
                None => line,
            });
        }
        // The newest first: that is what is asked about most.
        for step in it.moves.iter().rev() {
            self.rows.push(self.step(step));
        }
        self.what = "block";
        if !it.moves.is_empty() {
            let line = match (it.has_change_lists, Chain::of(self.chain)) {
                (true, Some(_)) => {
                    "the events are beside the move: --verify has the exact step, with the write that did it"
                }
                _ => {
                    "the events are beside the move: which step of a block did it only Change Lists say, and this chain has none yet"
                }
            };
            self.left_out.push(Line::new().styled(Style::Faint, line));
        }
    }

    /// What a View returned at the two ends of the blocks, and how often it
    /// moved between them.
    fn moved_in(&self, it: &WhyCard) -> Line {
        let blocks = plural(it.blocks.count(), "block");
        let moves = it.moves.len();
        let seen = match moves {
            0 => format!("no move was seen in {blocks}"),
            moves => format!("in {moves} of {blocks}"),
        };
        let ends = match (&it.before, &it.after) {
            (Ending::Returned(_), Ending::Returned(after)) if moves == 0 && it.gaps.is_empty() => {
                let line = values(self.chain, title("is"), after, " · ");
                return line.text(format!(" · did not move in {blocks}"));
            }
            (Ending::Returned(before), Ending::Returned(after)) => {
                let is_back = before
                    .iter()
                    .map(|it| &it.value)
                    .eq(after.iter().map(|it| &it.value));
                let line = match (is_back, moves) {
                    (true, 0) => values(self.chain, title("is"), after, " · "),
                    (true, _) => values(self.chain, title("moved"), after, " · ").text(" again"),
                    (false, _) => heard::moved(self.chain, title("moved"), before, after, VALUES),
                };
                return line.text(format!(" · {seen}"));
            }
            (Ending::Failed, Ending::Failed) => "it returned at neither end".into(),
            (before, after) => {
                let word = |it: &Ending, returned: &str, failed: &str| match it {
                    Ending::Returned(_) => returned.to_owned(),
                    Ending::Failed => failed.to_owned(),
                    Ending::Unsaid => "the node did not say what it returned".to_owned(),
                };
                format!(
                    "before: {} · after: {}",
                    word(before, "it returned", "it did not return"),
                    word(after, "it returns", "it does not return")
                )
            }
        };
        title("moved").text(format!("{ends} · {seen}"))
    }

    fn step(&self, it: &ViewStep) -> Line {
        let line = Line::from(format!("  block {}  ", grouped(&it.number.to_string())));
        let line = match (&it.before, &it.after) {
            (Some(before), Some(after)) => heard::moved(
                self.chain,
                line,
                before,
                after,
                if self.cap.is_none() { usize::MAX } else { 1 },
            ),
            (None, _) => line.text("returned again"),
            (_, None) => line.styled(Style::Bad, "did not return"),
        };
        if it.beside.is_empty() {
            return line.text(" · no event of what it reads");
        }
        let line = line.text(format!(" · {}", heard::kinds(&it.beside, KINDS)));
        let most = if self.cap.is_none() {
            usize::MAX
        } else {
            BESIDE
        };
        let mut line = line.text(" ·");
        for hash in it.transactions.iter().take(most) {
            line = line
                .either("", format!(" {hash}"))
                .handle(Thing::Transaction(*hash));
        }
        match it
            .transactions_in_all
            .saturating_sub(it.transactions.len().min(most))
        {
            0 => line,
            more => line.text(format!(" and {}", plural(more as u64, "more transaction"))),
        }
    }
}
