//! Recipes: how a known contract computes a slot out of what a block shows.
//!
//! The stages of the profile try keys at positions a compiler would choose.
//! Some contracts pack several fields into one key, or hash a slot by hand,
//! and no wider search would find those. A [`Recipe`] writes down one such
//! derivation as data: which event or transaction it starts from, which
//! fields go into the key, and from which slot the hashing starts.
//!
//! A recipe is a source of [`KeyHint`]s and nothing more. Every path it gives
//! goes through [`KeyHint::new`], so a wrong recipe finds nothing and can not
//! place a write wrongly. For the same reason nobody has to vouch for one.
//! The profile does not know recipes: a block decoded without them gives the
//! bytes it always gave.
//!
//! Every bound here is a count, never time, so the same block and recipes
//! give the same hints on every machine.

use core::cell::Cell;

use alloc::{
    boxed::Box,
    collections::BTreeMap,
    string::{String, ToString},
    vec,
    vec::Vec,
};

use alloy_primitives::{Address, B256, Bytes, U256, keccak256};
use ethm_eip8317::{BytesKeyEnc, HashOrder, KeyEnc, Root, SlotPath, hash_key, hash_slot};
use serde::Deserialize;

use crate::{
    grid::{self, Lanes, lanes},
    hints::{HintSet, KeyHint},
    input::{BlockInput, TxView},
    keys::Keys,
    profile::Class,
    touched::Index,
    verify::Log,
};

/// Work all recipes may do for one block, in hashes of a short value.
const BLOCK_WORK: usize = 1 << 23;
/// Work one recipe may do of that, so that no one uses it all up.
const RECIPE_WORK: usize = 1 << 21;
/// Values one expression may stand for.
const VALUES: usize = 1 << 16;
/// The longest byte string an expression may build.
const LENGTH: usize = 4096;
/// Slots in one recipe, and steps to one slot.
const STEPS: usize = 32;

/// Why a recipe file was refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RecipeError {
    /// It is not in the form of a recipe.
    #[error("not a recipe: {0}")]
    Form(String),
    /// It is in a version of the form this build does not know.
    #[error("recipe form {0} is not known, this build reads form 1")]
    Version(u32),
    /// Two recipes have the same name, so which one is meant is not clear.
    #[error("two recipes have the name {0:?}")]
    Twice(String),
    /// There are more than a block is searched with.
    #[error("{0} recipes, and at most {most} are used", most = Recipes::MOST)]
    TooMany(usize),
}

/// One derivation, as a recipe file has it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recipe {
    recipe: u32,
    name: String,
    about: String,
    source: String,
    /// The only accounts it is for. With none it is for every account.
    #[serde(default)]
    accounts: Vec<Address>,
    /// The events it starts from, as a signature or a topic, or `*`
    /// for every one. It is tried
    /// once for each such log of the account whose slot has no place. With
    /// none it is tried once for each transaction.
    #[serde(default)]
    events: Vec<Topic>,
    slots: Vec<SlotSteps>,
}

impl Recipe {
    /// Reads a recipe file.
    pub fn parse(bytes: &[u8]) -> Result<Self, RecipeError> {
        /// Read first, so a later form is called that and not a broken one.
        #[derive(Deserialize)]
        struct Form {
            recipe: u32,
        }
        let form = |error: serde_json::Error| RecipeError::Form(error.to_string());
        let Form { recipe } = serde_json::from_slice(bytes).map_err(form)?;
        if recipe != 1 {
            return Err(RecipeError::Version(recipe));
        }
        let recipe: Self = serde_json::from_slice(bytes).map_err(form)?;
        recipe.check().map_err(RecipeError::Form)?;
        Ok(recipe)
    }

    /// The name, which is also the name of its file.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// What it is for.
    pub fn about(&self) -> &str {
        &self.about
    }

