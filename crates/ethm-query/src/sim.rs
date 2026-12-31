//! `sim`: what transactions would do, before anybody signs them.
//!
//! What they do is what the node says of its own run, and what they write is
//! read off a run here on the same state. The two are compared, and every
//! difference is in the answer (ADR 0019). Nothing is ever signed or sent.

mod asked;
mod card;
mod compared;

use std::{collections::BTreeMap, sync::Arc, thread};

use alloy_json_abi::Param;
use alloy_primitives::{Address, B256, Bytes, U64, U256};
use ethm_core::ValueGrade;
use ethm_eip8317::EntryPath;
use ethm_providers::{
    BlockRef, Called, EvmRules, Failure, FunctionName, Head, Log, NextBlock, Pinned, RpcFailure,
    Selector, SimulatedLog, StateOverrides, Unsent,
};
use ethm_state::{Header, StatePoint};
use ethm_views::{
    Basis, BlockEnv, Frame, NotGetter, NotSent, Outcome, RunError, Simulation, ToldState, Value,
    ViewCall, ViewSpec, probe_getter, probe_told, simulate, written,
};

pub use asked::{Does, MOST_TRIED, SimAsked, TxText, hex};
pub use card::{
    Allowed, Approval, Ended, FrameCard, SimSpec, SimulationCard, Stopped, TriedCard, Way,
};
pub use compared::{Compared, Difference, Differs};

use crate::{
    answer::{Answer, CallCard, Data, Returned, Shown},
    badge::ValueWord,
    call::{Function, Meaning, NAMED},
    decode,
    engine::{Command, HandleError, Meant, QueryError, error_of},
    events::{Ledger, Thing, count, who},
    known::{Contract, Questions},
    logs, replay,
    target::Target,
    writes::{Ground, MOST_NAMED, Proofs},
};
use asked::Override;

/// The most gas of one transaction, which is the cap that Ethereum has for it
/// since EIP-7825.
const MOST_GAS: u64 = 1 << 24;

/// Which approval one is: a later one for the same takes its place.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Allowance {
    owner: Address,
    spender: Address,
    token: Address,
    covers: Covers,
}

/// What of a token an approval is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Covers {
    Amount,
    Item(U256),
    EveryItem,
}

/// A transaction that was read, with what it was written as.
struct Read {
    unsent: Unsent,
    /// The function, when the question names one.
    view: Option<ViewCall>,
}

/// A transaction as it was asked, with what is known of it before anybody
/// looked at whom it calls.
struct Written<'a> {
    text: &'a TxText,
    /// It, when it is signed.
    signed: Option<Unsent>,
    /// Whom it calls.
    to: Option<Address>,
}

/// What is tried.
struct Question {
    spec: SimSpec,
    read: Vec<Read>,
    taken: StateOverrides,
}

/// Where the value of a getter is, and what the slot holds now.
struct Behind {
    slot: U256,
    lo: u16,
    bits: u16,
    holds: U256,
}

impl Behind {
    /// What the slot is with this value in its place, when it fits there.
    fn with(&self, held: U256, word: U256) -> Option<U256> {
        let mask = (U256::MAX >> (256 - usize::from(self.bits))) << self.lo;
        let value = (word << self.lo) & mask;
        (value >> self.lo == word).then_some((held & !mask) | value)
    }
}

/// What both runs start from.
struct Stage<'a> {
    ground: Ground<'a>,
    /// None on a chain that has other rules than Ethereum.
    env: Option<BlockEnv>,
    next: NextBlock,
    /// The block whose state it is. It is that of the checked header when the
    /// state is proven.
    head: Head,
}

/// What came of the two runs.
struct Tried {
    node: Result<Vec<ethm_providers::Simulated>, RpcFailure>,
    here: Option<Simulation>,
    /// What the node's run emitted, with what was asked about it.
    around: Option<(Vec<Vec<Log>>, Questions)>,
}

