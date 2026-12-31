//! The sync-committee light client: trusted block hashes with no trusted
//! node.
//!
//! 512 validators sign each beacon block head for about 27 hours at a time.
//! From one checkpoint, their signatures lead to every later head. The
//! checks are those of `helios-consensus-core`. This module fetches the
//! messages, adds two checks that crate does not make yet, and decides which
//! execution block a signed header stands for.

use std::{
    sync::{Mutex, PoisonError},
    thread,
    time::{Duration, Instant, SystemTime},
};

use alloy_primitives::B256;
use ethm_providers::Endpoint;
use helios_consensus_core::{
    apply_bootstrap, apply_finality_update, apply_optimistic_update, apply_update,
    calc_sync_period,
    consensus_spec::MainnetConsensusSpec as Spec,
    errors::ConsensusError,
    expected_current_slot, get_bits,
    types::{
        Bootstrap, FinalityUpdate, Fork, Forks, GenericUpdate, LightClientHeader, LightClientStore,
        OptimisticUpdate, SyncCommittee, Update, bls::PublicKey,
    },
    verify_bootstrap, verify_finality_update, verify_optimistic_update, verify_update,
};
use serde_json::{Value, json};
use tree_hash::TreeHash;

use crate::{
    chain::Chain,
    store::Store,
    trust::{Anchor, HeadTrust, TrustError, TrustedHead},
};

/// How long an anchor is used before asking again, and how long a start that
/// failed is not tried again. A slot is 12 seconds.
const FRESH: Duration = Duration::from_secs(4);
/// The most sync periods one request asks for.
const MAX_PERIODS: u64 = 128;
/// How old a saved checkpoint may be, in slots: 14 days. Validators that
/// left after it could sign another chain without a loss.
const MAX_SAVED_AGE: u64 = 14 * 24 * 3600 / 12;
/// How old the newest signed slot may be: two epochs, about 13 minutes. A
/// node that keeps back what committees signed since then shows a chain that
/// is real and over, and nothing but the clock can tell.
const MAX_BEHIND: u64 = 64;
/// How old the newest final slot may be: one sync period, about 27 hours. A
/// final block is what every older one is measured against, and a chain that
/// does not finalize for that long needs a human.
const MAX_FINAL_AGE: u64 = 8_192;

fn refused(what: &'static str, why: impl ToString) -> TrustError {
    TrustError::Refused {
        what,
        why: why.to_string(),
    }
}

fn read<T: serde::de::DeserializeOwned>(what: &'static str, json: &Value) -> Result<T, TrustError> {
    serde_json::from_value(json.clone()).map_err(|error| refused(what, error))
}

/// Refuses a sync committee with the identity element as a key. Such a key
/// adds nothing to a signature, so its bit would count as a vote nobody
/// cast. Delete this when `helios-consensus-core` makes the check
/// (a16z/helios#871).
fn no_identity_key(what: &'static str, committee: &SyncCommittee<Spec>) -> Result<(), TrustError> {
    // The one encoding of the point that BLS takes: the bits for compressed
    // and infinity, and zeros.
    let identity: PublicKey = read(what, &json!(format!("0xc0{}", "00".repeat(47))))?;
    if committee.pubkeys.contains(&identity) || committee.aggregate_pubkey == identity {
        return Err(refused(what, "a committee key is the identity element"));
    }
    Ok(())
}

/// Refuses an update whose finalized header is empty and whose proof of it
/// is not. `helios-consensus-core` reads that as an update with no finality
/// and skips the proof. This looks at what that crate reads, since JSON has
/// more than one way to write a zero. Delete it when the crate makes the
/// check (a16z/helios#872).
fn no_empty_finality(what: &'static str, update: &GenericUpdate<Spec>) -> Result<(), TrustError> {
    if update.finalized_header.is_none() && update.finality_branch.is_some() {
        return Err(refused(what, "a finality proof for an empty header"));
    }
    Ok(())
}

/// The execution block a beacon header stands for. The check of the header
/// covers this hash, before Gloas as part of the execution payload header.
fn execution_block(header: &LightClientHeader) -> Option<B256> {
    match header {
        LightClientHeader::Bellatrix(_) => None,
        LightClientHeader::Gloas(header) => Some(header.execution_block_hash),
        header => header.execution().ok().map(|payload| *payload.block_hash()),
    }
    .filter(|hash| !hash.is_zero())
}

/// What the committees have signed for so far. It holds no connection and
/// reads no clock, so the same messages always give the same answer.
struct Signed {
    chain: Chain,
    store: LightClientStore<Spec>,
}

