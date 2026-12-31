//! `sim`: what transactions would do, before anybody signs them.
//!
//! What they do is what the node says of its own run, and what they write is
//! read off a run here on the same state. The two are compared, and every
//! difference is in the answer (ADR 0019). Nothing is ever signed or sent.

mod asked;
mod card;
mod compared;

use std::{collections::BTreeMap, thread};

use alloy_json_abi::Param;
use alloy_primitives::{Address, B256, Bytes, U64, U256};
use ethm_core::ValueGrade;
use ethm_providers::{
    BlockFacts, BlockRef, Called, EvmRules, Failure, FunctionName, Log, NextBlock, Pinned,
    RpcFailure, Selector, SimulatedLog, StateOverrides, Unsent,
};
use ethm_state::{Header, StatePoint};
use ethm_views::{
    Basis, BlockEnv, Frame, NotSent, Outcome, RunError, Simulation, ToldState, Value, ViewCall,
    ViewSpec, probe_getter, probe_told, simulate, written,
};

pub use asked::{Does, MOST_TRIED, SimAsked, TxText, hex};
pub use card::{
    Allowed, Approval, Ended, FrameCard, SimSpec, SimulationCard, Stopped, TriedCard, Way,
};
pub use compared::{Compared, Difference, Differs};

use crate::{
    answer::{Answer, CallCard, Data, Returned, Shown},
    badge::ValueWord,
    call::{Function, Meaning},
    decode,
    engine::{Command, HandleError, Meant, QueryError, error_of},
    events::{Ledger, Thing, count, who},
    known::Questions,
    logs, replay,
    target::Target,
    writes::{Ground, MOST_NAMED, Proofs},
};
use asked::Override;

/// The most gas of one transaction, which is the cap that Ethereum has for it
/// since EIP-7825.
const MOST_GAS: u64 = 1 << 24;

/// A token, its owner, who may take it, and the item when only one is meant.
type Allowance = (Address, Address, Address, U256);

/// A transaction that was read, with what it was written as.
struct Read {
    unsent: Unsent,
    /// The function, when the question names one.
    view: Option<ViewCall>,
}

