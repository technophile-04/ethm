//! `call`: what functions of contracts return, all at one block.

use alloy_primitives::{Address, B256};
use ethm_providers::{Called as Said, ContractCall, RpcFailure, StateQuery};
use ethm_views::{Function as Abi, Outcome, Value, ViewCall, ViewSpec, function, split};
use serde::{Deserialize, Serialize};

use crate::{
    amount::Token,
    answer::{Answer, Called, Data, Reading, Returned, Shown, Wrong},
    decode,
    engine::{Command, HandleError, Meant, QueryError, error_of},
    known::Questions,
    target::Target,
    units::Rule,
};

/// One call as it was written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallText {
    /// The contract, or a handle of a View such as `@v1`, which has the rest.
    pub target: String,
    /// The function and its arguments.
    pub function: Option<Function>,
}

/// A function as it was written, with its arguments.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Function {
    /// Its name, or `name(types)(returns)`.
    pub signature: String,
    /// The arguments as text.
    pub args: Vec<String>,
}

/// Several calls, and what holds for all of them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Calls {
    /// The calls.
    pub calls: Vec<CallText>,
    /// Who calls.
    pub from: Option<String>,
    /// Outputs, each with the token it is an amount of.
    pub units: Vec<(String, String)>,
}

impl CallText {
    /// Reads a line of a batch: the contract, the function and its arguments,
    /// with spaces between them.
    pub fn read(line: &str) -> Result<Self, String> {
        let words = split(line.trim(), char::is_whitespace)
            .ok_or_else(|| format!("a bracket or a quote is left open in `{line}`"))?;
        let mut words = words
            .into_iter()
            .filter(|it| !it.is_empty())
            .map(str::to_owned);
        let target = words.next().ok_or("there is no call in an empty line")?;
        let function = words.next().map(|signature| Function {
            signature,
            args: words.collect(),
        });
        Ok(Self { target, function })
    }

    /// The calls of a batch, one on each line. An empty line and one that
    /// starts with `#` are none.
    pub fn read_all(text: &str) -> Result<Vec<Self>, String> {
        let lines = text.lines().map(str::trim);
        lines
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(Self::read)
            .collect()
    }
}

/// A call on its way to an answer.
struct Pending {
    contract: Option<Address>,
    /// What to run, or why nothing is.
    made: Result<Made, Wrong>,
}

struct Made {
    view: ViewCall,
    /// Whose ABI gave the types it returns. None when the question did.
    origin: Option<ethm_providers::NameOrigin>,
    /// Its place among the questions.
    at: usize,
}

/// The function that is meant, before its contract is known.
enum Meaning {
    /// Everything about it.
    View(ViewCall),
    /// Its text.
    Text(Function),
}

fn wrong(problem: impl ToString) -> Wrong {
    Wrong {
        is_usage: true,
        problem: problem.to_string(),
    }
}

impl QueryError {
    /// The same as the reason why one call of several has no answer. What
    /// takes the answer from all of them stays an error.
    fn of_one(self, calls: usize) -> Result<Wrong, Self> {
        match self {
            // There are no others that it has to leave alone.
            other if calls == 1 => Err(other),
            Self::Usage(problem) => Ok(wrong(problem)),
            Self::NoAddress(problem) => Ok(Wrong {
                is_usage: false,
                problem,
            }),
            Self::Handle(HandleError::Wrong(problem)) => Ok(wrong(problem)),
            other => Err(other),
        }
    }
}

