//! Lines of output: their pieces, their room, and what a terminal adds.
//!
//! A line is built from pieces before anything is known about where it goes.
//! A terminal gets colour and links around the same characters a pipe gets,
//! so there is one format, and a test of the plain text tests both.

use std::{env, io::IsTerminal};

use alloy_primitives::{Address, B256};
use clap::ValueEnum;
use ethm_providers::ChainId;
use ethm_query::proven::Thing;

use crate::{text, words};

/// The room a handle is given before its number is known: a space and up to
/// six characters. The daemon gives a number only to what was printed.
const HANDLE: usize = 7;
/// The longest link, in bytes. Longer ones make some terminals slow.
const MAX_LINK: usize = 512;

/// When to decorate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub(crate) enum Color {
    /// On a terminal that did not ask for plain text.
    #[default]
    Auto,
    /// Always.
    Always,
    /// Never.
    Never,
}

impl Color {
    /// The one place that decides whether output is decorated. The flag goes
    /// before `NO_COLOR`, that before `CLICOLOR_FORCE`, that before
    /// `TERM=dumb`, and that before what stdout is.
    pub(crate) fn decorate(self) -> bool {
        let set = |name: &str| env::var_os(name).is_some_and(|value| !value.is_empty());
        self.decide(
            set("NO_COLOR"),
            set("CLICOLOR_FORCE") && env::var_os("CLICOLOR_FORCE").is_some_and(|it| it != "0"),
            env::var_os("TERM").is_some_and(|term| term == "dumb"),
            std::io::stdout().is_terminal(),
        )
    }

    fn decide(self, no_color: bool, force: bool, dumb: bool, terminal: bool) -> bool {
        match self {
            Self::Always => true,
            Self::Never => false,
            Self::Auto if no_color => false,
            Self::Auto if force => true,
            Self::Auto => terminal && !dumb,
        }
    }
}

/// What a piece of text is, for a terminal to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Style {
    Plain,
    /// What the answer is about.
    Strong,
    /// Grades and other small print.
    Faint,
    /// What is not known: dark writes, values nothing vouches for.
    Warn,
    /// What is wrong.
    Bad,
}

