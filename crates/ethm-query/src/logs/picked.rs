//! Which logs a question is about, and what a node is asked for to have them.

use std::collections::{BTreeMap, BTreeSet};

use alloy_json_abi::{Event, EventParam, Param};
use alloy_primitives::{Address, B256, keccak256};
use ethm_providers::{LogFilter, NameProvider, Resolution, Resolved};
use ethm_views::{Value, written};

use super::{Heard, LogsAsked};
use crate::{
    engine::{Command, QueryError},
    target::Target,
};

/// The events that a question is about.
pub(super) struct Meant {
    pub(super) events: Vec<Event>,
    /// Whether the question names one. Without that these are only all that is
    /// known.
    is_named: bool,
}

/// The logs that a question is about.
pub(super) struct Picked {
    /// What a node is asked for.
    pub(super) filters: Vec<LogFilter>,
    pub(super) meant: Meant,
    /// What has to hold of each log besides.
    clauses: Vec<Clause>,
    involving: Option<Address>,
}

/// A value that a field has to have, for each type the field has in some event.
struct Clause {
    field: String,
    by_type: BTreeMap<String, Match>,
}

struct Match {
    value: Value,
    /// The topic that an indexed field with this value has.
    topic: B256,
}

fn is_hashed(ty: &str) -> bool {
    ty.ends_with(']') || matches!(ty, "string" | "bytes" | "tuple")
}

/// The types of the fields of an event, for one who has to write it out.
pub(super) fn fields_of(events: &[Event]) -> String {
    let names = events.iter().flat_map(|it| &it.inputs);
    let names: BTreeSet<&str> = names.map(|it| it.name.as_str()).collect();
    let names: Vec<&str> = names.into_iter().filter(|it| !it.is_empty()).collect();
    names.join(", ")
}

/// The topic at which an event has an indexed field.
fn topic_of(event: &Event, at: usize) -> Option<usize> {
    let input = event.inputs.get(at)?;
    let before = event.inputs[..at].iter().filter(|it| it.indexed).count();
    input.indexed.then_some(before + 1)
}

impl Picked {
    /// Whether a log is one of them. A node was asked for no less than these,
    /// and not every condition can be asked of one.
    pub(super) fn has(&self, it: &Heard) -> bool {
        let is_named = |account: Address| {
            let word = account.into_word();
            let is_account = |at: usize| match &it.event {
                Some((event, _)) => {
                    let mut inputs = event.inputs.iter().enumerate();
                    inputs.any(|(n, input)| input.ty == "address" && topic_of(event, n) == Some(at))
                }
                None => true,
            };
            let mut topics = it.log.topics.iter().enumerate().skip(1);
            topics.any(|(at, topic)| *topic == word && is_account(at))
        };
        self.clauses.iter().all(|clause| clause.fits(it)) && self.involving.is_none_or(is_named)
    }
}

impl Clause {
    fn fits(&self, heard: &Heard) -> bool {
        let Some((event, _)) = &heard.event else {
            return false;
        };
        let Some((at, shown)) = heard.place(&self.field).zip(heard.field(&self.field)) else {
            return false;
        };
        let input = &event.inputs[at];
        let Some(wanted) = self.by_type.get(&*input.selector_type()) else {
            return false;
        };
        match input.indexed && is_hashed(&input.ty) {
            true => shown.value == Value::Bytes(wanted.topic.0.into()),
            false => shown.value == wanted.value,
        }
    }

    /// The topic it asks for in an event.
    fn topic(&self, event: &Event) -> Option<(usize, B256)> {
        let at = event.inputs.iter().position(|it| it.name == self.field)?;
        let wanted = self.by_type.get(&*event.inputs[at].selector_type())?;
        Some((topic_of(event, at)?, wanted.topic))
    }
}