impl Signed {
    fn forks(chain: Chain) -> Forks {
        let [
            genesis,
            altair,
            bellatrix,
            capella,
            deneb,
            electra,
            fulu,
            gloas,
        ] = chain.config().forks.map(|(epoch, fork_version)| Fork {
            epoch,
            fork_version,
        });
        Forks {
            genesis,
            altair,
            bellatrix,
            capella,
            deneb,
            electra,
            fulu,
            gloas,
        }
    }

    /// Starts at a checkpoint: the beacon block root whose committee is
    /// trusted.
    fn start(chain: Chain, checkpoint: B256, bootstrap: &Value) -> Result<Self, TrustError> {
        const WHAT: &str = "the checkpoint's committee";
        let bootstrap: Bootstrap<Spec> = read(WHAT, bootstrap)?;
        no_identity_key(WHAT, bootstrap.current_sync_committee())?;
        verify_bootstrap(&bootstrap, checkpoint, &Self::forks(chain))
            .map_err(|error| refused(WHAT, error))?;
        let mut store = LightClientStore::default();
        apply_bootstrap(&mut store, &bootstrap);
        Ok(Self { chain, store })
    }

    fn finalized_slot(&self) -> u64 {
        self.store.finalized_header.beacon().slot
    }

    fn latest_slot(&self) -> u64 {
        self.store.optimistic_header.beacon().slot
    }

    /// Refuses a head that less than two thirds of the committee signed for.
    /// The light client protocol takes fewer, and leaves it to the reader to
    /// say how sure it wants to be.
    fn supermajority(what: &'static str, update: &GenericUpdate<Spec>) -> Result<(), TrustError> {
        let signed = get_bits::<Spec>(&update.sync_aggregate.sync_committee_bits);
        if signed * 3 < 512 * 2 {
            return Err(refused(
                what,
                format!("{signed} of 512 validators signed, two thirds are needed"),
            ));
        }
        Ok(())
    }

    /// Takes one message, and leaves everything as it is when the message is
    /// refused. One that is older than what is known is not an error.
    fn take<U>(
        &mut self,
        what: &'static str,
        json: &Value,
        slot: u64,
        verify: impl Fn(&U, u64, &LightClientStore<Spec>, B256, &Forks) -> Result<(), String>,
        apply: impl Fn(&mut LightClientStore<Spec>, &U) -> Option<B256>,
    ) -> Result<(), TrustError>
    where
        U: serde::de::DeserializeOwned,
        for<'a> GenericUpdate<Spec>: From<&'a U>,
    {
        let update: U = read(what, json)?;
        let read = GenericUpdate::from(&update);
        no_empty_finality(what, &read)?;
        if let Some(committee) = &read.next_sync_committee {
            no_identity_key(what, committee)?;
        }
        let root = self.chain.config().genesis_root;
        match verify(&update, slot, &self.store, root, &Self::forks(self.chain)) {
            Ok(()) => {}
            Err(why) if why == ConsensusError::NotRelevant.to_string() => return Ok(()),
            Err(why) => return Err(refused(what, why)),
        }
        Self::supermajority(what, &read)?;
        apply(&mut self.store, &update);
        Ok(())
    }

    fn next_period(&mut self, update: &Value, slot: u64) -> Result<(), TrustError> {
        self.take::<Update<Spec>>(
            "a committee update",
            update,
            slot,
            |update, slot, store, root, forks| {
                verify_update(update, slot, store, root, forks).map_err(|error| error.to_string())
            },
            apply_update,
        )
    }

    fn finality(&mut self, update: &Value, slot: u64) -> Result<(), TrustError> {
        self.take::<FinalityUpdate<Spec>>(
            "a finality update",
            update,
            slot,
            |update, slot, store, root, forks| {
                verify_finality_update(update, slot, store, root, forks)
                    .map_err(|error| error.to_string())
            },
            apply_finality_update,
        )
    }

    fn head(&mut self, update: &Value, slot: u64) -> Result<(), TrustError> {
        self.take::<OptimisticUpdate<Spec>>(
            "a head update",
            update,
            slot,
            |update, slot, store, root, forks| {
                verify_optimistic_update(update, slot, store, root, forks)
                    .map_err(|error| error.to_string())
            },
            apply_optimistic_update,
        )
    }