/// What both runs start from.
struct Stage<'a> {
    ground: Ground<'a>,
    /// None on a chain that has other rules than Ethereum.
    env: Option<BlockEnv>,
    next: NextBlock,
    base_fee: Option<U256>,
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
        let at = self.pin()?.pinned();
        let from = asked.from.as_deref();
        let from = from.map(|it| self.address(it)).transpose()?;
        let mut targets = Vec::new();
        for transaction in &asked.transactions {
            targets.push(self.receiver(transaction)?);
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
                targets.push(Some(target));
            }
            overrides.push(it);
        }
        let mut contracts: Vec<Address> = targets.iter().flatten().copied().collect();
        contracts.sort_unstable();
        contracts.dedup();
        let facts = self.settle_beside(&contracts, |rpc| Ok(rpc.facts(at)?))??;
        let stage = self.stage(proofs, header, &facts)?;

        let mut read = Vec::new();
        let count = asked.transactions.len() as u64;
        let gas = MOST_GAS.min(facts.gas_limit / count);
        for (transaction, to) in asked.transactions.iter().zip(&targets) {
            let sender = from.as_ref().map(|it| it.address);
            read.push(self.read_one(transaction, *to, sender, gas)?);
        }
        let mut taken = StateOverrides::default();
        for it in &overrides {
            self.take(it, &stage, &mut taken)?;
        }
        let spec = SimSpec::new(at, read.iter().map(|it| &it.unsent), &taken);
        self.tried(spec, read, &taken, &stage)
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
        self.at = BlockRef::At(spec.at);
        let header = match proofs {
            Some(proofs) => {
                let header = proofs.state.header(spec.at.hash)?;
                self.hold(crate::engine::head_of(&header));
                Some(header)
            }
            None => None,
        };
        let at = self.pin()?.pinned();
        let (transactions, taken) = spec.parts();
        let contracts: Vec<Address> = transactions.iter().filter_map(|it| it.to).collect();
        for it in &transactions {
            if let Some(to) = it.to {
                let selector = decode::selector(&it.data).map(FunctionName::Selector);
                self.wants(to, selector);
            }
        }
        let facts = self.settle_beside(&contracts, |rpc| Ok(rpc.facts(at)?))??;
        let stage = self.stage(proofs, header, &facts)?;
        let read = transactions
            .into_iter()
            .map(|unsent| Read { unsent, view: None });
        self.tried(*spec, read.collect(), &taken, &stage)
    }

    /// Holds the command to a block with a checked header. Tokens still say
    /// what they are: what is proven is the state that a run starts from.
    pub(crate) fn checked(&mut self, proofs: Proofs<'_>) -> Result<Header, QueryError> {
        let newest = proofs.state.head()?.latest;
        let header = logs::checked_block(proofs.state, self.asked_at, &newest)?;
        self.hold(crate::engine::head_of(&header));
        Ok(header)
    }

    fn stage<'p>(
        &self,
        proofs: Option<Proofs<'p>>,
        header: Option<Header>,
        facts: &BlockFacts,
    ) -> Result<Stage<'p>, QueryError> {
        let at = Pinned {
            number: facts.number,
            hash: facts.hash,
        };
        let base_fee = facts.base_fee_per_gas.map(|it| U256::from(it.to::<u64>()));
        let base_fee = base_fee.filter(|_| self.engine.chain.rules == EvmRules::Ethereum);
        if let (Some(proofs), Some(header)) = (proofs, header) {
            // What the header says of the next block goes to the node as well.
            let next = BlockEnv::next_of(&header);
            let env = BlockEnv::after(proofs.state, &header).map_err(RunError::from)?;
            return Ok(Stage {
                ground: Ground::Proven(proofs, Box::new(header)),
                env: Some(env),
                next,
                base_fee,
            });
        }
        let next = NextBlock::after(
            facts.number,
            facts.timestamp,
            facts.gas_limit,
            facts.beneficiary,
        );
        Ok(Stage {
            ground: Ground::Told(Box::new(ToldState::new(self.rpc.until(self.until), at))),
            env: BlockEnv::told_after(&self.engine.chain, at, next),
            next,
            base_fee,
        })
    }

    // --- What was written ---

    /// Whom a transaction calls, and what for.
    fn receiver(&mut self, it: &TxText) -> Result<Option<Address>, QueryError> {
        let (target, function) = match &it.does {
            Does::Raw(raw) => {
                let chain_id = self.engine.chain.chain_id;
                let read = asked::signed(raw, chain_id).map_err(QueryError::Usage)?;
                if let Some(to) = read.to {
                    let selector = decode::selector(&read.data).map(FunctionName::Selector);
                    self.wants(to, selector);
                }
                return Ok(read.to);
            }
            Does::Data { to: None, .. } => return Ok(None),
            Does::Data { to: Some(to), data } => {
                (to, decode::selector(data).map(FunctionName::Selector))
            }
            Does::Call(call) => {
                let target = Target::read(&call.target).map_err(QueryError::Usage)?;
                // `@v1` is a call with its arguments, and can be tried too.
                if let (Target::Handle(handle), None) = (&target, &call.function)
                    && let Meant::View(view) = self.handles.resolve(handle)?
                {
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
        it: &TxText,
        to: Option<Address>,
        from: Option<Address>,
        gas: u64,
    ) -> Result<Read, QueryError> {
        if let Does::Raw(raw) = &it.does {
            if it.from.is_some() || it.value.is_some() {
                return Err(QueryError::Usage(
                    "a signed transaction says itself who sends it and how much".into(),
                ));
            }
            let chain_id = self.engine.chain.chain_id;
            let read = asked::signed(raw, chain_id).map_err(QueryError::Usage)?;
            let gas = Some(read.gas.unwrap_or(gas).min(MOST_GAS));
            return Ok(Read {
                unsent: Unsent { gas, ..read },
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
                let ((slot, lo, bits), before) = self.slot_of(&view, function, target, stage)?;
                let before = taken.slots.get(&(target, slot)).copied().unwrap_or(before);
                let output = view.function.outputs.first();
                let output = output.ok_or_else(|| {
                    QueryError::Usage(format!("{function} returns nothing that could be set"))
                })?;
                let word = self.word(output, value)?;
                let mask = match bits {
                    256 => U256::MAX,
                    bits => ((U256::ONE << bits) - U256::ONE) << lo,
                };
                let value = (word << lo) & mask;
                if (value >> lo) != word {
                    return Err(QueryError::Usage(format!(
                        "{value} does not fit in what {function} returns"
                    )));
                }
                taken.slots.insert((target, slot), (before & !mask) | value);
            }
        }
        Ok(())
    }

    /// The slot that a function returns, its bits there, and what it holds.
    /// One that works its answer out has none.
    fn slot_of(
        &self,
        view: &ViewCall,
        function: &str,
        target: Address,
        stage: &Stage<'_>,
    ) -> Result<((U256, u16, u16), U256), QueryError> {
        let env = stage.env.as_ref().ok_or_else(|| {
            QueryError::Usage(format!(
                "the slot behind {function} is found by a run here, and {} has rules of its own: name it, as slot:{target}:<slot>=<value>",
                self.engine.chain.name
            ))
        })?;
        let probe = match &stage.ground {
            Ground::Told(state) => probe_told(state, env, &view.spec)?,
            Ground::Proven(proofs, header) => {
                let state = proofs.state.at(StatePoint::end(header.hash()))?;
                probe_getter(state, env, &view.spec).map_err(RunError::from)?
            }
        };
        let getter = probe.getter.map_err(|reason| {
            QueryError::Usage(format!(
                "{function} is no getter of one slot, since {reason}: name the slot behind it, as slot:{target}:<slot>=<value>"
            ))
        })?;
        let before = match &stage.ground {
            Ground::Told(state) => state.word(target, getter.slot)?,
            Ground::Proven(proofs, header) => {
                let state = proofs.state.at(StatePoint::end(header.hash()))?;
                state.slot(target, getter.slot)?
            }
        };
        Ok(((getter.slot, getter.lo, getter.bits), before))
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
    fn run_both(
        &mut self,
        stage: &Stage<'_>,
        taken: &StateOverrides,
        unsent: &[Unsent],
        at: Pinned,
    ) -> Result<Tried, QueryError> {
        let rpc = self.rpc.until(self.until);
        let (node, here, around) = thread::scope(|scope| {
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
            let node = joined(node.join());
            let around = node.as_ref().ok().and_then(|ran| {
                let logs = placed(ran.iter().map(|it| &it.logs[..]), at);
                self.learn_around(unsent, logs.iter().flatten(), None);
                let questions = self.asked_around(unsent, &logs).ok()?;
                Some((logs, questions))
            });
            (node, here.map(|it| joined(it.join())), around)
        });
        let is_proven = matches!(stage.ground, Ground::Proven(..));
        let here = match here.transpose() {
            // The node has said what there is to say. Only what this program
            // adds to it is missing.
            Err(QueryError::Node(_)) if node.is_ok() && !is_proven => None,
            here => here?,
        };
        Ok(Tried { node, here, around })
    }

    fn tried(
        mut self,
        spec: SimSpec,
        read: Vec<Read>,
        taken: &StateOverrides,
        stage: &Stage<'_>,
    ) -> Result<Answer, QueryError> {
        let at = spec.at;
        let unsent: Vec<Unsent> = read.iter().map(|it| it.unsent.clone()).collect();
        let Tried { node, here, around } = self.run_both(stage, taken, &unsent, at)?;
        let is_proven = matches!(stage.ground, Ground::Proven(..));
        let (compared, shown) = match (node, &here) {
            (Ok(node), Some(here)) => {
                let compared = Compared::of(&node, &here.runs);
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
        self.learn_around(&unsent, logs.iter().flatten(), here.as_ref());
        let questions = match around {
            Some((of, questions)) if of == logs => questions,
            _ => self.asked_around(&unsent, &logs)?,
        };
        let around = |it: &&Log| !is_coin(it.address);
        let open = unsent.iter().filter(|it| it.to.is_some());
        let open = open.filter_map(|it| Some((it.to?, decode::selector(&it.data)?)));
        let open = open.filter(|(to, selector)| !self.knows(*to, *selector));
        let open: Vec<Selector> = open.map(|(_, it)| Selector::Function(it)).collect();
        let emitted = logs.iter().flatten().filter(around);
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
            let own = logs[index].iter().filter(around);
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
            (Some(ran), Some(env)) => Some(self.named_writes(&stage.ground, env, ran, &unsent)?),
            _ => None,
        };
        let grade = here.as_ref().map(|it| it.grade);
        let basis = match is_proven && grade == Some(ValueGrade::Chain) {
            true => ValueWord::Proven,
            false => ValueWord::Rpc,
        };
        if is_proven && basis != ValueWord::Proven {
            self.note(UNSIGNED);
        }
        let stopped = here.as_ref().and_then(|it| it.stopped.clone());
        let card = SimulationCard {
            spec,
            transactions,
            stopped: stopped.map(|it| Stopped::from(it, &unsent[shown.len()..])),
            moved: self.moved(&net),
            approvals: approvals.into_iter().map(|(_, it)| it).collect(),
            writes,
            base_fee: stage.base_fee,
            compared,
        };
        let names = card.names();
        let mut answer = self.finish(Data::Simulation(Box::new(card)), names);
        answer.trust.values = ValueWord::Simulated;
        answer.trust.basis = Some(basis);
        Ok(answer)
    }

    /// Asks what the amounts are of that a run emitted.
    fn asked_around(
        &mut self,
        unsent: &[Unsent],
        logs: &[Vec<Log>],
    ) -> Result<Questions, QueryError> {
        self.amounts_in(logs.iter().flatten());
        let to: Vec<Address> = unsent.iter().filter_map(|it| it.to).collect();
        let around = |it: &&Log| !is_coin(it.address);
        self.settled(|command| command.names_around(&to, logs.iter().flatten().filter(around)))
    }

    /// Learns the contracts that a run went to, so that what they emit and
    /// write has names. An answer goes on without them.
    fn learn_around<'l>(
        &mut self,
        unsent: &[Unsent],
        logs: impl Iterator<Item = &'l Log>,
        here: Option<&Simulation>,
    ) {
        let mut around: Vec<Address> = unsent.iter().filter_map(|it| it.to).collect();
        let runs = here.iter().flat_map(|it| &it.runs);
        around.extend(
            runs.clone()
                .flat_map(|it| &it.path)
                .filter_map(|it| it.code),
        );
        around.extend(runs.flat_map(|it| &it.writes).map(|it| it.account));
        around.extend(logs.map(|it| it.address));
        self.learn_some(&around);
    }

    /// Learns the first of these contracts, each once.
    pub(crate) fn learn_some(&mut self, addresses: &[Address]) {
        let mut some: Vec<Address> = Vec::new();
        for it in addresses {
            if !is_coin(*it) && !some.contains(it) && some.len() < MOST_NAMED {
                some.push(*it);
            }
        }
        if let Err(error) = self.settle(&some) {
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
        for log in compared::moves(&ran.logs).filter(|it| compared::is_eth(it)) {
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
                let of_abi = || self.view_of(&read.unsent);
                let view = read.view.clone().or_else(of_abi);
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
        let Some((owner, spender, token, item, allowed)) = self.allowed(log) else {
            return;
        };
        let key = (token, owner, spender, item);
        approvals.retain(|(known, _)| *known != key);
        let approval = Approval {
            owner: self.party(owner),
            spender: self.party(spender),
            token: self.party(token),
            through: (log.address != token).then(|| self.party(log.address)),
            allowed,
        };
        approvals.push((key, approval));
    }

    /// Who allows whom how much of what, when a log says so.
    fn allowed(&self, log: &Log) -> Option<(Address, Address, Address, U256, Allowed)> {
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
        let own = log.address;
        let (owner, second) = (who(&fields[0])?, who(&fields[1])?);
        let of = |token: Address, most: U256, value: U256| match value {
            value if value.is_zero() => Allowed::Nothing,
            value if value >= most => Allowed::Everything,
            value => Allowed::Some(self.money(Thing::Token(token), value.to(), false)),
        };
        Some(match which {
            0 => {
                let half = U256::ONE << 255;
                let allowed = of(own, half, count(&fields[2])?);
                (owner, second, own, U256::ZERO, allowed)
            }
            1 => {
                let id = count(&fields[2])?;
                let allowed = match second.is_zero() {
                    true => Allowed::Nothing,
                    false => Allowed::Item(id),
                };
                (owner, second, own, id, allowed)
            }
            2 => {
                let allowed = match fields[2].value {
                    Value::Bool(true) => Allowed::EveryItem,
                    _ => Allowed::Nothing,
                };
                (owner, second, own, U256::MAX, allowed)
            }
            _ => {
                let spender = who(&fields[2])?;
                let most = (U256::ONE << 160) - U256::ONE;
                let allowed = of(second, most, count(&fields[3])?);
                (owner, spender, second, U256::ZERO, allowed)
            }
        })
    }
}

/// What is said when the proofs hold and no source of trust is there.
pub(crate) const UNSIGNED: &str =
    "the state matches the header of its block, and nobody signed for that header";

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
            NotSent::NotEnough { has, .. } => Self::NotEnough { sender, has, value },
            NotSent::Invalid(problem) => Self::Invalid(problem),
        }
    }
}