/// The filters that ask a node for no more than is needed: one, or one for each
/// place where an indexed field can name an account.
fn filters(
    contracts: &[Address],
    meant: &Meant,
    clauses: &[Clause],
    involving: Option<Address>,
) -> Vec<LogFilter> {
    let mut topics: Vec<Vec<B256>> = vec![Vec::new()];
    if meant.is_named {
        let hashes: BTreeSet<B256> = meant.events.iter().map(Event::selector).collect();
        topics[0] = hashes.into_iter().collect();
        for clause in clauses {
            let asked: Vec<_> = meant.events.iter().map(|it| clause.topic(it)).collect();
            // It is a topic of the filter only where it is one of every event.
            if let Some(Some((at, topic))) = asked.first()
                && asked.iter().all(|it| *it == Some((*at, *topic)))
            {
                topics.resize(topics.len().max(at + 1), Vec::new());
                topics[*at] = vec![*topic];
            }
        }
    }
    let filter = |mut topics: Vec<Vec<B256>>| {
        while topics.last().is_some_and(Vec::is_empty) {
            topics.pop();
        }
        LogFilter {
            addresses: contracts.to_vec(),
            topics,
        }
    };
    let Some(account) = involving else {
        return vec![filter(topics)];
    };
    // An ABI need not have every event that a contract emits, so without the name
    // of one an account can be anywhere.
    let places: BTreeSet<usize> = match meant.is_named {
        false => (1..=3).collect(),
        true => {
            let of = |event: &Event| {
                let is_address = |at: &usize| event.inputs[*at].ty == "address";
                let places = (0..event.inputs.len()).filter(is_address);
                places
                    .filter_map(|at| topic_of(event, at))
                    .collect::<Vec<_>>()
            };
            meant.events.iter().flat_map(of).collect()
        }
    };
    let word = account.into_word();
    places
        .into_iter()
        .filter_map(|at| {
            let mut topics = topics.clone();
            topics.resize(topics.len().max(at + 1), Vec::new());
            if !topics[at].is_empty() && topics[at] != [word] {
                return None;
            }
            topics[at] = vec![word];
            Some(filter(topics))
        })
        .collect()
}