    /// Where the derivation can be read.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Whether it is tried on every transaction.
    fn is_wide(&self) -> bool {
        self.accounts.is_empty()
            && !self
                .events
                .iter()
                .any(|event| matches!(event, Topic::Of(_)))
    }

    fn check(&self) -> Result<(), String> {
        let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
        if self.name.is_empty() || self.name.len() > 64 || !self.name.chars().all(plain) {
            return Err("a name is 1 to 64 of a-z, 0-9 and -".into());
        }
        if self.about.is_empty() || self.source.is_empty() {
            return Err("it does not say what it is for and where that can be read".into());
        }
        if !(1..=STEPS).contains(&self.slots.len()) {
            return Err(alloc::format!("it has not 1 to {STEPS} slots"));
        }
        let of_log = !self.events.is_empty();
        self.slots.iter().try_for_each(|slot| slot.check(of_log))
    }
}

/// Which logs an event of a recipe stands for.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
enum Topic {
    /// Those with this first topic.
    Of(B256),
    /// Every log, written `*`.
    Every,
}

impl TryFrom<String> for Topic {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        if text == "*" {
            return Ok(Self::Every);
        }
        if text.starts_with("0x") {
            return text.parse().map(Self::Of).map_err(|_| "not a topic".into());
        }
        if !text.ends_with(')') || text.contains(' ') {
            return Err("an event is a signature like Transfer(address,address,uint256)".into());
        }
        Ok(Self::Of(keccak256(text)))
    }
}

/// One way from a start to a slot.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct SlotSteps {
    from: Start,
    #[serde(default)]
    then: Vec<Level>,
}

/// Where the way to a slot starts.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Start {
    /// The slots with these numbers.
    Slot(Expr),
    /// The ERC-7201 namespaces with these ids.
    Erc7201(Vec<String>),
    /// The slots these strings hash to.
    Keccak(Vec<String>),
    /// The hashes of these bytes, which a contract put together by hand. At
    /// least 32 of them, so that they are a Slot Path.
    Preimage(Expr),
}

/// One step on the way to a slot.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Level {
    /// `slot = keccak256(key ‖ slot)`.
    Key(Expr),
    /// `slot = keccak256(slot ‖ key)`.
    KeyAfter(Expr),
    /// `slot = keccak256(slot)`.
    Deref,
    /// `slot = slot + n`.
    Add(u32),
}

/// Values out of a transaction or one of its logs. It stands for any number
/// of them, and a missing one for none. A word is 32 bytes.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Expr {
    /// An indexed topic of the log, 1 to 3.
    Topic(u8),
    /// A word of the log's data.
    Data(u16),
    /// The log's data from a byte on, with this many bytes.
    DataBytes(u32, u32),
    /// The log's data from a word to its end.
    DataFrom(u16),
    /// A word of the calldata after the selector.
    Argument(u16),
    /// Calldata from a byte on, with this many bytes.
    Calldata(u32, u32),
    /// Every run of this many bytes in the calldata.
    Windows(u32),
    /// What the transaction shows of one kind.
    Any(Kind),
    /// A constant word.
    Word(U256),
    /// Constant bytes.
    Bytes(Bytes),
    /// Every number from the first to before the second.
    Range(u32, u32),
    /// Every word at most this far from a word.
    Near(Box<Expr>, u32),
    /// The first bytes of a value.
    First(Box<Expr>, u32),
    /// The last bytes of a value.
    Last(Box<Expr>, u32),
    /// A shorter value as a word, with zeros before it.
    Pad(Box<Expr>),
    /// A word shifted right by a number of bits.
    Shr(Box<Expr>, u8),
    /// A word divided by a number, such as a time by the seconds of a day.
    Div(Box<Expr>, u32),
    /// The values after one another, with nothing between.
    Pack(Vec<Expr>),
    /// `keccak256` of a value.
    Keccak(Box<Expr>),
    /// The values of each.
    OneOf(Vec<Expr>),
}