    /// Refuses what is signed for and over: only the clock can tell that a
    /// node keeps back what came after it.
    fn fresh_at(&self, slot: u64) -> Result<(), TrustError> {
        for (what, newest, most) in [
            ("the head", self.latest_slot(), MAX_BEHIND),
            ("the final block", self.finalized_slot(), MAX_FINAL_AGE),
        ] {
            let behind = slot.saturating_sub(newest);
            if behind > most {
                return Err(refused(
                    what,
                    format!("the newest signed one is {behind} slots old"),
                ));
            }
        }
        Ok(())
    }

    fn anchor(&self) -> Option<Anchor> {
        Some(Anchor {
            latest: execution_block(&self.store.optimistic_header)?,
            finalized: execution_block(&self.store.finalized_header)?,
        })
    }
}

struct Synced {
    signed: Signed,
    /// Who named the checkpoint.
    from: String,
    /// The slot of the checkpoint on disk, or 0 when there is none.
    kept: u64,
    asked: Instant,
    /// Why the last update did not come.
    missed: Option<TrustError>,
}

/// What came of following the committees so far.
#[derive(Default)]
enum Held {
    /// Nobody asked yet.
    #[default]
    Nothing,
    /// There was no committee to start from. One question of a reader asks
    /// for the head many times, and a node that is away is asked once.
    Failed { why: TrustError, at: Instant },
    /// The committees are followed from a checkpoint.
    Following(Box<Synced>),
}

/// The checkpoint an earlier run left on disk.
struct Saved {
    root: B256,
    from: String,
    /// Its committee as a beacon node served it. Builds before this one kept
    /// none.
    bootstrap: Value,
}

/// Trust that follows the sync committees from a checkpoint.
///
/// The checkpoint is, in this order: the one the user gave, the one of the
/// last run when it is under 14 days old, or the one a checkpoint service
/// names. That last one is used only when the beacon node, which someone else
/// runs, knows the same block and has its committee.
///
/// A checkpoint is kept with its committee, so the next run starts from it
/// with no request: the committee is checked against the block root again,
/// and nothing on disk is trusted for more than that root. Beacon nodes
/// forget old committees, and a root alone would then lead nowhere.
pub struct BeaconLightClient {
    chain: Chain,
    beacon: Endpoint,
    checkpoints: Endpoint,
    given: Option<B256>,
    store: Store,
    clock: fn() -> SystemTime,
    held: Mutex<Held>,
}

impl BeaconLightClient {
    /// A light client that asks the beacon node at `beacon_url`. It keeps
    /// its checkpoint in `store`.
    pub fn new(chain: Chain, beacon_url: &str, checkpoint: Option<B256>, store: Store) -> Self {
        Self {
            chain,
            beacon: Endpoint::new(beacon_url),
            checkpoints: Endpoint::new(chain.config().checkpoint_url),
            given: checkpoint,
            store,
            clock: SystemTime::now,
            held: Mutex::default(),
        }
    }

    fn get(&self, endpoint: &Endpoint, path: &str) -> Result<Value, TrustError> {
        let body = endpoint
            .get(path)?
            .ok_or_else(|| endpoint.failed(format!("does not have {path}")))?;
        serde_json::from_slice(&body).map_err(|error| endpoint.failed(error).into())
    }

    fn light(&self, message: &str) -> Result<Value, TrustError> {
        self.get(
            &self.beacon,
            &format!("/eth/v1/beacon/light_client/{message}"),
        )
    }

    fn slot_now(&self) -> u64 {
        expected_current_slot((self.clock)(), self.chain.config().genesis_time)
    }

    fn saved(&self) -> Option<Saved> {
        let mut saved = self.store.checkpoint()?;
        Some(Saved {
            root: saved["root"].as_str()?.parse().ok()?,
            from: saved["from"].as_str()?.into(),
            bootstrap: saved["bootstrap"].take(),
        })
    }

    /// Puts a checkpoint on disk with its committee, and gives its slot.
    fn keep(&self, root: B256, from: &str, signed: &Signed, bootstrap: &Value) -> u64 {
        let slot = signed.finalized_slot();
        self.store.keep_checkpoint(&json!({
            "root": root,
            "slot": slot,
            "from": from,
            "bootstrap": bootstrap,
        }));
        slot
    }

