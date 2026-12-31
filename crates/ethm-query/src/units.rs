//! Which token an integer is an amount of.
//!
//! The rules are data in `rules/units.json`, by the signature of a function or
//! an event. An integer that no rule speaks of stays the integer it is: digits
//! that were moved by a guess look like an answer.

use std::collections::BTreeMap;

use alloy_json_abi::Event;
use alloy_primitives::{Address, B256, Bytes, FixedBytes, U256, U512, keccak256};
use ethm_providers::ContractCall;
use ethm_views::Value;
use serde::Deserialize;

use crate::{
    amount::{Amount, Price, Token},
    answer::{Reading, Shown},
};

const BUILT_IN: &str = include_str!("../rules/units.json");

/// `poolKeys(bytes25)` of the contract that hands out Uniswap v4 positions. It
/// knows a pool that somebody ever added liquidity to through it.
const POOL_KEYS: [u8; 4] = [0x86, 0xb6, 0xbe, 0x7d];
/// The Label of that contract.
pub(crate) const POSITIONS: &str = "UniswapV4PositionManager";

/// Which token something is an amount of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Source {
    /// The contract itself.
    Own,
    /// The one that a function of the contract names, by its selector.
    Asked([u8; 4]),
    /// The first or the second of the Uniswap v4 pool in the first value.
    OfPool(usize),
}

/// What the rules say of one function or event.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Rule {
    amounts: Vec<(usize, Source)>,
    price: Option<(usize, Source, Source)>,
    only: Option<String>,
    /// Whether its amounts are allowances. What one allows can be more than
    /// there is, so they have no sum.
    allows: bool,
}

/// The Unit Rules.
#[derive(Clone, Debug)]
pub struct UnitRules {
    functions: BTreeMap<[u8; 4], Rule>,
    /// By the first topic, and how many topics there are. Two standards have
    /// one `Transfer`, and only that tells them apart.
    events: BTreeMap<(B256, usize), (Event, Rule)>,
}

/// Bytes that are not Unit Rules.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("not unit rules: {0}")]
pub struct UnitRulesError(String);

impl Default for UnitRules {
    fn default() -> Self {
        Self::parse(BUILT_IN.as_bytes()).expect("a test reads the file in the program")
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    units: u32,
    functions: Vec<Written>,
    events: Vec<Written>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Written {
    #[serde(rename = "about")]
    _about: String,
    signature: String,
    #[serde(default)]
    amounts: BTreeMap<usize, String>,
    #[serde(default)]
    price: BTreeMap<usize, (String, String)>,
    only: Option<String>,
    #[serde(default)]
    allows: bool,
}

impl UnitRules {
    /// Reads a rule file. A rule this build does not know is refused.
    pub fn parse(json: &[u8]) -> Result<Self, UnitRulesError> {
        let file: File =
            serde_json::from_slice(json).map_err(|error| UnitRulesError(error.to_string()))?;
        if file.units != 1 {
            return Err(UnitRulesError(format!(
                "`units` must be 1, found {}",
                file.units
            )));
        }
        let mut rules = Self {
            functions: BTreeMap::new(),
            events: BTreeMap::new(),
        };
        let twice = |signature: &str| UnitRulesError(format!("{signature} is there twice"));
        for written in file.functions {
            let hash = keccak256(&written.signature);
            let selector = [hash[0], hash[1], hash[2], hash[3]];
            if rules.functions.insert(selector, written.rule()?).is_some() {
                return Err(twice(&written.signature));
            }
        }
        for written in file.events {
            let event = Event::parse(&written.signature)
                .map_err(|_| UnitRulesError(format!("{} is no event", written.signature)))?;
            let topics = 1 + event.inputs.iter().filter(|it| it.indexed).count();
            let key = (event.selector(), topics);
            let rule = written.rule()?;
            if rules.events.insert(key, (event, rule)).is_some() {
                return Err(twice(&written.signature));
            }
        }
        Ok(rules)
    }

    /// The rule for a function, by its selector.
    pub(crate) fn of_function(&self, selector: FixedBytes<4>) -> Option<&Rule> {
        self.functions.get(&selector.0)
    }

    /// The events of the standards.
    pub(crate) fn events(&self) -> impl Iterator<Item = &Event> {
        self.events.values().map(|(event, _)| event)
    }

    /// The event of a standard that a log is, with its rule.
    pub(crate) fn of_event(&self, topics: &[B256]) -> Option<&(Event, Rule)> {
        self.events.get(&(*topics.first()?, topics.len()))
    }
}

impl Written {
    fn rule(&self) -> Result<Rule, UnitRulesError> {
        let source = |text: &str| match text {
            "self" => Ok(Source::Own),
            "currency0 of pool" => Ok(Source::OfPool(0)),
            "currency1 of pool" => Ok(Source::OfPool(1)),
            function if function.ends_with("()") => {
                let hash = keccak256(function);
                Ok(Source::Asked([hash[0], hash[1], hash[2], hash[3]]))
            }
            other => Err(UnitRulesError(format!("{other} says no token"))),
        };
        let amounts = self.amounts.iter();
        let amounts = amounts.map(|(at, text)| Ok((*at, source(text)?)));
        let mut prices = self.price.iter();
        let price = prices
            .next()
            .map(|(at, (one, other))| Ok((*at, source(one)?, source(other)?)))
            .transpose()?;
        if prices.next().is_some() {
            return Err(UnitRulesError(format!("{} has two prices", self.signature)));
        }
        Ok(Rule {
            amounts: amounts.collect::<Result<_, _>>()?,
            price,
            only: self.only.clone(),
            allows: self.allows,
        })
    }
}

/// The contract that a rule is applied to.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Place<'a> {
    /// The contract.
    pub(crate) contract: Address,
    /// The Label it has.
    pub(crate) label: Option<&'a str>,
    /// The contract with the Label [`POSITIONS`] on this chain.
    pub(crate) positions: Option<Address>,
    /// The word that names a pool, for a rule that needs one.
    pub(crate) pool: Option<B256>,
}

impl Place<'_> {
    /// The token of a source, when nobody has to be asked.
    fn known(&self, source: Source) -> Option<Address> {
        (source == Source::Own).then_some(self.contract)
    }