/// Words a transaction shows, by where: see [`Class`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    /// Senders, the account called, emitters and indexed topics.
    Names,
    /// Every whole word, with the names.
    Words,
    /// An address or an integer packed in a word.
    Parts,
    /// The words the accounts it wrote to logged.
    Own,
    /// The first of those, which are nearly always in an indexed topic.
    OwnTopics,
    /// Every account of the block.
    Accounts,
    /// The number and the time of the block.
    Clock,
    /// Byte strings as the ABI lays them out.
    Strings,
}

impl SlotSteps {
    fn check(&self, of_log: bool) -> Result<(), String> {
        let strings = |ids: &[String]| {
            let sound = !ids.is_empty() && ids.iter().all(|id| !id.is_empty());
            sound.then_some(()).ok_or("an empty string or none")
        };
        match &self.from {
            Start::Slot(expr) | Start::Preimage(expr) => expr.check(of_log)?,
            Start::Erc7201(ids) | Start::Keccak(ids) => strings(ids)?,
        }
        if self.then.len() > STEPS {
            return Err(alloc::format!("a slot of more than {STEPS} steps"));
        }
        for level in &self.then {
            match level {
                Level::Key(expr) | Level::KeyAfter(expr) => expr.check(of_log)?,
                Level::Deref | Level::Add(_) => {}
            }
        }
        let hashes = !matches!(self.from, Start::Slot(_))
            || self
                .then
                .iter()
                .any(|level| !matches!(level, Level::Add(_)));
        if !hashes {
            return Err("a slot has no hashing step, so nothing checks what it gives".into());
        }
        Ok(())
    }
}

impl Expr {
    fn check(&self, of_log: bool) -> Result<(), String> {
        let bound = |found: usize, most: usize| {
            let fits = (1..=most).contains(&found);
            fits.then_some(())
                .ok_or_else(|| alloc::format!("{found} is not in 1..={most}"))
        };
        match self {
            Self::Topic(_) | Self::Data(_) | Self::DataBytes(..) | Self::DataFrom(_) if !of_log => {
                Err("it reads a log, and the recipe starts from no event".into())
            }
            Self::Topic(at) => bound((*at).into(), 3),
            Self::Data(_)
            | Self::DataFrom(_)
            | Self::Argument(_)
            | Self::Any(_)
            | Self::Word(_) => Ok(()),
            Self::Calldata(_, length) | Self::DataBytes(_, length) | Self::Windows(length) => {
                bound(*length as usize, LENGTH)
            }
            Self::Bytes(bytes) => bound(bytes.len(), LENGTH),
            Self::Range(from, to) => bound(to.saturating_sub(*from) as usize, VALUES),
            Self::Near(of, far) => {
                bound(*far as usize, VALUES / 2 - 1)?;
                of.check(of_log)
            }
            Self::First(of, length) | Self::Last(of, length) => {
                bound(*length as usize, LENGTH)?;
                of.check(of_log)
            }
            Self::Div(of, by) => {
                bound(*by as usize, u32::MAX as usize)?;
                of.check(of_log)
            }
            Self::Pad(of) | Self::Shr(of, _) | Self::Keccak(of) => of.check(of_log),
            Self::Pack(all) | Self::OneOf(all) => {
                bound(all.len(), 32)?;
                all.iter().try_for_each(|one| one.check(of_log))
            }
        }
    }
}

/// What is left of the bounds on the work. Anyone may write a recipe, and a
/// bad one must not hold up who reads a block.
struct Budget {
    block: Cell<usize>,
    recipe: Cell<usize>,
}

impl Budget {
    fn is_spent(&self) -> bool {
        self.block.get() == 0 || self.recipe.get() == 0
    }

    /// Takes what a value of `length` bytes costs to make and hash. Gives
    /// `false` once there is not enough for it.
    fn pay(&self, length: usize) -> bool {
        self.pay_all(1 + length / 64) > 0
    }