    fn start(&self) -> Result<Synced, TrustError> {
        let synced = |signed, from, kept| Synced {
            signed,
            from,
            kept,
            asked: Instant::now(),
            missed: None,
        };
        let fetched = |root: B256, from: String| -> Result<Synced, TrustError> {
            let bootstrap = self.light(&format!("bootstrap/{root}"))?;
            let signed = Signed::start(self.chain, root, &bootstrap["data"])?;
            let kept = self.keep(root, &from, &signed, &bootstrap["data"]);
            Ok(synced(signed, from, kept))
        };
        let saved = self.saved();
        // A changed file is a failed check, and then it is as if it had held
        // the root alone.
        let from_disk = |saved: &Saved| {
            let signed = Signed::start(self.chain, saved.root, &saved.bootstrap).ok()?;
            let slot = signed.finalized_slot();
            Some(synced(signed, saved.from.clone(), slot))
        };
        if let Some(given) = self.given {
            let from = "given by the user".to_owned();
            let same = saved.filter(|saved| saved.root == given);
            return match same.as_ref().and_then(from_disk) {
                Some(synced) => Ok(Synced { from, ..synced }),
                None => fetched(given, from),
            };
        }
        if let Some(saved) = saved {
            // How old it is, the block says that the root is of. The slot in
            // the file is for a reader of the file.
            let recent = |slot| self.slot_now().saturating_sub(slot) < MAX_SAVED_AGE;
            match from_disk(&saved).map_or_else(|| fetched(saved.root, saved.from), Ok) {
                Ok(synced) if recent(synced.kept) => return Ok(synced),
                // It is too old. Or the node has no such committee any more,
                // or is away, which the next request will tell.
                Ok(_) | Err(TrustError::Backend(_)) => {}
                refused => return refused,
            }
        }
        let status = self.get(&self.checkpoints, "/checkpointz/v1/status")?;
        let root = status["data"]["finality"]["finalized"]["root"]
            .as_str()
            .and_then(|root| root.parse().ok())
            .ok_or_else(|| self.checkpoints.failed("names no finalized block"))?;
        let from = format!("{} and {}", self.checkpoints.name(), self.beacon.name());
        fetched(root, from)
    }

    /// Follows the committees that signed since, one sync period at a time.
    fn next_periods(&self, signed: &mut Signed, slot: u64) -> Result<(), TrustError> {
        let period = calc_sync_period::<Spec>;
        while period(signed.finalized_slot()) < period(slot) {
            let from = period(signed.finalized_slot());
            let count = (period(slot) - from + 1).min(MAX_PERIODS);
            let updates = self.light(&format!("updates?start_period={from}&count={count}"))?;
            for update in updates.as_array().into_iter().flatten() {
                signed.next_period(&update["data"], slot)?;
            }
            // The committee of a new period signs before anything in that
            // period is final, and then there is nothing more to get.
            if period(signed.finalized_slot()) == from {
                break;
            }
        }
        Ok(())
    }

    fn advance(&self, synced: &mut Synced) -> Result<(), TrustError> {
        let slot = self.slot_now();
        let before = synced.signed.finalized_slot();
        // The three do not depend on each other. They are taken in the order
        // the protocol has them.
        let (periods, finality, head) = thread::scope(|scope| {
            let finality = scope.spawn(|| self.light("finality_update"));
            let head = scope.spawn(|| self.light("optimistic_update"));
            let periods = self.next_periods(&mut synced.signed, slot);
            let died = |panic| std::panic::resume_unwind(panic);
            (
                periods,
                finality.join().unwrap_or_else(died),
                head.join().unwrap_or_else(died),
            )
        });
        periods?;
        synced.signed.finality(&finality?["data"], slot)?;
        synced.signed.head(&head?["data"], slot)?;
        if synced.signed.finalized_slot() > before {
            self.renew(synced);
        }
        Ok(())
    }

    /// Moves the checkpoint on disk to the final block once a sync period, so
    /// that it does not get too old to start from. A node that does not have
    /// the committee of that block is asked again with the next final one,
    /// and the older checkpoint stays.
    fn renew(&self, synced: &mut Synced) {
        let period = calc_sync_period::<Spec>;
        if period(synced.signed.finalized_slot()) <= period(synced.kept) {
            return;
        }
        let header = &synced.signed.store.finalized_header;
        let root = header.beacon().tree_hash_root();
        let Ok(bootstrap) = self.light(&format!("bootstrap/{root}")) else {
            return;
        };
        if let Ok(signed) = Signed::start(self.chain, root, &bootstrap["data"]) {
            synced.kept = self.keep(root, &synced.from, &signed, &bootstrap["data"]);
        }
    }