    /// Whom to ask for the token of a source, and which word of the answer it
    /// is.
    fn question(&self, source: Source) -> Option<(ContractCall, usize)> {
        match source {
            Source::Own => None,
            Source::Asked(selector) => {
                let data = Bytes::copy_from_slice(&selector);
                Some((ContractCall::new(self.contract, data), 0))
            }
            Source::OfPool(which) => {
                let mut data = POOL_KEYS.to_vec();
                data.extend_from_slice(&self.pool?[..25]);
                data.extend_from_slice(&[0; 7]);
                Some((ContractCall::new(self.positions?, data), which))
            }
        }
    }
}

impl Rule {
    /// Which tokens it speaks of. One can be there twice.
    pub(crate) fn sources(&self) -> impl Iterator<Item = Source> {
        let of_price = self.price.iter().flat_map(|(_, one, other)| [*one, *other]);
        self.amounts
            .iter()
            .map(|(_, source)| *source)
            .chain(of_price)
    }

    /// Whether the rule speaks of this contract at all.
    fn holds(&self, place: &Place<'_>) -> bool {
        self.only
            .as_deref()
            .is_none_or(|label| place.label == Some(label))
    }

    /// Which values are amounts, and of which token each.
    pub(crate) fn amounts(&self, place: &Place<'_>) -> impl Iterator<Item = (usize, Source)> {
        let holds = self.holds(place);
        self.amounts.iter().filter(move |_| holds).copied()
    }

    /// Whether its amounts can be added up.
    pub(crate) fn has_sums(&self) -> bool {
        !self.allows
    }

    /// Whether the tokens are those of a pool, and not of the contract.
    pub(crate) fn is_of_pool(&self) -> bool {
        self.sources().any(|it| matches!(it, Source::OfPool(_)))
    }

    /// The tokens it needs that are known already.
    pub(crate) fn tokens(&self, place: &Place<'_>) -> Vec<Address> {
        if !self.holds(place) {
            return Vec::new();
        }
        self.sources().filter_map(|it| place.known(it)).collect()
    }

    /// What has to be asked to know the others.
    pub(crate) fn questions(&self, place: &Place<'_>) -> Vec<ContractCall> {
        if !self.holds(place) {
            return Vec::new();
        }
        let asked = self.sources().filter_map(|it| place.question(it));
        let mut asked: Vec<ContractCall> = asked.map(|(call, _)| call).collect();
        asked.dedup();
        asked
    }