    /// Takes the cost of up to `count` short values and gives how many of
    /// them it is enough for.
    fn pay_all(&self, count: usize) -> usize {
        let cost = count.min(self.block.get()).min(self.recipe.get());
        self.block.set(self.block.get() - cost);
        self.recipe.set(self.recipe.get() - cost);
        cost
    }
}

/// What one try of a recipe may read.
struct Row<'a> {
    budget: &'a Budget,
    keys: &'a Keys<'a>,
    position: u32,
    tx: &'a TxView,
    log: Option<&'a Log>,
}

type Value = Vec<u8>;

fn bytes(word: U256) -> Value {
    word.to_be_bytes::<32>().to_vec()
}

fn word(value: &[u8]) -> Option<U256> {
    (value.len() == 32).then(|| U256::from_be_slice(value))
}

/// The bytes `from..from + length`, when they are all there.
fn slice(of: &[u8], from: u32, length: u32) -> Option<Value> {
    let from = from as usize;
    let to = from.checked_add(length as usize)?;
    of.get(from..to).map(<[u8]>::to_vec)
}

fn word_at(data: &[u8], position: u16) -> Option<Value> {
    let from = usize::from(position) * 32;
    data.get(from..from + 32).map(<[u8]>::to_vec)
}

impl Row<'_> {
    fn any(&self, kind: Kind) -> Vec<Value> {
        let of_tx = |classes: &[Class]| self.keys.of_tx(self.position, classes);
        let words = match kind {
            Kind::Names => of_tx(&[Class::Named(512)]),
            Kind::Words => of_tx(&[Class::Named(512), Class::Shown(512)]),
            Kind::Parts => of_tx(&[Class::Parts(512)]),
            Kind::Own => of_tx(&[Class::Own(32)]),
            Kind::OwnTopics => of_tx(&[Class::OwnTopics(8)]),
            Kind::Accounts => self.keys.shared(&[Class::Accounts]),
            Kind::Clock => self.keys.shared(&[Class::Clock]),
            Kind::Strings => {
                let strings = self.keys.texts(self.position);
                return strings.iter().map(|text| text.to_vec()).collect();
            }
        };
        words.into_iter().map(bytes).collect()
    }

    /// The first [`VALUES`] of `values`, each paid for, also those that turn
    /// out to be none.
    fn paid(&self, values: impl IntoIterator<Item = Option<Value>>) -> Vec<Value> {
        let length = |value: &Option<Value>| value.as_ref().map_or(0, Vec::len);
        values
            .into_iter()
            .take_while(|value| self.budget.pay(length(value)))
            .flatten()
            .take(VALUES)
            .collect()
    }

    /// What `change` makes of every value of `expr`.
    fn each(&self, expr: &Expr, change: impl Fn(&[u8]) -> Option<Value>) -> Vec<Value> {
        self.paid(self.eval(expr).iter().map(|value| change(value)))
    }

    /// As [`each`](Self::each), for the values that are words.
    fn each_word(&self, expr: &Expr, change: impl Fn(U256) -> U256) -> Vec<Value> {
        self.each(expr, |value| Some(bytes(change(word(value)?))))
    }

    /// The values an expression stands for, sorted, at most [`VALUES`] of
    /// them.
    fn eval(&self, expr: &Expr) -> Vec<Value> {
        let input = &self.tx.input;
        let mut values: Vec<Value> = match expr {
            Expr::Topic(at) => {
                let topic = self.log.and_then(|log| log.topics.get(usize::from(*at)));
                self.paid([topic.map(|topic| topic.to_vec())])
            }
            Expr::Data(at) => self.paid([self.log.and_then(|log| word_at(&log.data, *at))]),
            Expr::DataBytes(from, length) => {
                let of = |log: &Log| slice(&log.data, *from, *length);
                self.paid([self.log.and_then(of)])
            }
            Expr::DataFrom(at) => {
                let rest = |log: &'_ Log| {
                    let rest = log.data.get(usize::from(*at) * 32..)?;
                    (rest.len() <= LENGTH).then(|| rest.to_vec())
                };
                self.paid([self.log.and_then(rest)])
            }
            Expr::Argument(at) => {
                let arguments = input.get(4..);
                self.paid([arguments.and_then(|arguments| word_at(arguments, *at))])
            }
            Expr::Calldata(from, length) => self.paid([slice(input, *from, *length)]),
            Expr::Windows(length) => {
                let windows = input.windows(*length as usize);
                self.paid(windows.map(|window| Some(window.to_vec())))
            }
            Expr::Any(kind) => self.paid(self.any(*kind).into_iter().map(Some)),
            Expr::Word(word) => self.paid([Some(bytes(*word))]),
            Expr::Bytes(bytes) => self.paid([Some(bytes.to_vec())]),
            Expr::Range(from, to) => self.paid((*from..*to).map(|n| Some(bytes(U256::from(n))))),
            Expr::Near(of, far) => {
                let centres = self.eval(of);
                let centres = centres.iter().filter_map(|value| word(value));
                self.paid(centres.flat_map(|centre| {
                    let first = centre.wrapping_sub(U256::from(*far));
                    (0..=2 * *far).map(move |n| Some(bytes(first.wrapping_add(U256::from(n)))))
                }))
            }
            Expr::First(of, length) => self.each(of, |value| {
                value.get(..*length as usize).map(<[u8]>::to_vec)
            }),
            Expr::Last(of, length) => self.each(of, |value| {
                let from = value.len().checked_sub(*length as usize)?;
                Some(value[from..].to_vec())
            }),
            Expr::Pad(of) => self.each(of, |value| {
                let zeros = 32_usize.checked_sub(value.len())?;
                Some([&vec![0; zeros], value].concat())
            }),
            Expr::Div(of, by) => self.each_word(of, |word| word / U256::from(*by)),
            Expr::Shr(of, bits) => self.each_word(of, |word| word >> usize::from(*bits)),
            Expr::Pack(all) => {
                let mut packed = vec![Value::new()];
                for part in all {
                    let parts = self.eval(part);
                    packed = self.paid(packed.iter().flat_map(|before| {
                        parts.iter().map(move |part| {
                            let fits = before.len() + part.len() <= LENGTH;
                            fits.then(|| [before.as_slice(), part].concat())
                        })
                    }));
                }
                packed
            }
            Expr::Keccak(of) => self.each(of, |value| Some(keccak256(value).to_vec())),
            Expr::OneOf(all) => {
                let mut values: Vec<Value> = all.iter().flat_map(|one| self.eval(one)).collect();
                values.sort_unstable();
                values.truncate(VALUES);
                values
            }
        };
        values.sort_unstable();
        values.dedup();
        values
    }
}