impl Command<'_> {
    /// Which logs a question is about, by what is known of the contracts.
    pub(super) fn picked(
        &mut self,
        contracts: &[Address],
        event: Option<&str>,
        asked: &LogsAsked,
    ) -> Result<Picked, QueryError> {
        let meant = self.events_meant(contracts, event)?;
        let mut clauses = Vec::new();
        for (field, value) in &asked.fields {
            clauses.push(self.clause(&meant, field, value)?);
        }
        let involving = asked.involving.as_deref();
        let involving = involving.map(|it| self.address(it)).transpose()?;
        let involving = involving.map(|it| it.address);
        Ok(Picked {
            filters: filters(contracts, &meant, &clauses, involving),
            meant,
            clauses,
            involving,
        })
    }

    /// Reads the contracts of a question and the event after them.
    pub(super) fn contracts_and_event(
        &mut self,
        what: &[String],
    ) -> Result<(Vec<Resolved>, Option<String>), QueryError> {
        let mut words: Vec<&String> = what.iter().collect();
        let is_event = |text: &str| {
            let is_label = |name: &str| {
                let found = self.engine.labels.resolve(name, self.at);
                matches!(found, Ok(Resolution::Found(_)))
            };
            text.contains('(')
                || matches!(Target::read(text), Ok(Target::Label(name)) if !is_label(&name))
        };
        let event = words.pop_if(|it| is_event(it)).cloned();
        let mut contracts = Vec::new();
        for word in words {
            let resolved = self.address(word)?;
            let is_new = |it: &Resolved| it.address != resolved.address;
            if contracts.iter().all(is_new) {
                contracts.push(resolved);
            }
        }
        Ok((contracts, event))
    }

    /// The events that are meant: by the ABIs of the contracts, by a standard,
    /// or as they were written out.
    fn events_meant(
        &mut self,
        contracts: &[Address],
        event: Option<&str>,
    ) -> Result<Meant, QueryError> {
        let known: Vec<_> = contracts
            .iter()
            .filter_map(|it| self.contract(*it))
            .collect();
        let abis = known.iter().filter_map(|it| it.abi());
        let of_abis: Vec<Event> = abis.flat_map(|(abi, _)| abi.events().cloned()).collect();
        let Some(event) = event else {
            return Ok(Meant {
                events: of_abis,
                is_named: false,
            });
        };
        let named = |events: Vec<Event>| Meant {
            events,
            is_named: true,
        };
        if event.contains('(') {
            let read = Event::parse(event).map_err(|_| {
                QueryError::Usage(format!(
                    "`{event}` is not an event: write it as `Transfer(address indexed from, address indexed to, uint256 value)`"
                ))
            })?;
            let is_it = |it: &Event| it.selector() == read.selector();
            let mut events: Vec<Event> = of_abis.into_iter().filter(is_it).collect();
            if events.is_empty() {
                events.extend(self.engine.units.events().filter(|it| is_it(it)).cloned());
            }
            if events.is_empty() {
                self.written.push(read.clone());
                events.push(read);
            }
            return Ok(named(events));
        }
        let pick = |all: &[Event], is_it: &dyn Fn(&str) -> bool| -> Vec<Event> {
            all.iter().filter(|it| is_it(&it.name)).cloned().collect()
        };
        let of_standards: Vec<Event> = self.engine.units.events().cloned().collect();
        let exact = |name: &str| name == event;
        let like = |name: &str| name.eq_ignore_ascii_case(event);
        for all in [&of_abis, &of_standards] {
            for is_it in [&exact as &dyn Fn(&str) -> bool, &like] {
                let found = pick(all, is_it);
                if !found.is_empty() {
                    return Ok(named(found));
                }
            }
        }
        let names: BTreeSet<&str> = of_abis.iter().map(|it| it.name.as_str()).collect();
        let names: Vec<&str> = names.into_iter().collect();
        Err(QueryError::Usage(match names.is_empty() {
            true => format!(
                "`{event}` is no label here, and no ABI has an event with that name: write the event out, such as `Transfer(address indexed from, address indexed to, uint256 value)`"
            ),
            false => format!(
                "`{event}` is no label and no event here. The events are {}",
                names.join(", ")
            ),
        }))
    }

    fn clause(&mut self, meant: &Meant, field: &str, text: &str) -> Result<Clause, QueryError> {
        let inputs = meant.events.iter().flat_map(|it| &it.inputs);
        let inputs: Vec<&EventParam> = inputs.filter(|it| it.name == field).collect();
        if inputs.is_empty() {
            let fields = fields_of(&meant.events);
            return Err(QueryError::Usage(match fields.is_empty() {
                true => format!(
                    "no ABI says which event has a field `{field}`: write the event out with its fields"
                ),
                false => format!("no event here has a field `{field}`. The fields are {fields}"),
            }));
        }
        let mut by_type = BTreeMap::new();
        let mut problem = None;
        for input in inputs {
            let ty = input.selector_type().into_owned();
            if by_type.contains_key(&ty) {
                continue;
            }
            let param = Param {
                ty: input.ty.clone(),
                name: input.name.clone(),
                components: input.components.clone(),
                internal_type: None,
            };
            let mut stopped = None;
            let mut names = |name: &str| {
                let found = self.address(name).map(|it| it.address);
                found.map_err(|error| {
                    let words = error.to_string();
                    stopped = Some(error);
                    words
                })
            };
            let read = written(&param, text, &mut names);
            if let Some(error) = stopped {
                return Err(error);
            }
            match read {
                Ok((value, words)) => {
                    let topic = match &value {
                        Value::String(text) => keccak256(text),
                        Value::Bytes(bytes) if ty == "bytes" => keccak256(bytes),
                        _ if input.indexed && is_hashed(&ty) => {
                            return Err(QueryError::Usage(format!(
                                "`{field}` is a {ty}, which a log has only the hash of"
                            )));
                        }
                        _ => words.get(..32).map(B256::from_slice).unwrap_or_default(),
                    };
                    by_type.insert(ty, Match { value, topic });
                }
                Err(_) => {
                    problem = Some(format!("`{text}` is not a {ty}, which `{field}` is"));
                }
            }
        }
        match problem.filter(|_| by_type.is_empty()) {
            Some(problem) => Err(QueryError::Usage(problem)),
            None => Ok(Clause {
                field: field.into(),
                by_type,
            }),
        }
    }
}