impl Command<'_> {
    pub(crate) fn sim(
        mut self,
        asked: &SimAsked,
        proofs: Option<Proofs<'_>>,
    ) -> Result<Answer, QueryError> {
        if asked.transactions.is_empty() || asked.transactions.len() > MOST_TRIED {
            return Err(QueryError::Usage(format!(
                "from 1 to {MOST_TRIED} transactions are tried at once"
            )));
        }
        let header = proofs.map(|it| self.checked(it)).transpose()?;
        let head = self.pin()?;
        let from = asked.from.as_deref();
        let from = from.map(|it| self.address(it)).transpose()?;
        let from = from.map(|it| it.address);
        let chain_id = self.engine.chain.chain_id;
        let mut written = Vec::new();
        // Whose functions are only named: their ABI says what to send.
        let mut called = Vec::new();
        for text in &asked.transactions {
            let signed = match &text.does {
                Does::Raw(raw) => Some(asked::signed(raw, chain_id).map_err(QueryError::Usage)?),
                _ => None,
            };
            let to = self.receiver(text, signed.as_ref())?;
            if matches!(&text.does, Does::Call(it) if it.function.is_some()) {
                called.extend(to);
            }
            written.push(Written { text, signed, to });
        }
        let mut overrides = Vec::new();
        for text in &asked.overrides {
            let it = Override::read(text).map_err(QueryError::Usage)?;
            if let Override::Getter {
                contract, function, ..
            } = &it
            {
                let target = self.address(contract)?.address;
                self.wants(target, Some(FunctionName::Name((*function).to_owned())));
                called.push(target);
            }
            overrides.push(it);
        }
        let mut contracts: Vec<Address> = written.iter().filter_map(|it| it.to).collect();
        contracts.extend(&called);
        contracts.sort_unstable();
        contracts.dedup();
        let stage = self.stage(proofs, header, head)?;

        // What was known of the contracts mostly still holds, so the runs do
        // not wait for the look that says so.
        if called.iter().all(|it| self.recall(*it).is_some()) {
            let learned = |command: &Self| -> Vec<Option<Arc<Contract>>> {
                called.iter().map(|it| command.learned_of(*it)).collect()
            };
            let known = learned(&self);
            match self.question(&written, from, &overrides, &stage) {
                Ok(question) => {
                    let tried = self.run_both(&stage, &question, &contracts)?;
                    let is_same = |it: &(Option<_>, Option<_>)| match it {
                        (Some(it), Some(now)) => Arc::ptr_eq(it, now),
                        _ => false,
                    };
                    if known.into_iter().zip(learned(&self)).all(|it| is_same(&it)) {
                        return self.tried(question, tried, &stage);
                    }
                }
                Err(error) if error.is_failed_check() => return Err(error),
                // It is asked again by what the contracts are now.
                Err(_) => {}
            }
            self.replaced.clear();
        }
        self.settle(&contracts)?;
        let question = self.question(&written, from, &overrides, &stage)?;
        let tried = self.run_both(&stage, &question, &[])?;
        self.tried(question, tried, &stage)
    }

    /// The transactions and the overrides, with every name in them looked up.
    fn question(
        &mut self,
        written: &[Written<'_>],
        from: Option<Address>,
        overrides: &[Override<'_>],
        stage: &Stage<'_>,
    ) -> Result<Question, QueryError> {
        let gas = MOST_GAS.min(stage.head.gas_limit / written.len() as u64);
        let read = written.iter().map(|it| self.read_one(it, from, gas));
        let read = read.collect::<Result<Vec<Read>, _>>()?;
        let mut taken = StateOverrides::default();
        // Which slot a getter returns is up to the code, so that is first.
        let is_code = |it: &&Override<'_>| matches!(it, Override::Code { .. });
        for it in overrides.iter().filter(is_code) {
            self.take(it, stage, &mut taken)?;
        }
        for it in overrides.iter().filter(|it| !is_code(it)) {
            self.take(it, stage, &mut taken)?;
        }
        let at = stage.head.pinned();
        let spec = SimSpec::new(at, read.iter().map(|it| &it.unsent), &taken, &self.resolved);
        Ok(Question { spec, read, taken })
    }

    /// The simulation that a handle names, run again on the same block.
    pub(crate) fn sim_of(
        mut self,
        handle: &str,
        proofs: Option<Proofs<'_>>,
    ) -> Result<Answer, QueryError> {
        let Meant::Simulation(spec) = self.handles.resolve(handle)? else {
            return Err(HandleError::Wrong(format!("{handle} is no simulation")).into());
        };
        self.came_from(spec.resolved());
        self.at = BlockRef::At(spec.at);
        let header = match proofs {
            Some(proofs) => {
                let header = proofs.state.header(spec.at.hash)?;
                self.hold_checked(&header);
                Some(header)
            }
            None => None,
        };
        let head = self.pin()?;
        let (transactions, taken) = spec.parts();
        let contracts: Vec<Address> = transactions.iter().filter_map(|it| it.to).collect();
        for it in &transactions {
            if let Some(to) = it.to {
                let selector = decode::selector(&it.data).map(FunctionName::Selector);
                self.wants(to, selector);
            }
        }
        let stage = self.stage(proofs, header, head)?;
        let read = transactions
            .into_iter()
            .map(|unsent| Read { unsent, view: None });
        let question = Question {
            spec: *spec,
            read: read.collect(),
            taken,
        };
        let tried = self.run_both(&stage, &question, &contracts)?;
        self.tried(question, tried, &stage)
    }

    /// Holds the command to a block with a checked header. No amount of the
    /// answer is scaled then: what a token says of its decimals is only told.
    pub(crate) fn checked(&mut self, proofs: Proofs<'_>) -> Result<Header, QueryError> {
        let newest = proofs.state.head()?.latest;
        let header = logs::checked_block(proofs.state, self.asked_at, &newest)?;
        self.hold_checked(&header);
        Ok(header)
    }

    /// `head` is that of `header` when there is one.
    fn stage<'p>(
        &self,
        proofs: Option<Proofs<'p>>,
        header: Option<Header>,
        head: Head,
    ) -> Result<Stage<'p>, QueryError> {
        let at = head.pinned();
        // It goes to the node as well.
        let next = NextBlock::after(
            head.number,
            head.timestamp,
            head.gas_limit,
            head.beneficiary,
        );
        let (ground, env) = match (proofs, header) {
            (Some(proofs), Some(header)) => {
                let env = BlockEnv::after(proofs.state, &header).map_err(RunError::from)?;
                (Ground::Proven(proofs, Box::new(header)), Some(env))
            }
            _ => {
                let state = ToldState::new(self.rpc.until(self.until), at);
                let env = BlockEnv::told_after(&self.engine.chain, at, next);
                (Ground::Told(Box::new(state)), env)
            }
        };
        Ok(Stage {
            ground,
            env,
            next,
            head,
        })
    }

    // --- What was written ---

    /// Whom a transaction calls, and what for.
    fn receiver(
        &mut self,
        it: &TxText,
        signed: Option<&Unsent>,
    ) -> Result<Option<Address>, QueryError> {
        if let Some(signed) = signed {
            if let Some(to) = signed.to {
                let selector = decode::selector(&signed.data).map(FunctionName::Selector);
                self.wants(to, selector);
            }
            return Ok(signed.to);
        }
        let (target, function) = match &it.does {
            Does::Raw(_) | Does::Data { to: None, .. } => return Ok(None),
            Does::Data { to: Some(to), data } => {
                (to, decode::selector(data).map(FunctionName::Selector))
            }
            Does::Call(call) => {
                let target = Target::read(&call.target).map_err(QueryError::Usage)?;
                // `@v1` is a call with its arguments, and can be tried too.
                if let (Target::Handle(handle), None) = (&target, &call.function)
                    && let Meant::View(view) = self.handles.resolve(handle)?
                {
                    self.came_from(&view.resolved);
                    let selector = view.call.function.selector();
                    let to = view.call.spec.target;
                    self.wants(to, Some(FunctionName::Selector(selector)));
                    return Ok(Some(to));
                }
                let function = call.function.clone();
                (
                    &call.target,
                    function.map(|it| Meaning::Text(it).function()),
                )
            }
        };
        let to = self.address(target)?.address;
        self.wants(to, function);
        Ok(Some(to))
    }

    fn read_one(
        &mut self,
        written: &Written<'_>,
        from: Option<Address>,
        gas: u64,
    ) -> Result<Read, QueryError> {
        let (it, to) = (written.text, written.to);
        if let Some(signed) = &written.signed {
            if it.from.is_some() || it.value.is_some() {
                return Err(QueryError::Usage(
                    "a signed transaction says itself who sends it and how much".into(),
                ));
            }
            return Ok(Read {
                unsent: signed.clone(),
                view: None,
            });
        }
        let from = match &it.from {
            Some(from) => Some(self.address(from)?.address),
            None => from,
        };
        let from = from.ok_or_else(|| {
            QueryError::Usage("say who would send it, with --from <address>".into())
        })?;
        let value = it.value.as_deref().map(eth).transpose()?;
        let view = match &it.does {
            Does::Call(call) => match (&call.function, to) {
                (Some(function), Some(to)) => {
                    let meaning = Meaning::Text(function.clone());
                    Some(self.view(to, &meaning)?.0)
                }
                (None, Some(_)) => match call.target.starts_with('@') {
                    true => match self.handles.resolve(&call.target)? {
                        Meant::View(view) => Some(view.call),
                        _ => None,
                    },
                    false => None,
                },
                _ => None,
            },
            _ => None,
        };
        let data = match (&it.does, &view) {
            (Does::Data { data, .. }, _) => data.clone(),
            (_, Some(view)) => view.spec.call.clone(),
            _ if value.is_none() => {
                return Err(QueryError::Usage(
                    "name the function to call, or say with --value how much to send".into(),
                ));
            }
            _ => Bytes::new(),
        };
        Ok(Read {
            unsent: Unsent {
                from,
                to,
                value: value.unwrap_or_default(),
                data,
                gas: Some(gas),
                ..Unsent::default()
            },
            view,
        })
    }

    /// Adds what one override says.
    fn take(
        &mut self,
        it: &Override<'_>,
        stage: &Stage<'_>,
        taken: &mut StateOverrides,
    ) -> Result<(), QueryError> {
        match it {
            Override::Balance { account, amount } => {
                let account = self.address(account)?.address;
                taken.balances.insert(account, eth(amount)?);
            }
            Override::Code { account, code } => {
                let account = self.address(account)?.address;
                taken.codes.insert(account, code.clone());
            }
            Override::Slot {
                account,
                slot,
                value,
            } => {
                let account = self.address(account)?.address;
                taken.slots.insert((account, *slot), *value);
            }
            Override::Getter {
                contract,
                function,
                args,
                value,
            } => {
                let target = self.address(contract)?.address;
                let text = Function {
                    signature: (*function).to_owned(),
                    args: args.clone(),
                };
                let (view, _) = self.view(target, &Meaning::Text(text))?;
                let wrong = |why: String| {
                    QueryError::Usage(format!(
                        "{why}: name the slot behind it, as slot:{target}:<slot>=<value>"
                    ))
                };
                if self.runs_one_of(target, &taken.codes) {
                    return Err(wrong(format!(
                        "which slot {function} returns is not known of code that is taken to be another"
                    )));
                }
                let output = view.function.outputs.first();
                let output = output.ok_or_else(|| {
                    QueryError::Usage(format!("{function} returns nothing that could be set"))
                })?;
                let word = self.word(output, value)?;
                let set = |behind: &Behind| -> Result<_, QueryError> {
                    let at = (target, behind.slot);
                    let held = taken.slots.get(&at).copied().unwrap_or(behind.holds);
                    let set = behind.with(held, word).ok_or_else(|| {
                        QueryError::Usage(format!(
                            "{value} does not fit in what {function} returns"
                        ))
                    })?;
                    Ok((at, set))
                };
                if let Some(behind) = self.by_layout(&view, stage) {
                    let (at, set) = set(&behind)?;
                    if self.returns(&view, at, set, word, stage) {
                        taken.slots.insert(at, set);
                        return Ok(());
                    }
                }
                let behind = self.by_run(&view, stage)?.map_err(wrong)?;
                let (at, set) = set(&behind)?;
                taken.slots.insert(at, set);
            }
        }
        Ok(())
    }

    /// Whether a contract runs the code of one of these accounts.
    fn runs_one_of(&self, contract: Address, codes: &BTreeMap<Address, Bytes>) -> bool {
        let known = self.contract(contract);
        let behind = known.and_then(|it| Some(it.running.as_ref()?.address));
        codes.contains_key(&contract) || behind.is_some_and(|it| codes.contains_key(&it))
    }

    /// Where the value of a public variable is, by the layout of the verified
    /// source: its getter has the name of the variable and takes its keys.
    fn by_layout(&self, view: &ViewCall, stage: &Stage<'_>) -> Option<Behind> {
        // What is proven has its names from proven code, which is not this.
        let Ground::Told(state) = &stage.ground else {
            return None;
        };
        let target = view.spec.target;
        let layout = self
            .of_source(target, self.contract(target)?.as_ref())?
            .layout;
        let words = view.spec.call.get(4..)?.chunks_exact(32);
        let name = EntryPath {
            labels: vec![view.function.name.clone()],
            keys: words.map(Bytes::copy_from_slice).collect(),
            ..EntryPath::default()
        };
        let path = layout.slot_of(&name).ok()?;
        let slot = path.eval();
        let [hit] = &layout.locate(slot, Some(&path)).hits[..] else {
            return None;
        };
        let holds = state.word(target, slot).ok()?;
        Some(Behind {
            slot,
            lo: hit.lo,
            bits: hit.bits,
            holds,
        })
    }

    /// Whether a function returns `word` once a slot is set. A name alone does
    /// not say so: a private variable and a function can have the same.
    fn returns(
        &self,
        view: &ViewCall,
        at: (Address, U256),
        set: U256,
        word: U256,
        stage: &Stage<'_>,
    ) -> bool {
        let call = Unsent {
            to: Some(view.spec.target),
            data: view.spec.call.clone(),
            ..Unsent::default()
        };
        let taken = StateOverrides {
            slots: [(at, set)].into(),
            ..StateOverrides::default()
        };
        let rpc = self.rpc.until(self.until);
        let said = rpc.simulate(&[call], &taken, Some(stage.next), stage.head.pinned());
        let word: Bytes = word.to_be_bytes::<32>().into();
        said.is_ok_and(|all| {
            all.iter()
                .all(|it| it.outcome == Called::Returned(word.clone()))
        })
    }

    /// Where the value of a getter is, by running it here, or why there is no
    /// such place: a function can work its answer out.
    fn by_run(
        &self,
        view: &ViewCall,
        stage: &Stage<'_>,
    ) -> Result<Result<Behind, String>, QueryError> {
        let function = &view.function.name;
        let Some(env) = &stage.env else {
            return Ok(Err(format!(
                "no layout has the slot behind {function}, and {} has rules of its own, so no run here can find it",
                self.engine.chain.name
            )));
        };
        let target = view.spec.target;
        let not =
            |reason: NotGetter| format!("{function} is no getter of one slot, since {reason}");
        let (getter, holds) = match &stage.ground {
            Ground::Told(state) => match probe_told(state, env, &view.spec)?.getter {
                Ok(getter) => (getter.clone(), state.word(target, getter.slot)?),
                Err(reason) => return Ok(Err(not(reason))),
            },
            Ground::Proven(proofs, header) => {
                let state = proofs.state.at(StatePoint::end(header.hash()))?;
                let probe = probe_getter(state, env, &view.spec).map_err(RunError::from)?;
                match probe.getter {
                    Ok(getter) => (getter.clone(), state.slot(target, getter.slot)?),
                    Err(reason) => return Ok(Err(not(reason))),
                }
            }
        };
        Ok(Ok(Behind {
            slot: getter.slot,
            lo: getter.lo,
            bits: getter.bits,
            holds,
        }))
    }

    /// A value of one word, as the type of an output has it.
    fn word(&mut self, output: &Param, text: &str) -> Result<U256, QueryError> {
        let mut names = |name: &str| {
            let found = self.address(name).map(|it| it.address);
            found.map_err(|error| error.to_string())
        };
        let read = written(output, text, &mut names);
        let (_, words) = read.map_err(|error| QueryError::Usage(error.to_string()))?;
        U256::try_from_be_slice(&words)
            .ok_or_else(|| QueryError::Usage(format!("`{text}` is more than one word")))
    }

    // --- The two runs ---

    /// Runs the transactions at the node and here, at the same time. The node
    /// is done first, and the names of what it says are asked for meanwhile.
    /// `beside` are contracts to look at in this block by then.
    fn run_both(
        &mut self,
        stage: &Stage<'_>,
        question: &Question,
        beside: &[Address],
    ) -> Result<Tried, QueryError> {
        let Question { read, taken, .. } = question;
        let unsent: &[Unsent] = &read.iter().map(|it| it.unsent.clone()).collect::<Vec<_>>();
        self.replaced = taken.codes.keys().copied().collect();
        // Nor is it known what amounts a token has whose code is another.
        for account in taken.codes.keys() {
            self.take_unit(*account);
        }
        let at = stage.head.pinned();
        let rpc = self.rpc.until(self.until);
        let (settled, node, here, around) = thread::scope(|scope| {
            let node = scope.spawn(|| rpc.simulate(unsent, taken, Some(stage.next), at));
            let here = |env: &BlockEnv| {
                let basis = match &stage.ground {
                    Ground::Told(state) => Basis::Told(state),
                    Ground::Proven(proofs, header) => {
                        let at = StatePoint::end(header.hash());
                        Basis::Proven(proofs.state.at(at).map_err(QueryError::from)?)
                    }
                };
                simulate(basis, env, taken, unsent).map_err(QueryError::from)
            };
            let here = stage.env.as_ref().map(|env| scope.spawn(move || here(env)));
            let settled = self.settle(beside);
            let node = joined(node.join());
            let whole = node.as_ref().ok().filter(|_| settled.is_ok());
            let around = whole.and_then(|ran| {
                let logs = placed(ran.iter().map(|it| &it.logs[..]), at);
                let near = around(unsent, logs.iter().flatten(), None);
                let questions = self.asked_around(&near, &logs).ok()?;
                Some((logs, questions))
            });
            (settled, node, here.map(|it| joined(it.join())), around)
        });
        let is_proven = matches!(stage.ground, Ground::Proven(..));
        // A check that failed is said before anything else that went wrong.
        let here = match here.transpose() {
            // The node has said what there is to say. Only what this program
            // adds to it is missing.
            Err(QueryError::Node(_)) if node.is_ok() && !is_proven => None,
            here => here?,
        };
        settled?;
        Ok(Tried { node, here, around })
    }

    fn tried(
        mut self,
        question: Question,
        tried: Tried,
        stage: &Stage<'_>,
    ) -> Result<Answer, QueryError> {
        let Question { spec, read, taken } = question;
        let at = spec.at;
        let unsent: Vec<Unsent> = read.iter().map(|it| it.unsent.clone()).collect();
        let Tried {
            node,
            here,
            around: asked,
        } = tried;
        let is_proven = matches!(stage.ground, Ground::Proven(..));
        let (compared, shown) = match (node, &here) {
            (Ok(node), Some(here)) => {
                let compared = Compared::of(&node, &here.runs, here.stopped.as_ref());
                let shown = match is_proven {
                    true => of_here(here),
                    false => node.into_iter().map(Ran::from).collect(),
                };
                (compared, shown)
            }
            (Ok(node), None) => {
                let why = match stage.env {
                    None => "its transactions run by other rules than those of Ethereum",
                    Some(_) => "the node did not give all the state that a run here needs",
                };
                let shown = node.into_iter().map(Ran::from).collect();
                (Compared::OnlyNode(why.into()), shown)
            }
            // The node has a reason of its own not to run what cannot be sent.
            (Err(failure), Some(here)) if can_go_on(&failure) || here.stopped.is_some() => {
                (Compared::OnlyHere(failure.to_string()), of_here(here))
            }
            (Err(failure), _) => return Err(failure.into()),
        };
        let logs = placed(shown.iter().map(|it| &it.logs[..]), at);
        self.learn_some(&around(&unsent, logs.iter().flatten(), here.as_ref()));
        let questions = match asked {
            Some((of, questions)) if of == logs => questions,
            _ => {
                let to: Vec<Address> = unsent.iter().filter_map(|it| it.to).collect();
                self.asked_around(&to, &logs)?
            }
        };
        let is_event = |it: &&Log| !is_coin(it.address);
        let open = unsent.iter().filter(|it| it.to.is_some());
        let open = open.filter_map(|it| Some((it.to?, decode::selector(&it.data)?)));
        let open = open.filter(|(to, selector)| !self.knows(*to, *selector));
        let open: Vec<Selector> = open.map(|(_, it)| Selector::Function(it)).collect();
        let emitted = logs.iter().flatten().filter(is_event);
        let signatures = self.signatures_around(emitted, open);

        let mut all = Ledger::default();
        let mut approvals = Vec::new();
        let mut transactions = Vec::new();
        for (index, ran) in shown.iter().enumerate() {
            let sent = &read[index];
            let succeeded = matches!(ran.outcome, Outcome::Returned(_));
            if succeeded {
                self.moved_by(&mut all, ran, &logs[index]);
                for log in &logs[index] {
                    self.approved(&mut approvals, log);
                }
            }
            let own = logs[index].iter().filter(is_event);
            let events = own.map(|log| self.decoded(log, &questions, &signatures));
            let events = events.collect();
            let path = here.as_ref().and_then(|it| it.runs.get(index));
            let path = path.map(|it| it.path.clone()).unwrap_or_default();
            let card = TriedCard {
                from: self.party(sent.unsent.from),
                to: sent.unsent.to.map(|it| self.party(it)),
                value: sent.unsent.value,
                call: self.called(sent, &signatures),
                ended: self.ended(&ran.outcome, &path, sent),
                gas_used: ran.gas_used,
                events,
                path: self.frames(&path),
            };
            transactions.push(card);
        }
        let senders: Vec<Address> = unsent.iter().map(|it| it.from).collect();
        let mut net = all.net();
        net.sort_by_key(|(account, _)| !senders.contains(account));
        let writes = match (&here, &stage.env) {
            (Some(ran), Some(env)) => {
                Some(self.named_writes(&stage.ground, env, ran, &unsent, &taken)?)
            }
            _ => None,
        };
        let grade = here.as_ref().map(|it| it.grade);
        let is_signed = grade == Some(ValueGrade::Chain);
        // The address that a name stands for is what a node says.
        let is_named = !self.resolved.is_empty();
        let basis = match is_proven && is_signed && !is_named {
            true => ValueWord::Proven,
            false => ValueWord::Rpc,
        };
        if is_proven && !is_signed {
            self.note(UNSIGNED);
        }
        if is_proven && is_named {
            self.note(NAMED);
        }
        let base_fee = stage.head.base_fee;
        let base_fee = base_fee.filter(|_| self.engine.chain.rules == EvmRules::Ethereum);
        // One that the node ran is among those that are shown, and that it
        // stopped here is one of the differences.
        let stopped = here.as_ref().filter(|it| it.runs.len() == shown.len());
        let stopped = stopped.and_then(|it| it.stopped.clone());
        let card = SimulationCard {
            spec,
            transactions,
            stopped: stopped.map(|it| Stopped::from(it, &unsent[shown.len()..])),
            moved: self.moved(&net),
            approvals: approvals.into_iter().map(|(_, it)| it).collect(),
            writes,
            base_fee: base_fee.map(U256::from),
            compared,
        };
        let names = card.names();
        let mut answer = self.finish(Data::Simulation(Box::new(card)), names);
        answer.trust.values = ValueWord::Simulated;
        answer.trust.basis = Some(basis);
        Ok(answer)
    }

    /// Asks in one round trip what the amounts are of that a run emitted, and
    /// what these contracts are. See [`Command::names_around`].
    fn asked_around(
        &mut self,
        contracts: &[Address],
        logs: &[Vec<Log>],
    ) -> Result<Questions, QueryError> {
        self.amounts_in(logs.iter().flatten());
        let some = some_of(contracts);
        let is_event = |it: &&Log| !is_coin(it.address);
        self.settled(|command| command.names_around(&some, logs.iter().flatten().filter(is_event)))
    }

    /// Learns the first of these contracts, each once.
    pub(crate) fn learn_some(&mut self, addresses: &[Address]) {
        if let Err(error) = self.settle(&some_of(addresses)) {
            self.drop_unsettled();
            self.note(&format!("some names are missing: {error}"));
        }
    }

    /// Enters what a run moved: tokens by their events, and ETH by what the
    /// run itself says of it.
    fn moved_by(&self, ledger: &mut Ledger, ran: &Ran, logs: &[Log]) {
        for log in logs.iter().filter(|it| !is_coin(it.address)) {
            self.enter(ledger, log);
        }
        let coin = Thing::Token(Address::ZERO);
        let moves = compared::moves(&ran.logs).into_iter();
        for log in moves.filter(|it| compared::is_eth(it)) {
            let [from, to] = [1, 2].map(|at| Address::from_word(log.topics[at]));
            let count = U256::try_from_be_slice(&log.data).unwrap_or_default();
            ledger.moves(from, to, coin, count, B256::ZERO);
        }
    }

    pub(crate) fn knows(
        &self,
        contract: Address,
        selector: alloy_primitives::FixedBytes<4>,
    ) -> bool {
        let known = self.contract(contract);
        let abi = known.as_ref().and_then(|it| it.abi());
        abi.is_some_and(|(abi, _)| abi.functions().any(|it| it.selector() == selector))
    }

    /// What a transaction calls, by the ABI of what it calls.
    fn called(
        &self,
        read: &Read,
        signatures: &BTreeMap<Selector, Vec<String>>,
    ) -> Option<CallCard> {
        self.call_card(read.unsent.to?, &read.unsent.data, signatures)
    }

    pub(crate) fn call_card(
        &self,
        to: Address,
        data: &Bytes,
        signatures: &BTreeMap<Selector, Vec<String>>,
    ) -> Option<CallCard> {
        if data.is_empty() {
            return None;
        }
        let known = self.contract(to);
        let abi = known.as_ref().and_then(|it| it.abi());
        let selector = decode::selector(data).map(Selector::Function);
        let named = selector.and_then(|it| signatures.get(&it));
        let mut function = decode::function(data, abi, named.map_or(&[][..], Vec::as_slice));
        if let Some(arguments) = function.as_mut().and_then(|it| it.arguments.as_mut()) {
            self.name_accounts(arguments);
        }
        Some(CallCard {
            data: data.clone(),
            function,
        })
    }

    fn ended(&mut self, outcome: &Outcome, path: &[Frame], read: &Read) -> Ended {
        match outcome {
            Outcome::Returned(bytes) => {
                // Other code can return anything, whatever types the question
                // or a handle has for the function.
                let callee = read.unsent.to;
                let is_other = callee.is_some_and(|it| self.has_other_code(it));
                let of_abi = || self.view_of(&read.unsent);
                let view = read.view.clone().or_else(of_abi).filter(|_| !is_other);
                let outputs = view.and_then(|it| it.outputs(outcome));
                let outputs = outputs.map(|it| {
                    let mut values: Vec<Shown> = decode::shown(it);
                    self.name_accounts(&mut values);
                    values
                });
                Ended::Succeeded(match outputs {
                    Some(values) => Returned::Values(values),
                    None => Returned::Bytes(match read.unsent.to {
                        Some(_) => bytes.clone(),
                        // It is the code of the new contract.
                        None => Bytes::new(),
                    }),
                })
            }
            other => self.failed(other, path, read.unsent.to),
        }
    }

    /// The call that calldata makes, by the ABI of what it calls.
    fn view_of(&self, it: &Unsent) -> Option<ViewCall> {
        let (target, selector) = (it.to?, decode::selector(&it.data)?);
        let known = self.contract(target);
        let (abi, _) = known.as_ref()?.abi()?;
        let function = abi.functions().find(|it| it.selector() == selector)?;
        Some(ViewCall {
            function: function.clone(),
            spec: ViewSpec {
                target,
                call: it.data.clone(),
            },
        })
    }

    /// How a run ends whose result nobody has a type for. What it reverts with
    /// is read by the errors of the last contract on its path that said it,
    /// or else of `callee`.
    pub(crate) fn failed(
        &mut self,
        outcome: &Outcome,
        path: &[Frame],
        callee: Option<Address>,
    ) -> Ended {
        match outcome {
            Outcome::Returned(bytes) => Ended::Succeeded(Returned::Bytes(bytes.clone())),
            Outcome::Reverted(data) => {
                let callee = replay::source_of(path, data).or(callee);
                let callee = callee.and_then(|it| self.contract(it));
                Ended::Reverted {
                    error: error_of(self, data, callee.as_deref()),
                    data: data.clone(),
                }
            }
            Outcome::Halted(rule) => Ended::Halted(rule.clone()),
        }
    }

    /// Notes what a log says that an account allows another one. A later one
    /// takes the place of one before it for the same.
    fn approved(&self, approvals: &mut Vec<(Allowance, Approval)>, log: &Log) {
        let Some((of, allowed)) = self.allowed(log) else {
            return;
        };
        approvals.retain(|(known, _)| *known != of);
        let approval = Approval {
            owner: self.party(of.owner),
            spender: self.party(of.spender),
            token: self.party(of.token),
            through: (log.address != of.token).then(|| self.party(log.address)),
            allowed,
        };
        approvals.push((of, approval));
    }

    /// Who allows whom how much of what, when a log says so.
    fn allowed(&self, log: &Log) -> Option<(Allowance, Allowed)> {
        let known = [
            "event Approval(address indexed owner, address indexed spender, uint256 value)",
            "event Approval(address indexed owner, address indexed approved, uint256 indexed tokenId)",
            "event ApprovalForAll(address indexed owner, address indexed operator, bool approved)",
            // Permit2, which keeps an allowance for each token.
            "event Approval(address indexed owner, address indexed token, address indexed spender, uint160 amount, uint48 expiration)",
        ];
        let events = known.map(|it| alloy_json_abi::Event::parse(it).expect("it is an event"));
        let which = events.iter().position(|it| decode::is_of(it, log))?;
        let fields = decode::fields(&events[which], log)?;
        let (owner, second) = (who(&fields[0])?, who(&fields[1])?);
        let amount = |token: Address, most: U256, value: U256| match value {
            value if value.is_zero() => Allowed::Nothing,
            value if value >= most => Allowed::Everything,
            value => Allowed::Some(self.money(Thing::Token(token), value.to(), false)),
        };
        let of = Allowance {
            owner,
            spender: second,
            token: log.address,
            covers: Covers::Amount,
        };
        Some(match which {
            0 => {
                let half = U256::ONE << 255;
                (of, amount(of.token, half, count(&fields[2])?))
            }
            1 => {
                let id = count(&fields[2])?;
                let allowed = match second.is_zero() {
                    true => Allowed::Nothing,
                    false => Allowed::Item(id),
                };
                let covers = Covers::Item(id);
                (Allowance { covers, ..of }, allowed)
            }
            2 => {
                let allowed = match fields[2].value {
                    Value::Bool(true) => Allowed::EveryItem,
                    _ => Allowed::Nothing,
                };
                let covers = Covers::EveryItem;
                (Allowance { covers, ..of }, allowed)
            }
            _ => {
                let most = (U256::ONE << 160) - U256::ONE;
                let of = Allowance {
                    spender: who(&fields[2])?,
                    token: second,
                    ..of
                };
                (of, amount(of.token, most, count(&fields[3])?))
            }
        })
    }
}