/// The bytes of a hash input of 32 bytes or more as a Slot Path.
fn preimage(value: &[u8]) -> Option<SlotPath> {
    let front = value.len().checked_sub(32)?;
    let (key, slot) = value.split_at(front);
    let start = SlotPath::slot(U256::from_be_slice(slot));
    Some(if key.is_empty() {
        start.deref()
    } else {
        extended(start, key, HashOrder::KeySlot)
    })
}

fn extended(path: SlotPath, key: &[u8], order: HashOrder) -> SlotPath {
    match word(key) {
        Some(key) => path.word_key(key, order),
        None => path.bytes_key(key, BytesKeyEnc::Raw, order),
    }
}

/// A level with its values, for one row.
enum Ready {
    Keys(HashOrder, Vec<Value>),
    Deref,
    Add(U256),
}

/// The slots of a block no place was found for, and what the recipes found.
struct Hunt<'a> {
    index: Index,
    /// Who wrote each slot.
    holders: BTreeMap<U256, Vec<Address>>,
    found: BTreeMap<U256, KeyHint>,
    /// What the recipe at work is for.
    accounts: &'a [Address],
    budget: &'a Budget,
}

impl Hunt<'_> {
    /// Keeps `path` for the slots after it that are looked for. `slot` is
    /// what it evaluates to.
    fn keep(&mut self, slot: &Lanes, path: impl Fn() -> SlotPath) {
        let Some(hash) = self.index.confirm(slot) else {
            return;
        };
        for position in self.index.reach(hash) {
            let slot = self.index.slot(position);
            let holds = |account: &Address| self.holders[&slot].contains(account);
            if !self.accounts.is_empty() && !self.accounts.iter().any(holds) {
                continue;
            }
            if !self.found.contains_key(&slot)
                && let Ok(hint) = KeyHint::new(slot, path().plus(slot - hash))
            {
                self.found.insert(slot, hint);
            }
        }
    }

    fn walk(&mut self, slot: U256, path: &SlotPath, levels: &[Ready]) {
        if !self.budget.pay(0) {
            return;
        }
        let Some((level, inner)) = levels.split_first() else {
            self.keep(&lanes(slot), || path.clone());
            return;
        };
        match level {
            Ready::Deref => self.walk(hash_slot(slot), &path.clone().deref(), inner),
            Ready::Add(n) => self.walk(slot.wrapping_add(*n), &path.clone().plus(*n), inner),
            Ready::Keys(order, keys) => {
                let all_words: Option<Vec<Lanes>> =
                    keys.iter().map(|key| Some(lanes(word(key)?))).collect();
                if inner.is_empty()
                    && let Some(words) = all_words
                {
                    // Nearly all of the work, so many are hashed at once.
                    let words = &words[..self.budget.pay_all(words.len())];
                    grid::map(*order, &[lanes(slot)], words, |_, key, hash| {
                        self.keep(hash, || extended(path.clone(), &keys[key], *order));
                    });
                    return;
                }
                for key in keys {
                    if !self.budget.pay(key.len()) {
                        return;
                    }
                    let enc = if key.len() == 32 {
                        KeyEnc::Word
                    } else {
                        KeyEnc::Raw
                    };
                    let slot = hash_key(slot, key, enc, *order);
                    self.walk(slot, &extended(path.clone(), key, *order), inner);
                }
            }
        }
    }

    fn try_row(&mut self, row: &Row<'_>, steps: &SlotSteps) {
        let levels: Vec<Ready> = steps
            .then
            .iter()
            .map(|level| match level {
                Level::Key(keys) => Ready::Keys(HashOrder::KeySlot, row.eval(keys)),
                Level::KeyAfter(keys) => Ready::Keys(HashOrder::SlotKey, row.eval(keys)),
                Level::Deref => Ready::Deref,
                Level::Add(n) => Ready::Add(U256::from(*n)),
            })
            .collect();
        let starts: Vec<SlotPath> = match &steps.from {
            Start::Slot(slots) => {
                let slots = row.eval(slots);
                let slots = slots.iter().filter_map(|value| word(value));
                slots.map(SlotPath::slot).collect()
            }
            Start::Erc7201(ids) => {
                let roots = ids.iter().cloned().map(Root::Erc7201);
                roots.map(SlotPath::at).collect()
            }
            Start::Keccak(ids) => {
                let roots = ids.iter().cloned().map(Root::Keccak);
                roots.map(SlotPath::at).collect()
            }
            Start::Preimage(values) => {
                let values = row.eval(values);
                values.iter().filter_map(|value| preimage(value)).collect()
            }
        };
        for start in starts {
            if !self.budget.pay(0) {
                return;
            }
            self.walk(start.eval(), &start, &levels);
        }
    }
}