    /// The committees as they are known now, asked for again when that was
    /// some seconds ago.
    fn followed<'a>(&self, held: &'a mut Held) -> Result<&'a Synced, TrustError> {
        let at = match held {
            Held::Nothing => None,
            Held::Failed { at, .. } => Some(*at),
            Held::Following(synced) => Some(synced.asked),
        };
        if at.is_none_or(|at| at.elapsed() >= FRESH) {
            if !matches!(held, Held::Following(_)) {
                *held = match self.start() {
                    Ok(synced) => Held::Following(Box::new(synced)),
                    Err(why) => Held::Failed {
                        why,
                        at: Instant::now(),
                    },
                };
            }
            if let Held::Following(synced) = held {
                // A missed update leaves the older head, which is still
                // signed.
                synced.missed = self.advance(synced).err();
                synced.asked = Instant::now();
            }
        }
        match held {
            Held::Following(synced) => Ok(synced),
            Held::Failed { why, .. } => Err(why.clone()),
            Held::Nothing => unreachable!("it was started above"),
        }
    }
}

impl TrustedHead for BeaconLightClient {
    fn anchor(&self) -> Result<Option<Anchor>, TrustError> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let synced = self.followed(&mut held)?;
        // An older head that is still signed does not make up for a forged
        // one. For a beacon node that is away for a moment it does.
        if let Some(refused @ TrustError::Refused { .. }) = &synced.missed {
            return Err(refused.clone());
        }
        if let Err(old) = synced.signed.fresh_at(self.slot_now()) {
            return Err(synced.missed.clone().unwrap_or(old));
        }
        synced
            .signed
            .anchor()
            .map(Some)
            .ok_or_else(|| refused("the head", "it names no execution block"))
    }

    /// Whoever follows the committees right now holds the lock while they are
    /// asked, and that is not waited for either.
    fn at_hand(&self) -> Option<Anchor> {
        let held = self.held.try_lock().ok()?;
        let Held::Following(synced) = &*held else {
            return None;
        };
        let is_refused = matches!(synced.missed, Some(TrustError::Refused { .. }));
        let is_fresh = synced.signed.fresh_at(self.slot_now()).is_ok();
        synced.signed.anchor().filter(|_| is_fresh && !is_refused)
    }

    fn trust(&self) -> HeadTrust {
        let held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        match &*held {
            Held::Following(synced) => HeadTrust::SyncCommittee {
                checkpoint: synced.from.clone(),
                slot: synced.signed.latest_slot(),
            },
            Held::Nothing | Held::Failed { .. } => HeadTrust::Unchecked,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use alloy_primitives::b256;

    use super::*;
    use crate::{BackendError, served::Served};

    /// What a Hoodi beacon node served for one checkpoint. The hashes below
    /// are what an execution node has at those two slots.
    const RECORDED: &str = include_str!("../../../fixtures/light-client/hoodi-4703829.json");
    const LATEST: B256 = b256!("031d5571f222768a74da0c4c30a781671704c59a4aa56e9fcf45bbc3ff6d01e9");
    const FINALIZED: B256 =
        b256!("ad1ea1ba62bb0ac7a8c8735821da3102e686142ea08abcb6621684f1085fc773");
    /// The slot at which it was recorded. Nothing here reads the clock.
    const NOW: u64 = 4_703_830;

    fn recorded() -> Value {
        serde_json::from_str(RECORDED).unwrap()
    }

    /// Follows the recorded messages, each as it was changed.
    fn follow(messages: &Value) -> Result<Signed, TrustError> {
        let checkpoint = messages["checkpoint"].as_str().unwrap().parse().unwrap();
        let mut signed = Signed::start(Chain::Hoodi, checkpoint, &messages["bootstrap"])?;
        signed.finality(&messages["finality_update"], NOW)?;
        signed.head(&messages["optimistic_update"], NOW)?;
        Ok(signed)
    }

    fn reason(messages: &Value) -> String {
        follow(messages).err().expect("it was taken").to_string()
    }

    #[test]
    fn recorded_messages_lead_to_the_blocks_an_execution_node_has() {
        let mut signed = follow(&recorded()).unwrap();
        let anchor = signed.anchor().unwrap();
        assert_eq!((anchor.latest, anchor.finalized), (LATEST, FINALIZED));
        assert_eq!(signed.latest_slot(), 4_703_828);
        // The next committee is signed for too, and an older message changes
        // nothing.
        signed.next_period(&recorded()["update"], NOW).unwrap();
        signed.head(&recorded()["optimistic_update"], NOW).unwrap();
        assert_eq!(signed.anchor(), Some(anchor));
    }

    #[test]
    fn a_checkpoint_takes_only_its_own_committee() {
        let mut other = recorded();
        other["checkpoint"] = json!(B256::repeat_byte(1));
        assert!(reason(&other).contains("the checkpoint's committee"));
    }

    /// One thing wrong at a time, and none of them is taken.
    #[test]
    fn a_message_with_one_thing_wrong_is_refused() {
        let mut signed_for = recorded();
        let bits = &mut signed_for["optimistic_update"]["sync_aggregate"]["sync_committee_bits"];
        let mut bytes: alloy_primitives::Bytes = serde_json::from_value(bits.clone()).unwrap();
        bytes = bytes
            .iter()
            .enumerate()
            .map(|(at, byte)| if at == 0 { byte ^ 1 } else { *byte })
            .collect();
        *bits = json!(bytes);
        assert!(reason(&signed_for).contains("a head update"));

        let mut other_block = recorded();
        other_block["optimistic_update"]["attested_header"]["beacon"]["state_root"] =
            json!(B256::repeat_byte(1));
        assert!(reason(&other_block).contains("a head update"));

        let mut other_final = recorded();
        other_final["finality_update"]["finalized_header"]["beacon"]["state_root"] =
            json!(B256::repeat_byte(1));
        assert!(reason(&other_final).contains("a finality update"));
    }

    /// The light client protocol takes one signature of 512. A head that a
    /// third of the committee did not sign for is not taken here.
    #[test]
    fn a_head_without_two_thirds_of_the_committee_is_refused() {
        let mut few = recorded();
        few["optimistic_update"]["sync_aggregate"]["sync_committee_bits"] =
            json!(format!("0x{}{}", "ff".repeat(42), "00".repeat(22)));
        let update: OptimisticUpdate<Spec> =
            serde_json::from_value(few["optimistic_update"].clone()).unwrap();
        let error = Signed::supermajority("a head update", &GenericUpdate::from(&update));
        assert_eq!(
            error.unwrap_err().to_string(),
            "the light client refused a head update: 336 of 512 validators signed, two thirds are needed"
        );
    }

    /// a16z/helios#871 and a16z/helios#872.
    #[test]
    fn what_the_library_does_not_check_yet_is_refused_here() {
        let mut nobody = recorded();
        nobody["bootstrap"]["current_sync_committee"]["pubkeys"][7] =
            json!(format!("0xc0{}", "00".repeat(47)));
        assert!(reason(&nobody).contains("identity element"));

        let mut empty = recorded();
        empty["finality_update"]["finalized_header"]["beacon"]["slot"] = json!("0");
        assert!(reason(&empty).contains("a finality proof for an empty header"));
    }

    /// JSON has more than one way to write a number and a key. What counts
    /// is what the library reads.
    #[test]
    fn another_spelling_of_the_same_message_is_refused_too() {
        for zero in ["00", "000", "+0", "0x0", "0x00"] {
            let mut empty = recorded();
            let slot = &mut empty["finality_update"]["finalized_header"]["beacon"]["slot"];
            *slot = json!(zero);
            let read =
                serde_json::from_value::<FinalityUpdate<Spec>>(empty["finality_update"].clone());
            println!(
                "{zero:?} is {}",
                if read.is_ok() { "a slot" } else { "no number" }
            );
            let reason = reason(&empty);
            if read.is_ok() {
                assert!(reason.contains("for an empty header"), "{zero}: {reason}");
            }
        }
        let mut nobody = recorded();
        let key = format!("0xC0{}", "00".repeat(47));
        nobody["bootstrap"]["current_sync_committee"]["pubkeys"][7] = json!(key);
        assert!(reason(&nobody).contains("identity element"));
    }

    /// A client that has read these messages, with nothing to ask.
    fn client(messages: &Value, missed: Option<TrustError>) -> BeaconLightClient {
        let client = BeaconLightClient::new(
            Chain::Hoodi,
            "http://127.0.0.1:1",
            None,
            Store::new(std::env::temp_dir().join("ethm-no-store")),
        );
        *client.held.lock().unwrap() = Held::Following(Box::new(Synced {
            signed: follow(messages).unwrap(),
            from: "a test".into(),
            kept: 0,
            asked: Instant::now(),
            missed,
        }));
        client
    }

    /// Every message in the recording is still signed for, and it is over.
    #[test]
    fn a_node_that_keeps_back_newer_heads_is_not_believed() {
        let error = client(&recorded(), None).anchor().unwrap_err();
        assert!(matches!(error, TrustError::Refused { .. }), "{error}");
        assert!(error.to_string().contains("slots old"), "{error}");
    }

    #[test]
    fn a_head_and_a_final_block_have_an_age_limit() {
        let mut signed = follow(&recorded()).unwrap();
        let (head, last) = (signed.latest_slot(), signed.finalized_slot());
        assert_eq!(signed.fresh_at(head + MAX_BEHIND), Ok(()));
        let old = signed.fresh_at(head + MAX_BEHIND + 1).unwrap_err();
        assert!(old.to_string().contains("the head"), "{old}");

        // Heads that go on while nothing is final.
        let later = last + MAX_FINAL_AGE;
        signed.store.optimistic_header.beacon_mut().slot = later;
        assert_eq!(signed.fresh_at(later), Ok(()));
        let old = signed.fresh_at(later + 1).unwrap_err();
        assert!(old.to_string().contains("the final block"), "{old}");
    }

    /// The older head is signed for all the same. Somebody who is served a
    /// forged one must hear of it.
    #[test]
    fn a_forged_message_is_not_covered_up_by_the_last_good_one() {
        let forged = refused("a head update", "invalid signature");
        let away = TrustError::from(BackendError::Unreachable {
            endpoint: "a beacon node".into(),
            problem: "HTTP 503".into(),
        });
        for (missed, stands) in [(None, true), (Some(away), true), (Some(forged), false)] {
            let client = client(&recorded(), missed);
            let now = client.slot_now();
            if let Held::Following(synced) = &mut *client.held.lock().unwrap() {
                // The recording is old, and an old head is refused for that.
                let store = &mut synced.signed.store;
                store.optimistic_header.beacon_mut().slot = now;
                store.finalized_header.beacon_mut().slot = now;
            }
            assert_eq!(client.anchor().is_ok(), stands, "{:?}", client.anchor());
            // Whoever does not wait gets the same head, and none while the
            // committees are asked.
            assert_eq!(client.at_hand(), client.anchor().ok().flatten());
            let asks = client.held.lock().unwrap();
            assert_eq!(client.at_hand(), None);
            drop(asks);
        }
    }

    // --- Starting, and starting again ---

    /// The time at which the messages were recorded.
    fn then() -> SystemTime {
        let genesis = Chain::Hoodi.config().genesis_time;
        SystemTime::UNIX_EPOCH + Duration::from_secs(genesis + NOW * 12)
    }

    /// A directory that goes when it is dropped.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(test: &str) -> Self {
            let name = format!("ethm-beacon-{test}-{}", std::process::id());
            let dir = std::env::temp_dir().join(name);
            let _ = std::fs::remove_dir_all(&dir);
            Self(dir)
        }

        fn store(&self) -> Store {
            Store::new(&self.0)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The recorded beacon node, and the checkpoint service beside it. It
    /// has the committee of the recorded checkpoint and of no other block.
    fn node() -> Served {
        let recorded = recorded();
        Served::by(move |path, _| {
            let data = |value: &Value| (200, json!({ "data": value }).to_string());
            let checkpoint = recorded["checkpoint"].as_str().unwrap();
            match path.rsplit('/').next().unwrap() {
                "status" => data(&json!({ "finality": { "finalized": { "root": checkpoint } } })),
                "finality_update" => data(&recorded["finality_update"]),
                "optimistic_update" => data(&recorded["optimistic_update"]),
                root if root == checkpoint => data(&recorded["bootstrap"]),
                _ => (404, String::new()),
            }
        })
    }

    /// A new process with what is on disk.
    fn started(url: &str, dir: &Scratch) -> BeaconLightClient {
        BeaconLightClient {
            checkpoints: Endpoint::new(url),
            clock: then,
            ..BeaconLightClient::new(Chain::Hoodi, url, None, dir.store())
        }
    }

    fn asked(node: &Served, what: &str) -> usize {
        node.paths()
            .iter()
            .filter(|path| path.contains(what))
            .count()
    }

    const ANCHOR: Anchor = Anchor {
        latest: LATEST,
        finalized: FINALIZED,
    };

    #[test]
    fn a_restart_asks_nobody_for_a_checkpoint_or_its_committee() {
        let dir = Scratch::new("restart");
        let first = node();
        let client = started(&first.url, &dir);
        assert_eq!(client.anchor(), Ok(Some(ANCHOR)));
        assert_eq!(asked(&first, "checkpointz"), 1);
        assert_eq!(asked(&first, "bootstrap"), 1);

        let second = node();
        let again = started(&second.url, &dir);
        assert_eq!(again.anchor(), Ok(Some(ANCHOR)));
        let mut paths = second.paths();
        paths.sort_unstable();
        let light = |message| format!("/eth/v1/beacon/light_client/{message}");
        assert_eq!(
            paths,
            [light("finality_update"), light("optimistic_update")]
        );
        assert_eq!(client.trust(), again.trust());
    }

    /// What a build before this one left: a root alone, which the node has
    /// forgotten the committee of.
    #[test]
    fn a_saved_checkpoint_that_leads_nowhere_is_given_up() {
        let dir = Scratch::new("forgotten");
        let old = json!({ "root": B256::repeat_byte(1), "slot": NOW - 9_000, "from": "before" });
        dir.store().keep_checkpoint(&old);
        let node = node();
        let client = started(&node.url, &dir);
        assert_eq!(client.anchor(), Ok(Some(ANCHOR)));
        assert_eq!(asked(&node, "checkpointz"), 1);
        // And the next start has a committee.
        assert!(dir.store().checkpoint().unwrap()["bootstrap"].is_object());
    }

    /// The file says that it is of today, and the block it names is older
    /// than a checkpoint may be.
    #[test]
    fn a_saved_checkpoint_is_as_old_as_its_block() {
        let dir = Scratch::new("old");
        started(&node().url, &dir).anchor().unwrap();
        let mut saved = dir.store().checkpoint().unwrap();
        saved["slot"] = json!(NOW + MAX_SAVED_AGE);
        dir.store().keep_checkpoint(&saved);
        let node = node();
        let client = BeaconLightClient {
            clock: || then() + Duration::from_secs(MAX_SAVED_AGE * 12),
            ..started(&node.url, &dir)
        };
        let _ = client.anchor();
        assert_eq!(asked(&node, "checkpointz"), 1);
    }

    /// Nothing on disk is trusted for more than the block root in it.
    #[test]
    fn a_saved_committee_that_was_changed_is_asked_for_again() {
        let dir = Scratch::new("changed");
        started(&node().url, &dir).anchor().unwrap();
        let mut saved = dir.store().checkpoint().unwrap();
        let keys = &mut saved["bootstrap"]["current_sync_committee"]["pubkeys"];
        keys[0] = keys[1].clone();
        dir.store().keep_checkpoint(&saved);
        let node = node();
        assert_eq!(started(&node.url, &dir).anchor(), Ok(Some(ANCHOR)));
        assert_eq!(asked(&node, "bootstrap"), 1);
        assert_eq!(asked(&node, "checkpointz"), 0);
    }

    /// One command asks for the head about nine times. A request is tried
    /// twice, so a node that is away is asked twice and not eighteen times.
    #[test]
    fn a_node_that_is_away_is_asked_once_in_a_while() {
        let dir = Scratch::new("away");
        let node = Served::by(|_, _| (503, String::new()));
        let client = started(&node.url, &dir);
        let first = client.anchor().unwrap_err();
        assert!(matches!(first, TrustError::Backend(_)), "{first}");
        for _ in 0..8 {
            assert_eq!(client.anchor(), Err(first.clone()));
        }
        assert_eq!(node.paths().len(), 2);
        // It is asked again once that is some seconds ago.
        if let Held::Failed { at, .. } = &mut *client.held.lock().unwrap() {
            *at -= FRESH;
        }
        client.anchor().unwrap_err();
        assert_eq!(node.paths().len(), 4);
    }

    /// A node often has no committee for a final block. The older checkpoint
    /// then stays, and it is replaced once a node has one.
    #[test]
    fn the_checkpoint_moves_on_when_a_node_has_the_next_committee() {
        let dir = Scratch::new("renewed");
        let with = node();
        let client = started(&with.url, &dir);
        client.anchor().unwrap();
        let kept = dir.store().checkpoint().unwrap();
        let mut older = kept.clone();
        older["slot"] = json!(0);
        dir.store().keep_checkpoint(&older);

        let without = Served::by(|_, _| (404, String::new()));
        for (node, slot) in [(&without, json!(0)), (&with, kept["slot"].clone())] {
            let client = started(&node.url, &dir);
            // As if what is on disk were from an earlier sync period.
            let mut synced = Synced {
                signed: follow(&recorded()).unwrap(),
                from: "a test".into(),
                kept: 0,
                asked: Instant::now(),
                missed: None,
            };
            client.renew(&mut synced);
            assert_eq!(json!(synced.kept), slot);
            assert_eq!(dir.store().checkpoint().unwrap()["slot"], slot);
        }
    }
}