impl Style {
    fn code(self) -> Option<&'static str> {
        match self {
            Self::Plain => None,
            Self::Strong => Some("1"),
            Self::Faint => Some("2"),
            Self::Warn => Some("33"),
            Self::Bad => Some("31"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Span {
    Text {
        text: String,
        /// What stands there where there is room for all of it.
        whole: Option<String>,
        style: Style,
        link: Option<String>,
    },
    Handle(Thing),
    /// The same, where each line needs it to be read alone.
    EachHandle(Thing),
    /// The same handle again, in a command to run next.
    Again(Thing),
}

/// One line of an answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Line(Vec<Span>);

impl Line {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn text(self, text: impl Into<String>) -> Self {
        self.styled(Style::Plain, text)
    }

    pub(crate) fn styled(mut self, style: Style, text: impl Into<String>) -> Self {
        self.0.push(Span::Text {
            text: text.into(),
            whole: None,
            style,
            link: None,
        });
        self
    }

    /// Text that is longer in a card that is printed whole, such as a hash.
    pub(crate) fn either(self, text: impl Into<String>, whole: impl Into<String>) -> Self {
        self.linked(text.into(), whole.into(), None)
    }

    fn linked(mut self, text: String, whole: String, link: Option<String>) -> Self {
        self.0.push(Span::Text {
            text,
            whole: Some(whole),
            style: Style::Plain,
            link,
        });
        self
    }

    /// A hash by its ends.
    pub(crate) fn hash(self, hash: B256) -> Self {
        self.either(text::short(hash), hash.to_string())
    }

    /// What is in a card that is printed whole, and left out of every other.
    /// It has no handle, for one that nobody sees is not given.
    pub(crate) fn only_in_full(mut self) -> Self {
        for span in &mut self.0 {
            if let Span::Text { text, whole, .. } = span {
                let text = std::mem::take(text);
                whole.get_or_insert(text);
            }
        }
        self
    }

    /// The same line with nothing cut to its ends.
    fn in_full(mut self) -> Self {
        for span in &mut self.0 {
            if let Span::Text { text, whole, .. } = span
                && let Some(whole) = whole.take()
            {
                *text = whole;
            }
        }
        self
    }

    /// Its text without handles.
    pub(crate) fn plain(&self) -> String {
        let piece = |span: &Span| match span {
            Span::Text { text, .. } => Some(text.clone()),
            Span::Handle(_) | Span::EachHandle(_) | Span::Again(_) => None,
        };
        self.0.iter().filter_map(piece).collect()
    }

    /// The handle of the piece before it.
    pub(crate) fn handle(mut self, thing: Thing) -> Self {
        self.0.push(Span::Handle(thing));
        self
    }

    /// The same, printed even when a line before it has that handle.
    pub(crate) fn handle_again(mut self, thing: Thing) -> Self {
        self.0.push(Span::EachHandle(thing));
        self
    }

    /// The handle of something that has one in another line, as an argument.
    pub(crate) fn again(mut self, thing: Thing) -> Self {
        self.0.push(Span::Again(thing));
        self
    }

    pub(crate) fn account(self, chain: impl Into<ChainId>, account: Address, handle: bool) -> Self {
        let site = explorer(chain.into());
        let line = self.linked(
            words::address(account),
            account.to_string(),
            site.map(|site| format!("{site}/address/{account:#x}")),
        );
        if handle {
            line.handle(Thing::Account(account))
        } else {
            line
        }
    }

    pub(crate) fn transaction(self, chain: impl Into<ChainId>, text: String, hash: B256) -> Self {
        let site = explorer(chain.into());
        let link = site.map(|site| format!("{site}/tx/{hash:#x}"));
        let line = self.linked(text.clone(), text, link);
        line.handle(Thing::Transaction(hash))
    }

    /// A transaction by the ends of its hash.
    pub(crate) fn tx(self, chain: impl Into<ChainId>, hash: B256) -> Self {
        let site = explorer(chain.into());
        let link = site.map(|site| format!("{site}/tx/{hash:#x}"));
        let line = self.linked(
            format!("tx {}", text::short(hash)),
            format!("tx {hash}"),
            link,
        );
        line.handle(Thing::Transaction(hash))
    }

    pub(crate) fn then(mut self, more: Self) -> Self {
        self.0.extend(more.0);
        self
    }

    /// The characters it takes, with room for its handles.
    pub(crate) fn width(&self) -> usize {
        self.0
            .iter()
            .map(|span| match span {
                Span::Text { text, .. } => text.chars().count(),
                Span::Handle(_) | Span::EachHandle(_) | Span::Again(_) => HANDLE,
            })
            .sum()
    }

    /// The first `most` characters of it, with a mark for the rest. A handle
    /// is there whole or not at all.
    pub(crate) fn cut(self, most: usize) -> Self {
        if self.width() <= most {
            return self;
        }
        let mut room = most.saturating_sub(1);
        let mut kept = Self::new();
        for span in self.0 {
            match span {
                Span::Text {
                    text, style, link, ..
                } => {
                    let count = text.chars().count();
                    let text = text.chars().take(room).collect();
                    let whole = None;
                    kept.0.push(Span::Text {
                        text,
                        whole,
                        style,
                        link,
                    });
                    if count > room {
                        break;
                    }
                    room -= count;
                }
                Span::Handle(_) | Span::EachHandle(_) | Span::Again(_) if room < HANDLE => break,
                handle => {
                    kept.0.push(handle);
                    room -= HANDLE;
                }
            }
        }
        kept.text("…")
    }

    /// Takes the separator off the end of a line whose last piece is empty.
    fn trimmed(mut self) -> Self {
        while let Some(Span::Text { text, .. }) = self.0.last_mut() {
            text.truncate(text.trim_end().len());
            if !text.is_empty() {
                break;
            }
            self.0.pop();
        }
        self
    }
}

impl<T: Into<String>> From<T> for Line {
    fn from(text: T) -> Self {
        Self::new().text(text)
    }
}

/// The explorer of a chain, for links. None for one that is on somebody's own
/// machine or that nobody knows.
fn explorer(chain: ChainId) -> Option<&'static str> {
    Some(match chain.0 {
        1 => "https://etherscan.io",
        10 => "https://optimistic.etherscan.io",
        8453 => "https://basescan.org",
        42161 => "https://arbiscan.io",
        560_048 => "https://hoodi.etherscan.io",
        11_155_111 => "https://sepolia.etherscan.io",
        _ => return None,
    })
}

/// Lines under a cap. A line that does not fit is for the caller to count,
/// so none is dropped in silence.
#[derive(Debug, Default)]
pub(crate) struct Page {
    pub(crate) lines: Vec<Line>,
    /// The characters left. `None` is no cap.
    pub(crate) room: Option<usize>,
}

impl Page {
    pub(crate) fn new(room: Option<usize>) -> Self {
        Self {
            lines: Vec::new(),
            room,
        }
    }

    pub(crate) fn fits(&self, lines: &[Line]) -> bool {
        let needed: usize = lines.iter().map(|line| line.width() + 1).sum();
        self.room.is_none_or(|room| needed <= room)
    }

    /// Adds a line, whether it fits or not.
    pub(crate) fn push(&mut self, line: impl Into<Line>) {
        let line = line.into().trimmed();
        if let Some(room) = &mut self.room {
            *room = room.saturating_sub(line.width() + 1);
        }
        self.lines.push(line);
    }

    /// Adds the lines when they all fit, and says whether they did.
    pub(crate) fn offer(&mut self, lines: Vec<Line>) -> bool {
        let fits = self.fits(&lines);
        if fits {
            for line in lines {
                self.push(line);
            }
        }
        fits
    }
}

/// The same lines with nothing cut to its ends, for who asks for all of them:
/// they want to copy what is named.
pub(crate) fn in_full(lines: Vec<Line>) -> Vec<Line> {
    lines.into_iter().map(Line::in_full).collect()
}
/// The things whose handles these lines print, each once, in the order they
/// come.
pub(crate) fn things(lines: &[Line]) -> Vec<Thing> {
    let mut things: Vec<Thing> = Vec::new();
    for line in lines {
        for span in &line.0 {
            if let Span::Handle(thing) | Span::EachHandle(thing) = span
                && !things.contains(thing)
            {
                things.push(thing.clone());
            }
        }
    }
    things
}

/// A character of the output as it may be printed. Text from outside was
/// quoted where it was read. This is the last gate, for all text.
fn safe(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            ' '..='~' | '…' | '→' | '·' => out.push(character),
            other => out += &format!("\\u{{{:x}}}", other as u32),
        }
    }
    out
}