    /// The tokens that those questions were answered with, each with its
    /// question.
    pub(crate) fn named(
        &self,
        place: &Place<'_>,
        answer: &dyn Fn(&ContractCall) -> Option<Bytes>,
    ) -> Vec<(ContractCall, Address)> {
        if !self.holds(place) {
            return Vec::new();
        }
        let asked = self.sources().filter_map(|it| place.question(it));
        asked
            .filter_map(|(call, word)| {
                let token = address_in(&answer(&call)?, word)?;
                Some((call, token))
            })
            .collect()
    }

    /// Says what each integer stands for. `answer` gives what a question was
    /// answered with, and `token` what is known of a token.
    pub(crate) fn read(
        &self,
        place: &Place<'_>,
        values: &mut [Shown],
        answer: &dyn Fn(&ContractCall) -> Option<Bytes>,
        token: &dyn Fn(Address) -> Option<Token>,
    ) {
        if !self.holds(place) {
            return;
        }
        let of = |source: Source| {
            let address = place.known(source).or_else(|| {
                let (call, word) = place.question(source)?;
                address_in(&answer(&call)?, word)
            })?;
            token(address)
        };
        for (at, source) in &self.amounts {
            if let Some(shown) = values.get_mut(*at)
                && let Some(token) = of(*source)
            {
                shown.scale(token);
            }
        }
        if let Some((at, one, other)) = &self.price
            && let Some(shown) = values.get_mut(*at)
            && let Value::Uint(root) = shown.value
            && let (Some(token0), Some(token1)) = (of(*one), of(*other))
        {
            shown.reading = Price::from_sqrt(root, &token0, &token1).map(Reading::Price);
        }
    }
}

/// The address in a word of an answer. A pool that a contract does not know
/// has two empty ones, so all that can be the chain's own coin is the first of
/// two.
pub(crate) fn address_in(answer: &[u8], word: usize) -> Option<Address> {
    let at = |word: usize| {
        let bytes = answer.get(word * 32..word * 32 + 32)?;
        let word = B256::from_slice(bytes);
        word[..12]
            .iter()
            .all(|byte| *byte == 0)
            .then(|| Address::from_word(word))
    };
    let address = at(word)?;
    let is_native = word == 0 && at(1).is_some_and(|other| !other.is_zero());
    (!address.is_zero() || is_native).then_some(address)
}

impl Shown {
    /// Makes an integer an amount of a token. Nothing else can be one.
    pub(crate) fn scale(&mut self, token: Token) -> bool {
        let (raw, negative) = match &self.value {
            Value::Uint(raw) => (*raw, false),
            Value::Int(value) => (value.unsigned_abs(), value.is_negative()),
            _ => return false,
        };
        self.reading = Some(Reading::Amount(Amount {
            raw: U512::from(raw),
            negative,
            token,
        }));
        true
    }
}

/// Reads the word that a token's `decimals()` gave.
pub(crate) fn decimals(answer: &[u8]) -> Option<U256> {
    (answer.len() == 32).then(|| U256::from_be_slice(answer))
}

#[cfg(test)]
mod tests {
    use alloy_primitives::{I256, address};

    use super::*;

    const POOL: Address = Address::repeat_byte(0x11);
    const ONE: Address = Address::repeat_byte(0x01);
    const TWO: Address = Address::repeat_byte(0x02);

