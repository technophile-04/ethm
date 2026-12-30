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
    time::{Duration, Instant, SystemTime},
};

use alloy_primitives::B256;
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
    network::Network,
    rpc::Endpoint,
    store::Store,
    trust::{Anchor, HeadTrust, TrustError, TrustedHead},
};

/// How long an anchor is used before asking again. A slot is 12 seconds.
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
    network: Network,
    store: LightClientStore<Spec>,
}

impl Signed {
    fn forks(network: Network) -> Forks {
        let [
            genesis,
            altair,
            bellatrix,
            capella,
            deneb,
            electra,
            fulu,
            gloas,
        ] = network.config().forks.map(|(epoch, fork_version)| Fork {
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
    fn start(network: Network, checkpoint: B256, bootstrap: &Value) -> Result<Self, TrustError> {
        const WHAT: &str = "the checkpoint's committee";
        let bootstrap: Bootstrap<Spec> = read(WHAT, bootstrap)?;
        no_identity_key(WHAT, bootstrap.current_sync_committee())?;
        verify_bootstrap(&bootstrap, checkpoint, &Self::forks(network))
            .map_err(|error| refused(WHAT, error))?;
        let mut store = LightClientStore::default();
        apply_bootstrap(&mut store, &bootstrap);
        Ok(Self { network, store })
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
        let root = self.network.config().genesis_root;
        match verify(&update, slot, &self.store, root, &Self::forks(self.network)) {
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
    checkpoint: String,
    asked: Instant,
    /// Why the last update did not come.
    missed: Option<TrustError>,
}

/// Trust that follows the sync committees from a checkpoint.
///
/// The checkpoint is, in this order: the one the user gave, the final block
/// of the last run when it is under 14 days old, or the one a checkpoint
/// service names. That last one is used only when the beacon node, which
/// someone else runs, knows the same block and has its committee.
pub struct BeaconLightClient {
    network: Network,
    beacon: Endpoint,
    checkpoints: Endpoint,
    given: Option<B256>,
    store: Store,
    synced: Mutex<Option<Synced>>,
}

impl BeaconLightClient {
    /// A light client that asks the beacon node at `beacon_url`. It keeps
    /// its checkpoint in `store`.
    pub fn new(network: Network, beacon_url: &str, checkpoint: Option<B256>, store: Store) -> Self {
        Self {
            network,
            beacon: Endpoint::new(beacon_url),
            checkpoints: Endpoint::new(network.config().checkpoint_url),
            given: checkpoint,
            store,
            synced: Mutex::default(),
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
        expected_current_slot(SystemTime::now(), self.network.config().genesis_time)
    }

    fn saved(&self) -> Option<(B256, String)> {
        let saved = self.store.checkpoint()?;
        let slot = saved["slot"].as_u64()?;
        let recent = self.slot_now().saturating_sub(slot) < MAX_SAVED_AGE;
        let from = saved["from"].as_str()?;
        recent.then(|| Some((saved["root"].as_str()?.parse().ok()?, from.into())))?
    }

    fn start(&self) -> Result<Synced, TrustError> {
        let (checkpoint, from) = match (self.given, self.saved()) {
            (Some(given), _) => (given, "given by the user".into()),
            (None, Some(saved)) => saved,
            (None, None) => {
                let status = self.get(&self.checkpoints, "/checkpointz/v1/status")?;
                let root = status["data"]["finality"]["finalized"]["root"]
                    .as_str()
                    .and_then(|root| root.parse().ok())
                    .ok_or_else(|| self.checkpoints.failed("names no finalized block"))?;
                let from = format!("{} and {}", self.checkpoints.name(), self.beacon.name());
                (root, from)
            }
        };
        let bootstrap = self.light(&format!("bootstrap/{checkpoint}"))?;
        Ok(Synced {
            signed: Signed::start(self.network, checkpoint, &bootstrap["data"])?,
            checkpoint: from,
            asked: Instant::now(),
            missed: None,
        })
    }

    fn advance(&self, synced: &mut Synced) -> Result<(), TrustError> {
        let slot = self.slot_now();
        let period = calc_sync_period::<Spec>;
        while period(synced.signed.finalized_slot()) < period(slot) {
            let from = period(synced.signed.finalized_slot());
            let count = (period(slot) - from + 1).min(MAX_PERIODS);
            let updates = self.light(&format!("updates?start_period={from}&count={count}"))?;
            for update in updates.as_array().into_iter().flatten() {
                synced.signed.next_period(&update["data"], slot)?;
            }
            // The committee of a new period signs before anything in that
            // period is final, and then there is nothing more to get.
            if period(synced.signed.finalized_slot()) == from {
                break;
            }
        }
        let before = synced.signed.finalized_slot();
        let finality = self.light("finality_update")?;
        synced.signed.finality(&finality["data"], slot)?;
        let head = self.light("optimistic_update")?;
        synced.signed.head(&head["data"], slot)?;
        if synced.signed.finalized_slot() > before {
            let root = synced
                .signed
                .store
                .finalized_header
                .beacon()
                .tree_hash_root();
            self.store.keep_checkpoint(&json!({
                "root": root,
                "slot": synced.signed.finalized_slot(),
                "from": synced.checkpoint,
            }));
        }
        Ok(())
    }
}

impl TrustedHead for BeaconLightClient {
    fn anchor(&self) -> Result<Option<Anchor>, TrustError> {
        let mut held = self.synced.lock().unwrap_or_else(PoisonError::into_inner);
        let fresh = held
            .as_ref()
            .is_some_and(|synced| synced.asked.elapsed() < FRESH);
        if !fresh {
            let mut synced = match held.take() {
                Some(synced) => synced,
                None => self.start()?,
            };
            // A missed update leaves the older head, which is still signed.
            synced.missed = self.advance(&mut synced).err();
            synced.asked = Instant::now();
            *held = Some(synced);
        }
        let Some(synced) = held.as_ref() else {
            return Ok(None);
        };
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

    fn trust(&self) -> HeadTrust {
        let held = self.synced.lock().unwrap_or_else(PoisonError::into_inner);
        held.as_ref()
            .map_or(HeadTrust::Unchecked, |synced| HeadTrust::SyncCommittee {
                checkpoint: synced.checkpoint.clone(),
                slot: synced.signed.latest_slot(),
            })
    }
}

#[cfg(test)]
mod tests {
    use alloy_primitives::b256;

    use super::*;
    use crate::BackendError;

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
        let mut signed = Signed::start(Network::Hoodi, checkpoint, &messages["bootstrap"])?;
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
            Network::Hoodi,
            "http://127.0.0.1:1",
            None,
            Store::new(std::env::temp_dir().join("ethm-no-store")),
        );
        *client.synced.lock().unwrap() = Some(Synced {
            signed: follow(messages).unwrap(),
            checkpoint: "a test".into(),
            asked: Instant::now(),
            missed,
        });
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
            if let Some(synced) = client.synced.lock().unwrap().as_mut() {
                // The recording is old, and an old head is refused for that.
                let store = &mut synced.signed.store;
                store.optimistic_header.beacon_mut().slot = now;
                store.finalized_header.beacon_mut().slot = now;
            }
            assert_eq!(client.anchor().is_ok(), stands, "{:?}", client.anchor());
        }
    }
}