/// A URL that is safe inside an OSC 8 sequence, or `None` for one that is
/// not: a control byte would end the sequence and start another.
fn link(url: &str) -> Option<&str> {
    let printable = url.bytes().all(|byte| (0x21..=0x7e).contains(&byte));
    (!url.is_empty() && url.len() <= MAX_LINK && printable).then_some(url)
}

/// A line without decoration, in which every handle is one of another answer's
/// `things`.
pub(crate) fn argument(line: &Line, things: &[Thing], handles: &[String]) -> String {
    let piece = |span: &Span| match span {
        Span::Text { text, .. } => safe(text),
        Span::Handle(thing) | Span::EachHandle(thing) | Span::Again(thing) => {
            let at = things.iter().position(|known| known == thing);
            at.and_then(|at| handles.get(at))
                .cloned()
                .unwrap_or_default()
        }
    };
    line.0.iter().map(piece).collect()
}

/// The lines as text. `handles` belong to [`things`] of the same lines, and
/// each is printed once, where its thing comes first.
pub(crate) fn write(lines: &[Line], handles: &[String], decorate: bool) -> String {
    let things = things(lines);
    let mut given = vec![false; things.len()];
    let mut out = String::new();
    for line in lines {
        for (at, span) in line.0.iter().enumerate() {
            match span {
                Span::Text {
                    text,
                    style,
                    link: url,
                    ..
                } => {
                    let text = safe(text);
                    let url = url.as_deref().and_then(link).filter(|_| decorate);
                    let code = style.code().filter(|_| decorate);
                    if let Some(url) = url {
                        out += &format!("\u{1b}]8;;{url}\u{1b}\\");
                    }
                    match code {
                        Some(code) => out += &format!("\u{1b}[{code}m{text}\u{1b}[0m"),
                        None => out += &text,
                    }
                    if url.is_some() {
                        out += "\u{1b}]8;;\u{1b}\\";
                    }
                }
                Span::Again(thing) => {
                    let position = things.iter().position(|known| known == thing);
                    if let Some(handle) = position.and_then(|it| handles.get(it)) {
                        out += &safe(handle);
                    }
                }
                Span::Handle(thing) | Span::EachHandle(thing) => {
                    let position = things.iter().position(|known| known == thing);
                    // At the start of a line it is what the line is called by.
                    let is_each = at == 0 || matches!(span, Span::EachHandle(_));
                    let leads = at == 0;
                    if let Some(position) = position
                        && (!std::mem::replace(&mut given[position], true) || is_each)
                        && let Some(handle) = handles.get(position)
                    {
                        let handle = safe(handle);
                        if !leads {
                            out.push(' ');
                        }
                        if decorate {
                            out += &format!("\u{1b}[36m{handle}\u{1b}[0m");
                        } else {
                            out += &handle;
                        }
                    }
                }
            }
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use ethm_state::Chain;

    use super::*;

    /// Strings an outsider could put in a label, a name or a file path.
    const HOSTILE: [&str; 7] = [
        "\u{1b}]8;;https://evil.example\u{1b}\\click\u{1b}]8;;\u{1b}\\",
        "\u{1b}[2J\u{1b}[H",
        "a\nhoodi block 1 · checked",
        "\u{9b}31m",
        "\u{202e}desrever",
        "bell\u{7}",
        "nul\0",
    ];

    /// What a terminal shows of a text: everything but the sequences.
    fn visible(text: &str) -> String {
        let mut out = String::new();
        let mut rest = text;
        while let Some(start) = rest.find('\u{1b}') {
            out += &rest[..start];
            let sequence = &rest[start..];
            let end = if sequence.starts_with("\u{1b}]") {
                sequence.find("\u{1b}\\").unwrap() + 2
            } else {
                sequence.find('m').unwrap() + 1
            };
            rest = &sequence[end..];
        }
        out + rest
    }

    #[test]
    fn decoration_adds_no_visible_character_and_plain_text_has_no_escape() {
        let account = Address::repeat_byte(0xaa);
        let mut lines = vec![
            Line::new()
                .styled(Style::Strong, "hoodi")
                .account(Chain::Hoodi, account, true)
                .styled(Style::Warn, " dark")
                .styled(Style::Bad, " !!")
                .styled(Style::Faint, " chain"),
            Line::new()
                .account(Chain::Hoodi, account, true)
                .transaction(Chain::Hoodi, "tx 1".into(), B256::ZERO),
        ];
        lines.extend(HOSTILE.map(Line::from));
        let handles = ["@c1".to_owned(), "@tx1".to_owned()];
        assert_eq!(things(&lines).len(), handles.len());
        let plain = write(&lines, &handles, false);
        let decorated = write(&lines, &handles, true);
        assert_eq!(visible(&decorated), plain);
        assert!(decorated.contains("\u{1b}]8;;https://hoodi.etherscan.io/address/0xaaaa"));
        assert!(plain.chars().all(|c| c == '\n' || !c.is_control()));
        assert_eq!(plain.lines().count(), lines.len());
        // The same account the second time has no second handle.
        assert_eq!(plain.matches("@c1").count(), 1);
        for hostile in ["evil.example\u{1b}", "\u{202e}", "\u{9b}"] {
            assert!(!decorated.contains(hostile));
        }
    }

    #[test]
    fn a_link_is_never_empty_long_or_able_to_end_its_sequence() {
        assert_eq!(
            link("https://etherscan.io/tx/0x1"),
            Some("https://etherscan.io/tx/0x1")
        );
        let long = format!("https://{}", "a".repeat(MAX_LINK));
        for bad in HOSTILE.into_iter().chain(["", "a b", "é", &long]) {
            assert_eq!(link(bad), None, "{bad:?}");
        }
        assert!(link(&long[..MAX_LINK]).is_some());
        // A link that is refused leaves its text.
        let line = Line::new().linked("text".into(), "text".into(), Some("\u{1b}\\".into()));
        assert_eq!(write(&[line], &[], true), "text\n");
    }

    #[test]
    fn one_detector_decides_in_one_order() {
        use Color::{Always, Auto, Never};
        // The flag, NO_COLOR, CLICOLOR_FORCE, TERM=dumb, a terminal.
        for (color, no_color, force, dumb, terminal, decorated) in [
            (Always, true, false, true, false, true),
            (Never, false, true, false, true, false),
            (Auto, true, true, false, true, false),
            (Auto, false, true, true, false, true),
            (Auto, false, false, true, true, false),
            (Auto, false, false, false, true, true),
            (Auto, false, false, false, false, false),
        ] {
            assert_eq!(color.decide(no_color, force, dumb, terminal), decorated);
        }
    }
}