    fn place(label: Option<&str>) -> Place<'_> {
        Place {
            contract: POOL,
            label,
            positions: Some(Address::repeat_byte(0x99)),
            pool: Some(B256::repeat_byte(0xab)),
        }
    }

    fn uint(value: u64) -> Shown {
        Shown {
            name: String::new(),
            value: Value::Uint(U256::from(value)),
            reading: None,
        }
    }

    fn token(address: Address) -> Option<Token> {
        (address != TWO).then(|| Token {
            address,
            decimals: 6,
            symbol: String::new(),
        })
    }

    fn selector(signature: &str) -> FixedBytes<4> {
        FixedBytes::from_slice(&keccak256(signature)[..4])
    }

    #[test]
    fn the_built_in_rules_can_be_read() {
        let rules = UnitRules::default();
        assert!(rules.of_function(selector("balanceOf(address)")).is_some());
        assert_eq!(rules.of_function(selector("nonces(address)")), None);
        assert_eq!(POOL_KEYS, selector("poolKeys(bytes25)").0);
        for wrong in [
            r#"{"units":2,"functions":[],"events":[]}"#,
            r#"{"units":1,"functions":[{"about":"","signature":"a()","amounts":{"0":"mine"}}],"events":[]}"#,
            r#"{"units":1,"functions":[],"events":[{"about":"","signature":"a"}]}"#,
            r#"{"units":1,"functions":[],"events":[],"guesses":[]}"#,
        ] {
            assert!(UnitRules::parse(wrong.as_bytes()).is_err(), "{wrong}");
        }
    }

    /// One signature, and only the number of topics says whether the last
    /// field is an amount or the number of an item.
    #[test]
    fn the_transfer_of_an_item_is_no_amount() {
        let rules = UnitRules::default();
        let transfer = keccak256("Transfer(address,address,uint256)");
        let (_, amount) = rules.of_event(&[transfer; 3]).unwrap();
        let (_, item) = rules.of_event(&[transfer; 4]).unwrap();
        assert_eq!(amount.tokens(&place(None)), [POOL]);
        assert_eq!(item.tokens(&place(None)), Vec::<Address>::new());
        assert!(rules.of_event(&[transfer; 2]).is_none());
    }

    #[test]
    fn each_reserve_is_an_amount_of_its_own_token() {
        let rules = UnitRules::default();
        let rule = rules.of_function(selector("getReserves()")).unwrap();
        let questions = rule.questions(&place(None));
        assert_eq!(questions.len(), 2);
        let answer = |call: &ContractCall| {
            let is_first = call == &questions[0];
            Some(Bytes::from(
                if is_first { ONE } else { TWO }.into_word().to_vec(),
            ))
        };
        let mut values = [uint(5_000_000), uint(7), uint(1_700_000_000)];
        rule.read(&place(None), &mut values, &answer, &token);
        let Some(Reading::Amount(amount)) = &values[0].reading else {
            panic!("{values:?}");
        };
        assert_eq!((amount.scaled().as_str(), amount.token.address), ("5", ONE));
        // The other token says no decimals, and nothing speaks of the time.
        assert_eq!((&values[1].reading, &values[2].reading), (&None, &None));
    }

    #[test]
    fn a_deposit_is_an_amount_only_where_the_rule_holds() {
        let rules = UnitRules::default();
        let topics = [keccak256("Deposit(address,uint256)"), B256::ZERO];
        let (_, rule) = rules.of_event(&topics).unwrap();
        assert_eq!(rule.tokens(&place(Some("WETH"))), [POOL]);
        assert_eq!(rule.tokens(&place(None)), Vec::<Address>::new());
        let mut values = [uint(1), uint(2)];
        rule.read(&place(Some("Vault")), &mut values, &|_| None, &token);
        assert_eq!(values[1].reading, None);
    }

    #[test]
    fn a_pool_that_nobody_knows_has_no_tokens() {
        let weth = address!("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2");
        let words = |one: Address, other: Address| {
            [one.into_word().to_vec(), other.into_word().to_vec()].concat()
        };
        let unknown = words(Address::ZERO, Address::ZERO);
        assert_eq!(
            (address_in(&unknown, 0), address_in(&unknown, 1)),
            (None, None)
        );
        let native = words(Address::ZERO, weth);
        assert_eq!(address_in(&native, 0), Some(Address::ZERO));
        assert_eq!(address_in(&native, 1), Some(weth));
        assert_eq!(address_in(&[0xff; 32], 0), None);
        assert_eq!(address_in(&[], 0), None);
    }

    #[test]
    fn only_an_integer_can_be_an_amount() {
        let mut less = Shown {
            value: Value::Int(I256::MINUS_ONE),
            ..uint(0)
        };
        assert!(less.scale(token(ONE).unwrap()));
        let Some(Reading::Amount(amount)) = less.reading else {
            panic!("no amount");
        };
        assert_eq!(amount.scaled(), "-0.000001");
        let mut yes = Shown {
            value: Value::Bool(true),
            ..uint(0)
        };
        assert!(!yes.scale(token(ONE).unwrap()));
    }
}