/// What is said when the proofs hold and no source of trust is there.
pub(crate) const UNSIGNED: &str =
    "the state matches the header of its block, and nobody signed for that header";

/// The contracts that a run went to, so that what they emit and write has
/// names. An answer goes on without them.
fn around<'l>(
    unsent: &[Unsent],
    logs: impl Iterator<Item = &'l Log>,
    here: Option<&Simulation>,
) -> Vec<Address> {
    let mut around: Vec<Address> = unsent.iter().filter_map(|it| it.to).collect();
    let runs = here.iter().flat_map(|it| &it.runs);
    let path = runs.clone().flat_map(|it| &it.path);
    around.extend(path.filter_map(|it| it.code));
    around.extend(runs.flat_map(|it| &it.writes).map(|it| it.account));
    around.extend(logs.map(|it| it.address));
    around
}

/// The first of these that can be contracts, each once.
fn some_of(addresses: &[Address]) -> Vec<Address> {
    let mut some: Vec<Address> = Vec::new();
    for it in addresses {
        if !is_coin(*it) && !some.contains(it) && some.len() < MOST_NAMED {
            some.push(*it);
        }
    }
    some
}

/// What a thread came to. A panic in it goes on here.
fn joined<T>(it: thread::Result<T>) -> T {
    it.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// The logs of each run in the form that those of a block have. They are of no
/// block, so they say the one whose state they started from: what a token says
/// of itself is asked there.
fn placed<'l>(runs: impl Iterator<Item = &'l [SimulatedLog]>, at: Pinned) -> Vec<Vec<Log>> {
    let place = |(index, logs): (usize, &[SimulatedLog])| {
        // ETH that moves is no event of a contract, so it has no place among
        // them.
        let is_event = |it: &&SimulatedLog| !is_coin(it.address);
        let log = |(before, it): (usize, &SimulatedLog)| Log {
            address: it.address,
            topics: it.topics.clone(),
            data: it.data.clone(),
            block_number: U64::from(at.number),
            block_hash: at.hash,
            transaction_hash: B256::from(U256::from(index + 1)),
            transaction_index: U64::from(index),
            log_index: U64::from(logs[..before].iter().filter(is_event).count()),
            removed: false,
        };
        logs.iter().enumerate().map(log).collect()
    };
    runs.enumerate().map(place).collect()
}

