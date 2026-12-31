//! `call`: what functions of contracts return, all at one block.

use alloy_json_abi::Param;
use alloy_primitives::{Address, B256};
use ethm_providers::{
    Called as Said, ContractCall, FunctionName, NameOrigin, RpcFailure, StateQuery,
};
use ethm_views::{Function as Abi, Outcome, Value, ViewCall, ViewSpec, function, split};
use serde::{Deserialize, Serialize};

use crate::{
    answer::{Answer, Called, Data, NamedView, Reading, Returned, Shown, Wrong},
    badge::ValueWord,
    decode,
    engine::{Command, HandleError, Meant, QueryError, error_of},
    known::Questions,
    sim::UNSIGNED,
    spans::Needed,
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
    /// The calls. A line of a batch that is none is there with what is wrong
    /// with it, so that it takes nothing from the others.
    pub calls: Vec<Result<CallText, String>>,
    /// Who calls.
    pub from: Option<String>,
    /// Outputs, each with the token it is an amount of.
    pub units: Vec<(OutputSelector, String)>,
}

/// What a proven answer says when ENS chose what it is about.
pub(crate) const NAMED: &str = "the state is proven, and what an ENS name in the question stands for is what a node says: write its address to have it all proven";

/// The most calls of one question.
pub const MOST_CALLS: usize = 500;
/// The longest line of a batch, in bytes.
const MOST_LINE: usize = 64 << 10;

/// Which output of a call is meant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputSelector {
    /// The one with this name.
    Name(String),
    /// The one at this place, from 0.
    Index(usize),
}

impl OutputSelector {
    /// Reads one. A name in Solidity never starts with a digit.
    pub fn read(text: &str) -> Self {
        text.parse()
            .map_or_else(|_| Self::Name(text.into()), Self::Index)
    }

    /// Where it is among the outputs of a call.
    fn find(&self, values: &[Shown]) -> Option<usize> {
        match self {
            Self::Name(name) => values.iter().position(|it| it.name == *name),
            Self::Index(at) => (*at < values.len()).then_some(*at),
        }
    }
}

impl std::fmt::Display for OutputSelector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Name(name) => f.write_str(name),
            Self::Index(at) => write!(f, "output {at}"),
        }
    }
}

impl CallText {
    /// Reads a line of a batch: the contract, the function and its arguments,
    /// with spaces between them.
    pub fn read(line: &str) -> Result<Self, String> {
        if line.len() > MOST_LINE {
            let start: String = line.chars().take(40).collect();
            return Err(format!(
                "the line `{start}…` has {} bytes, and {MOST_LINE} is the most",
                line.len()
            ));
        }
        let mut words = words(line)?.into_iter().map(str::to_owned);
        let target = words.next().ok_or("there is no call in an empty line")?;
        let function = words.next().map(|signature| Function {
            signature,
            args: words.collect(),
        });
        Ok(Self { target, function })
    }

    /// The calls of a batch, one on each line. An empty line and one that
    /// starts with `#` are none. A line that cannot be read has an error of its
    /// own.
    pub fn read_all(text: &str) -> Vec<Result<Self, String>> {
        let lines = text.lines().map(str::trim);
        lines
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            // One more than there can be is enough to say so.
            .take(MOST_CALLS + 1)
            .map(Self::read)
            .collect()
    }
}

/// The words of a line that a file has. One in single quotes is what is in
/// them, so that a line can be written as it is in a shell.
pub(crate) fn words(line: &str) -> Result<Vec<&str>, String> {
    let words = split(line.trim(), char::is_whitespace)
        .ok_or_else(|| format!("a bracket or a quote is left open in `{line}`"))?;
    let bare = |it: &'_ str| -> usize {
        usize::from(it.len() > 1 && it.starts_with('\'') && it.ends_with('\''))
    };
    let words = words.into_iter().filter(|it| !it.is_empty());
    Ok(words.map(|it| &it[bare(it)..it.len() - bare(it)]).collect())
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
    origin: Option<NameOrigin>,
    /// Its place among the calls.
    at: usize,
}

/// The function that is meant, before its contract is known.
pub(crate) enum Meaning {
    /// Everything about it.
    View(NamedView),
    /// Its text.
    Text(Function),
}

impl Meaning {
    /// What the function is called, for a file that may describe it.
    pub(crate) fn function(&self) -> FunctionName {
        let selector = |function: &Abi| FunctionName::Selector(function.selector());
        match self {
            Self::View(view) => selector(&view.call.function),
            Self::Text(text) => Abi::parse(&text.signature).map_or_else(
                |_| FunctionName::Name(text.signature.clone()),
                |it| selector(&it),
            ),
        }
    }
}