impl Command<'_> {
    pub(crate) fn call(mut self, asked: &Calls) -> Result<Answer, QueryError> {
        if asked.calls.is_empty() {
            return Err(QueryError::Usage("there is no call to make".into()));
        }
        let from = asked.from.as_deref();
        let from = from
            .map(|it| self.address(it))
            .transpose()?
            .map(|it| it.address);
        let mut units = Vec::new();
        for (output, token) in &asked.units {
            units.push((output.clone(), self.unit(token)?));
        }

        let mut meant = Vec::new();
        for call in &asked.calls {
            let it = match self.meant(call) {
                Ok(it) => Ok(it),
                Err(error) => Err(error.of_one(asked.calls.len())?),
            };
            meant.push(it);
        }
        let contracts: Vec<Address> = meant.iter().flatten().map(|(it, _)| *it).collect();
        // The types of a function that was only named are in its ABI. When all
        // are written out, what is at the addresses can come beside the answer.
        let is_whole = |it: &(Address, Meaning)| match &it.1 {
            Meaning::View(_) => true,
            Meaning::Text(text) => {
                Abi::parse(&text.signature).is_ok_and(|it| !it.outputs.is_empty())
            }
        };
        if !meant.iter().flatten().all(is_whole) {
            self.learn(&contracts)?;
        }
        let calls = self.settled(|command| {
            // Nothing is asked here, unless a contract changed.
            if !meant.iter().flatten().all(is_whole) {
                command.learn(&contracts)?;
            }
            command.answered(&meant, &contracts, from, &units)
        })?;
        for (output, _) in &units {
            let is_there = |shown: &Shown| shown.name == *output;
            let has = |it: &Called| matches!(&it.returned, Returned::Values(all) if all.iter().any(is_there));
            let returned = |it: &Called| matches!(it.returned, Returned::Values(_));
            if calls.iter().any(returned) && !calls.iter().any(has) {
                return Err(QueryError::Usage(format!(
                    "no call here returns `{output}`: --unit takes the name of an output, or its place from 0"
                )));
            }
        }
        let round_trips = (!self.asked_ens).then(|| self.rpc.round_trips());
        let names = calls.iter().flat_map(Called::names).collect();
        Ok(self.finish(Data::Calls { calls, round_trips }, names))
    }

    /// The token of `--unit`. `ETH` is the chain's own coin.
    fn unit(&mut self, token: &str) -> Result<Address, QueryError> {
        match token {
            "ETH" => Ok(Address::ZERO),
            token => Ok(self.address(token)?.address),
        }
    }

    fn meant(&mut self, call: &CallText) -> Result<(Address, Meaning), QueryError> {
        let target = Target::read(&call.target).map_err(QueryError::Usage)?;
        if let (Target::Handle(handle), None) = (&target, &call.function) {
            return match self.handles.resolve(handle)? {
                Meant::View(view) => Ok((view.spec.target, Meaning::View(*view))),
                _ => Err(QueryError::Usage(format!(
                    "{handle} is no View: name the function to call after it"
                ))),
            };
        }
        let contract = self.account(&target)?.address;
        let function = call.function.clone().ok_or_else(|| {
            QueryError::Usage(format!("name the function to call on {}", call.target))
        })?;
        Ok((contract, Meaning::Text(function)))
    }

    /// Asks everything at once. None when a contract changed since it was
    /// learned.
    fn answered(
        &mut self,
        meant: &[Result<(Address, Meaning), Wrong>],
        contracts: &[Address],
        from: Option<Address>,
        units: &[(String, Address)],
    ) -> Result<Option<Vec<Called>>, QueryError> {
        let mut questions = Questions::default();
        let mut pending = Vec::new();
        for it in meant {
            pending.push(match it {
                Err(problem) => Pending {
                    contract: None,
                    made: Err(problem.clone()),
                },
                Ok((contract, meaning)) => Pending {
                    contract: Some(*contract),
                    made: match self.view(*contract, meaning) {
                        Err(error) => Err(error.of_one(meant.len())?),
                        Ok((view, origin)) => {
                            let mut call = ContractCall::new(*contract, view.spec.call.clone());
                            call.from = from;
                            let at = questions.ask(call);
                            Ok(Made { view, origin, at })
                        }
                    },
                },
            });
        }
        let made = |it: &Pending| it.made.as_ref().ok().map(|it| it.view.clone());
        let views: Vec<ViewCall> = pending.iter().filter_map(made).collect();
        let mut tokens: Vec<Address> = units.iter().map(|(_, token)| *token).collect();
        for view in &views {
            self.with_rule(&view.spec, |rule, place| {
                tokens.extend(rule.tokens(place));
                for question in rule.questions(place) {
                    questions.ask(question);
                }
            });
        }
        for token in &tokens {
            if self.token(*token).is_none() {
                questions.ask_token(*token);
            }
        }

        let mut seen = Vec::new();
        if !questions.calls.is_empty() {
            let hints = self.unknown(contracts);
            // Only a proxy can run other code than a moment ago.
            let mut still = hints.clone();
            for contract in contracts {
                let known = self.contract(*contract).filter(|it| it.running.is_some());
                for (slot, _) in known.iter().flat_map(|it| &it.slots) {
                    if !still.slots.contains(&(*contract, *slot)) {
                        still.slots.push((*contract, *slot));
                    }
                }
            }
            let query = StateQuery {
                calls: questions.calls.clone(),
                hints: still.clone(),
                ..StateQuery::default()
            };
            let mut answer = self.rpc.read(self.at, &query)?;
            self.hold(answer.head);
            questions.hear(std::mem::take(&mut answer.calls));
            self.hear_tokens(&questions);
            for (at, (contract, slot)) in still.slots.iter().enumerate().skip(hints.slots.len()) {
                if let Ok(value) = &answer.hinted_slots[at] {
                    seen.push((*contract, (*slot, *value)));
                }
            }
            if !hints.accounts.is_empty() {
                self.learned(&hints, &answer)?;
            }
        } else {
            self.pin()?;
        }
        for (contract, value) in seen {
            if !self.is_still(contract, &[value]) {
                return Ok(None);
            }
        }

        // The tokens that a contract named only now.
        let mut named = Vec::new();
        for view in &views {
            self.with_rule(&view.spec, |rule, place| {
                named.extend(rule.named(place, &|call| questions.returned(call)));
            });
        }
        self.learn_tokens(&named)?;

        let mut calls = Vec::new();
        for it in pending {
            let (view, returned, origin) = match it.made {
                Err(problem) => (None, Returned::Failed(problem), None),
                Ok(mut made) => {
                    self.name_outputs(&mut made);
                    let said = questions.answer(made.at).cloned();
                    if let (1, Some(Err(failure))) = (meant.len(), &said) {
                        return Err(failure.clone().into());
                    }
                    let returned = self.returned(&made.view, said, &questions, units);
                    (Some(made.view), returned, made.origin)
                }
            };
            calls.push(Called {
                contract: it.contract.map(|it| self.party(it)),
                view,
                from,
                names: origin,
                returned,
            });
        }
        Ok(Some(calls))
    }

    /// The call that is meant, by the types that were written or the ABI of
    /// the contract.
    fn view(
        &mut self,
        contract: Address,
        meaning: &Meaning,
    ) -> Result<(ViewCall, Option<ethm_providers::NameOrigin>), QueryError> {
        let text = match meaning {
            Meaning::View(view) => return Ok((view.clone(), None)),
            Meaning::Text(text) => text,
        };
        let known = self.contract(contract);
        let abi = known.as_ref().and_then(|it| it.abi());
        let find = |given: usize| function(&text.signature, given, abi.map(|(abi, _)| abi));
        if self.wallets.contains_key(&contract) {
            return Err(QueryError::Usage(format!(
                "there is no contract at {contract} on {}",
                self.engine.chain.name
            )));
        }
        // `(a,b)` is one tuple, or all arguments of a function that takes two.
        let mut args = text.args.clone();
        let mut found = find(args.len());
        if let [all] = &text.args[..]
            && let Some(inner) = all.strip_prefix('(').and_then(|it| it.strip_suffix(')'))
            && let Some(each) = split(inner, |it| it == ',')
            && !found.as_ref().is_ok_and(|it| it.inputs.len() == 1)
            && let Ok(function) = find(each.len())
        {
            args = each.into_iter().map(|it| it.trim().to_owned()).collect();
            found = Ok(function);
        }
        let function = found.map_err(|error| QueryError::Usage(error.to_string()))?;
        let is_written = text.signature.contains(")(");
        let origin = abi.map(|(_, origin)| origin).filter(|_| !is_written);
        let mut stopped = None;
        let mut names = |name: &str| {
            let found = self.address(name).map(|it| it.address);
            found.map_err(|error| {
                let words = error.to_string();
                stopped = error.of_one(0).err();
                words
            })
        };
        let view = ViewCall::with_names(contract, function, &args, &mut names);
        match (view, stopped) {
            (_, Some(error)) => Err(error),
            (Err(error), None) => Err(QueryError::Usage(error.to_string())),
            (Ok(view), None) => Ok((view, origin)),
        }
    }

    /// A signature has the types of what a function returns, and the ABI also
    /// has the names. They are taken when the two agree on the types.
    fn name_outputs(&self, made: &mut Made) {
        let types = |it: &Abi| -> Vec<String> {
            let types = it.outputs.iter();
            types.map(|it| it.selector_type().into_owned()).collect()
        };
        let known = self.contract(made.view.spec.target);
        let Some((abi, origin)) = known.as_ref().and_then(|it| it.abi()) else {
            return;
        };
        let function = &mut made.view.function;
        let has_names = |it: &Abi| it.outputs.iter().any(|it| !it.name.is_empty());
        let same = |it: &&Abi| it.selector() == function.selector() && types(it) == types(function);
        if !has_names(function)
            && let Some(known) = abi.functions().find(same)
            && has_names(known)
        {
            *function = known.clone();
            made.origin = Some(origin);
        }
    }

    /// Gives `with` the Unit Rule for a call, when there is one, and the
    /// contract as the rule sees it.
    pub(crate) fn with_rule(
        &self,
        spec: &ViewSpec,
        with: impl FnOnce(&Rule, &crate::units::Place<'_>),
    ) {
        let selector = decode::selector(&spec.call);
        if let Some(rule) = selector.and_then(|it| self.engine.units.of_function(it)) {
            let pool = spec.call.get(4..36).map(B256::from_slice);
            let label = self.label(spec.target);
            with(rule, &self.place(spec.target, label.as_deref(), pool));
        }
    }

    fn returned(
        &mut self,
        view: &ViewCall,
        said: Option<Result<Said, RpcFailure>>,
        questions: &Questions,
        units: &[(String, Address)],
    ) -> Returned {
        let bytes = match said {
            Some(Ok(Said::Returned(bytes))) => bytes,
            Some(Ok(Said::Reverted(data))) => {
                let callee = self.contract(view.spec.target);
                return Returned::Reverted {
                    error: error_of(self, &data, callee.as_deref()),
                    data,
                };
            }
            Some(Err(failure)) => {
                return Returned::Failed(Wrong {
                    is_usage: false,
                    problem: failure.to_string(),
                });
            }
            None => {
                return Returned::Failed(Wrong {
                    is_usage: false,
                    problem: "it was not asked".into(),
                });
            }
        };
        if bytes.is_empty() && self.wallets.contains_key(&view.spec.target) {
            return Returned::Failed(wrong(format!(
                "there is no contract at {} on {}",
                view.spec.target, self.engine.chain.name
            )));
        }
        let Some(outputs) = view.outputs(&Outcome::Returned(bytes.clone())) else {
            return Returned::Bytes(bytes);
        };
        let mut values = decode::shown(outputs);
        self.dress(&view.spec, &mut values, questions);
        for (output, token) in units {
            let at = values.iter().position(|it| it.name == *output);
            let at = at.or_else(|| output.parse().ok().filter(|at| *at < values.len()));
            let Some(at) = at else { continue };
            if values[at].name.is_empty() {
                // So that it is known which one was meant.
                values[at].name.clone_from(output);
            }
            match self.token(*token).flatten() {
                Some(token) => {
                    if !values[at].scale(token) {
                        self.note(&format!("{output} is no number, so it is no amount"));
                    }
                }
                None => self.note(&format!(
                    "{token} says no decimals, so {output} is not scaled"
                )),
            }
        }
        Returned::Values(values)
    }

    /// Says what values stand for, where a rule or a Label knows.
    pub(crate) fn dress(&mut self, spec: &ViewSpec, values: &mut [Shown], questions: &Questions) {
        // A copy, so that the rule can look into it.
        let tokens = self.tokens.clone();
        let token = |address: Address| match address.is_zero() {
            true => Some(Token::native()),
            false => tokens.get(&address).cloned().flatten(),
        };
        self.with_rule(spec, |rule, place| {
            rule.read(place, values, &|call| questions.returned(call), &token);
        });
        self.name_accounts(values);
    }

    /// Puts a Label beside each address that has one.
    pub(crate) fn name_accounts(&self, values: &mut [Shown]) {
        for shown in values {
            if let Value::Address(address) = shown.value
                && let Some(label) = self.label(address)
            {
                shown.reading = Some(Reading::Label(label));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_of_a_batch_is_a_call() {
        let quoter = "0x61fFE014bA17989E743c5F6cB21bF9697530B21e";
        let line = format!("{quoter} quoteExactInputSingle (WETH, USDC, 10ether,500,0)");
        let call = CallText::read(&line).unwrap();
        assert_eq!(call.target, quoter);
        let function = call.function.unwrap();
        assert_eq!(function.signature, "quoteExactInputSingle");
        assert_eq!(function.args, ["(WETH, USDC, 10ether,500,0)"]);

        let all = "# reads\n\nUSDC balanceOf(address)(uint256)  @c1\n  @v1  \n";
        let all = CallText::read_all(all).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].function.as_ref().unwrap().args, ["@c1"]);
        assert_eq!((all[1].target.as_str(), &all[1].function), ("@v1", &None));
        assert!(CallText::read_all("USDC f (1,2").is_err());
    }
}