/// The two addresses that ETH has as if it was a token.
fn is_coin(address: Address) -> bool {
    address == ethm_providers::ETH || address == compared::SYSTEM
}

/// Whether a run here can stand in for that of the node. A node that is away
/// has not said what is on its chain either.
fn can_go_on(failure: &RpcFailure) -> bool {
    matches!(failure.failure, Failure::Unsupported | Failure::Refused(_))
}

/// ETH as it is written: `0.1ether`, or a number of wei.
fn eth(text: &str) -> Result<U256, QueryError> {
    let wrong = || {
        QueryError::Usage(format!(
            "`{text}` is no amount of ETH: write 0.1ether, 5gwei or a number of wei"
        ))
    };
    let param = Param::parse("uint256").map_err(|_| wrong())?;
    let mut none = |_: &str| Err(String::new());
    let (_, words) = written(&param, text, &mut none).map_err(|_| wrong())?;
    U256::try_from_be_slice(&words).ok_or_else(wrong)
}

/// What one run says, whoever made it.
struct Ran {
    outcome: Outcome,
    gas_used: u64,
    logs: Vec<SimulatedLog>,
}

impl From<ethm_providers::Simulated> for Ran {
    fn from(it: ethm_providers::Simulated) -> Self {
        Self {
            outcome: match it.outcome {
                Called::Returned(bytes) => Outcome::Returned(bytes),
                Called::Reverted(bytes) => Outcome::Reverted(bytes),
            },
            gas_used: it.gas_used,
            logs: it.logs,
        }
    }
}

fn of_here(here: &Simulation) -> Vec<Ran> {
    let runs = here.runs.iter();
    runs.map(|it| Ran {
        outcome: it.outcome.clone(),
        gas_used: it.gas_used,
        logs: it.logs.clone(),
    })
    .collect()
}

impl Stopped {
    fn from(it: NotSent, open: &[Unsent]) -> Self {
        let sends = open.first().map(|it| (it.from, it.value));
        let (sender, value) = sends.unwrap_or_default();
        match it {
            NotSent::NotEnough { has, needs } => Self::NotEnough {
                sender,
                has,
                value,
                needs,
            },
            NotSent::Invalid(problem) => Self::Invalid(problem),
        }
    }
}