/// Takes out the names of what a function takes and returns.
fn unnamed(function: &mut Abi) {
    fn clear(all: &mut [Param]) {
        for it in all {
            it.name.clear();
            clear(&mut it.components);
        }
    }
    clear(&mut function.inputs);
    clear(&mut function.outputs);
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
        if asked.calls.len() > MOST_CALLS {
            return Err(QueryError::Usage(format!(
                "there are more than {MOST_CALLS} calls, and that is the most for one question"
            )));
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
            let read = call.as_ref().map_err(|it| QueryError::Usage(it.clone()));
            let it = match read.and_then(|call| self.meant(call)) {
                Ok(it) => Ok(it),
                Err(error) => Err(error.of_one(asked.calls.len())?),
            };
            meant.push(it);
        }
        let mut contracts: Vec<Address> = meant.iter().flatten().map(|(it, _)| *it).collect();
        contracts.sort();
        contracts.dedup();
        for (contract, meaning) in meant.iter().flatten() {
            self.wants(*contract, Some(meaning.function()));
        }
        if let [contract] = contracts[..] {
            self.is_target(contract);
        }
        // The types of a function that was only named are in its ABI. When all
        // are written out, what is at the addresses can come beside the answer.
        let is_whole = |it: &(Address, Meaning)| match &it.1 {
            Meaning::View(_) => true,
            Meaning::Text(text) => {
                Abi::parse(&text.signature).is_ok_and(|it| !it.outputs.is_empty())
            }
        };
        let calls = self.settled(|command| {
            if !meant.iter().flatten().all(is_whole) {
                command.learn(&contracts)?;
            }
            command.answered(&meant, &contracts, from, &units)
        })?;
        for (output, _) in &units {
            let returned = calls.iter().filter_map(|it| match &it.returned {
                Returned::Values(all) => Some(all),
                _ => None,
            });
            let returned: Vec<_> = returned.collect();
            let has_it = |all: &&Vec<Shown>| output.find(all).is_some();
            if !returned.is_empty() && !returned.iter().any(has_it) {
                return Err(QueryError::Usage(format!(
                    "no call here returns `{output}`: --unit takes the name of an output, or its place from 0"
                )));
            }
        }
        let is_told = self.proven.is_none();
        let round_trips = (!self.asked_ens && is_told).then(|| self.rpc.round_trips());
        let names = calls.iter().flat_map(Called::names).collect();
        let is_signed = self.proven.as_ref().map(|it| it.is_signed);
        if is_signed == Some(false) {
            self.note(UNSIGNED);
        }
        // The address that a name stands for is what a node says.
        if is_signed.is_some() && !self.resolved.is_empty() {
            self.note(NAMED);
        }
        let is_proven = is_signed == Some(true) && self.resolved.is_empty();
        let mut answer = self.finish(Data::Calls { calls, round_trips }, names);
        if is_proven {
            answer.trust.values = ValueWord::Proven;
        }
        Ok(answer)
    }

    /// Runs the calls and the questions of the Unit Rules on proven state.
    fn prove(
        &mut self,
        questions: &Questions,
        asked: &[ContractCall],
    ) -> Result<(Questions, Vec<Result<Said, RpcFailure>>), QueryError> {
        let at = self.pin()?.pinned();
        let calls: Vec<ContractCall> = questions.calls.iter().chain(asked).cloned().collect();
        let mut of_rules = self.ask_contracts(&calls, at, &Needed::new())?;
        let of_calls = of_rules.split_off(questions.calls.len());
        let mut questions = questions.clone();
        questions.hear(of_rules);
        Ok((questions, of_calls))
    }

    /// The token of `--unit`. `ETH` is the chain's own coin.
    fn unit(&mut self, token: &str) -> Result<Address, QueryError> {
        match token {
            "ETH" => Ok(Address::ZERO),
            token => Ok(self.address(token)?.address),
        }
    }

    pub(crate) fn meant(&mut self, call: &CallText) -> Result<(Address, Meaning), QueryError> {
        let target = Target::read(&call.target).map_err(QueryError::Usage)?;
        if let (Target::Handle(handle), None) = (&target, &call.function) {
            return match self.handles.resolve(handle)? {
                Meant::View(view) => {
                    self.came_from(&view.resolved);
                    Ok((view.call.spec.target, Meaning::View(*view)))
                }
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
        units: &[(OutputSelector, Address)],
    ) -> Result<Option<Vec<Called>>, QueryError> {
        // What was written runs by itself, and what only says what an answer
        // means is looked up beside it.
        let mut asked: Vec<ContractCall> = Vec::new();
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
                        // What is known of the contract does not fit the
                        // question, and may be of another block.
                        Err(QueryError::Usage(_)) if !self.is_settled(*contract) => {
                            self.pin()?;
                            self.settle(contracts)?;
                            return Ok(None);
                        }
                        Err(error) => Err(error.of_one(meant.len())?),
                        Ok((view, origin)) => {
                            let mut call = ContractCall::new(*contract, view.spec.call.clone());
                            call.from = from;
                            let known = asked.iter().position(|it| *it == call);
                            let at = known.unwrap_or_else(|| {
                                asked.push(call);
                                asked.len() - 1
                            });
                            Ok(Made { view, origin, at })
                        }
                    },
                },
            });
        }
        let made = |it: &Pending| it.made.as_ref().ok().map(|it| it.view.clone());
        let views: Vec<ViewCall> = pending.iter().filter_map(made).collect();
        for (_, token) in units {
            self.ask_token(&mut questions, *token);
        }
        for view in &views {
            self.with_rule(&view.spec, |rule, place| {
                self.ask_rule(&mut questions, rule, place);
            });
        }

        let mut said = Vec::new();
        if asked.is_empty() {
            self.pin()?;
        } else {
            let of_proof = match self.proven {
                Some(_) => Some(self.prove(&questions, &asked)?),
                None => None,
            };
            // What was proven is not asked of the node as well.
            let mut told = match of_proof {
                Some(_) => Questions::default(),
                None => std::mem::take(&mut questions),
            };
            let look = self.look(contracts, &mut told);
            let mut query = StateQuery {
                calls: told.calls.clone(),
                hints: look.hints.clone(),
                ..StateQuery::default()
            };
            if of_proof.is_none() {
                query.alone = asked;
            }
            match self.rpc.read(self.at, &query) {
                Ok(mut answer) => {
                    self.hold(answer.head);
                    told.hear(std::mem::take(&mut answer.calls));
                    said = std::mem::take(&mut answer.alone);
                    if !self.looked(&look, &answer, &told)? {
                        return Ok(None);
                    }
                }
                // What is proven does not need the names that it goes without.
                Err(failure) if of_proof.is_some() => {
                    self.note(&format!("some names are missing: {failure}"));
                }
                Err(failure) => return Err(failure.into()),
            }
            questions = told;
            if let Some((of_rules, of_calls)) = of_proof {
                questions = of_rules;
                said = of_calls;
            }
            self.hear_tokens(&questions);
        }

        // The tokens that a contract named only now.
        let mut named = Vec::new();
        for view in &views {
            self.with_rule(&view.spec, |rule, place| {
                named.extend(rule.named(place, &|call| questions.returned(call)));
            });
        }
        self.learn_named(named, &Needed::new())?;

        let mut calls = Vec::new();
        for it in pending {
            let (view, returned, origin) = match it.made {
                Err(problem) => (None, Returned::Failed(problem), None),
                Ok(mut made) => {
                    self.name_outputs(&mut made);
                    let said = said.get(made.at).cloned();
                    if let (1, Some(Err(failure))) = (meant.len(), &said) {
                        return Err(failure.clone().into());
                    }
                    let returned = self.returned(&made.view, said, &questions, units);
                    (Some(made.view), returned, made.origin)
                }
            };
            let resolved = view.as_ref().map(|it| self.resolved_in(it));
            calls.push(Called {
                resolved: resolved.unwrap_or_default(),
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
    pub(crate) fn view(
        &mut self,
        contract: Address,
        meaning: &Meaning,
    ) -> Result<(ViewCall, Option<NameOrigin>), QueryError> {
        let text = match meaning {
            Meaning::View(view) => return Ok((view.call.clone(), view.names)),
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
    ///
    /// What a kept View says by the names of some code is only as good as that
    /// code. The contract can run another one by now, so its ABI has to say all
    /// of it again. What a user gave with `--abi` stays.
    fn name_outputs(&self, made: &mut Made) {
        let types = |it: &Abi| -> Vec<String> {
            let types = it.outputs.iter();
            types.map(|it| it.selector_type().into_owned()).collect()
        };
        let known = self.contract(made.view.spec.target);
        let abi = known.as_ref().and_then(|it| it.abi());
        let function = &mut made.view.function;
        if made.origin.is_some_and(|it| it != NameOrigin::GivenAbi) {
            let now = abi.and_then(|(abi, origin)| {
                let mut all = abi.functions();
                let now = all.find(|it| it.selector() == function.selector())?;
                Some((now.clone(), origin))
            });
            made.origin = now.as_ref().map(|(_, origin)| *origin);
            match now {
                Some((now, _)) => *function = now,
                None => unnamed(function),
            }
            return;
        }
        let Some((abi, origin)) = abi else {
            return;
        };
        let has_names = |it: &Abi| it.outputs.iter().any(|it| !it.name.is_empty());
        let same = |it: &&Abi| it.selector() == function.selector() && types(it) == types(function);
        let Some(known) = abi.functions().find(same).filter(|it| has_names(it)) else {
            return;
        };
        // One that was kept without a word of who named it is this ABI's when
        // it is all the same.
        let is_its = made.origin.is_none() && function == known;
        if !has_names(function) || is_its {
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
        units: &[(OutputSelector, Address)],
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
            let Some(at) = output.find(&values) else {
                continue;
            };
            // The user said what it is, so a rule has no more to say of it.
            values[at].reading = None;
            match self.token(*token) {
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
        self.with_rule(spec, |rule, place| {
            let token = |address| self.token(address);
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
        let all = CallText::read_all(all).into_iter();
        let all: Vec<_> = all.map(Result::unwrap).collect();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].function.as_ref().unwrap().args, ["@c1"]);
        assert_eq!((all[1].target.as_str(), &all[1].function), ("@v1", &None));
        // A line that is no call takes nothing from the one after it.
        let all = CallText::read_all("USDC f (1,2\nUSDC decimals");
        assert!(all[0].is_err() && all[1].is_ok(), "{all:?}");
        let long = format!("USDC f {}", "1".repeat(MOST_LINE));
        assert!(CallText::read(&long).unwrap_err().len() < 200);
    }
}