/// The recipes a block is searched with: those that name an account or an
/// event first, then by name. A write one of them placed is not looked for
/// again, so the wide ones only see what is left.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Recipes {
    recipes: Vec<Recipe>,
}

impl Recipes {
    /// How many there can be in one set.
    pub const MOST: usize = 256;

    /// A set of recipes. Of two that reach one slot the first gives its
    /// hint, and the order they are given in here never shows.
    pub fn new(mut recipes: Vec<Recipe>) -> Result<Self, RecipeError> {
        if recipes.len() > Self::MOST {
            return Err(RecipeError::TooMany(recipes.len()));
        }
        recipes.sort_by(|a, b| a.name.cmp(&b.name));
        if let Some(pair) = recipes.windows(2).find(|pair| pair[0].name == pair[1].name) {
            return Err(RecipeError::Twice(pair[0].name.clone()));
        }
        recipes.sort_by_key(Recipe::is_wide);
        Ok(Self { recipes })
    }

    /// The recipes, in the order they are tried.
    pub fn recipes(&self) -> &[Recipe] {
        &self.recipes
    }

    /// The places the recipes find for `slots`, which are written slots of
    /// the block that nothing else gave a place.
    pub(crate) fn hints(
        &self,
        input: &BlockInput,
        keys: &Keys,
        slots: &[(Address, U256)],
    ) -> HintSet {
        if self.recipes.is_empty() || slots.is_empty() {
            return HintSet::default();
        }
        let mut holders: BTreeMap<U256, Vec<Address>> = BTreeMap::new();
        for (account, slot) in slots {
            holders.entry(*slot).or_default().push(*account);
        }
        // By transaction: the ones it wrote.
        let mut wrote: BTreeMap<u32, Vec<(Address, U256)>> = BTreeMap::new();
        for account in input.change_list().accounts() {
            for slot in &account.storage_changes {
                let open = holders.get(&slot.slot);
                if !open.is_some_and(|holders| holders.contains(&account.address)) {
                    continue;
                }
                for change in &slot.changes {
                    let position = change.block_access_index.0.checked_sub(1);
                    if let Some(position) = position.and_then(|at| u32::try_from(at).ok()) {
                        wrote
                            .entry(position)
                            .or_default()
                            .push((account.address, slot.slot));
                    }
                }
            }
        }
        let budget = Budget {
            block: Cell::new(BLOCK_WORK),
            recipe: Cell::new(0),
        };
        let mut hunt = Hunt {
            index: Index::new(holders.keys().copied().collect()),
            holders,
            found: BTreeMap::new(),
            accounts: &[],
            budget: &budget,
        };
        for recipe in &self.recipes {
            hunt.accounts = &recipe.accounts;
            budget.recipe.set(RECIPE_WORK);
            let is_for =
                |account: &Address| recipe.accounts.is_empty() || recipe.accounts.contains(account);
            for (position, slots) in &wrote {
                let Some(tx) = input.txs().get(*position as usize) else {
                    continue;
                };
                let accounts: Vec<Address> = slots
                    .iter()
                    .filter(|(account, slot)| is_for(account) && !hunt.found.contains_key(slot))
                    .map(|(account, _)| *account)
                    .collect();
                if accounts.is_empty() {
                    continue;
                }
                let row = |log| Row {
                    budget: &budget,
                    keys,
                    position: *position,
                    tx,
                    log,
                };
                let starts = |log: &&Log| {
                    accounts.contains(&log.address)
                        && recipe.events.iter().any(|event| match event {
                            Topic::Of(topic) => log.topics.first() == Some(topic),
                            Topic::Every => true,
                        })
                };
                let rows: Vec<Row<'_>> = if recipe.events.is_empty() {
                    vec![row(None)]
                } else {
                    tx.logs
                        .iter()
                        .filter(starts)
                        .map(|log| row(Some(log)))
                        .collect()
                };
                for row in &rows {
                    for steps in &recipe.slots {
                        if budget.is_spent() {
                            break;
                        }
                        hunt.try_row(row, steps);
                    }
                }
            }
        }
        HintSet::new(hunt.found.into_values().collect())
    }
}
