//! Putting a layout with its evidence into a tree on disk.

use ethm_eip8317::{LayoutEnvelope, LayoutId};
use serde_json::Value;

use crate::{
    registry::{Candidate, envelopes_of},
    solc::Converted,
    tree::{LocalTree, RegistryError, path},
};

/// What putting a layout into a registry did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Added {
    /// Whether anything in the tree changed.
    pub changed: bool,
    /// The other layouts the compiler gave for the same code, each with the
    /// entries the two describe differently. Those entries have no grade.
    pub twins: Vec<(LayoutId, Vec<String>)>,
}

impl LocalTree {
    /// Every layout the tree has now for the code with this hash.
    pub(crate) fn candidates(
        &self,
        code_hash: alloy_primitives::B256,
    ) -> Result<Vec<Candidate>, RegistryError> {
        let file = path::envelopes(code_hash);
        match self.read(&file)? {
            Some(bytes) => {
                envelopes_of(code_hash, &file, &bytes, |id| self.read(&path::layout(id)))
            }
            None => Ok(Vec::new()),
        }
    }

    /// Adds a layout and its evidence to what the tree has for the code. The
    /// layout is kept as it was given, byte for byte. Doing it twice, or in
    /// another order, gives the same tree.
    ///
    /// Two different layouts a compiler gave for one code hash are twins:
    /// the hash cannot say which of them runs. Both stay, and the entries on
    /// which they disagree lose the compiler's word. A layout of source that
    /// matches only in part says nothing against one of an exact match,
    /// whose code has the hash of its own source in it.
    pub fn add(&self, new: &Converted) -> Result<Added, RegistryError> {
        let code_hash = new.envelope.code_hash();
        let id = new.layout.id();
        let mut all = self.candidates(code_hash)?;
        match all.iter_mut().find(|one| one.layout.id() == id) {
            Some(known) => known.envelope = joined(&known.envelope, &new.envelope)?,
            None => all.push(Candidate {
                layout: new.layout.clone(),
                envelope: new.envelope.clone(),
            }),
        }
        let mut added = Added::default();
        let layouts = all.clone();
        for one in &mut all {
            for other in &layouts {
                if one.envelope.build_match() != other.envelope.build_match() {
                    continue;
                }
                one.envelope = one.envelope.clone().with_twin(&one.layout, &other.layout);
                if one.layout.id() == id && other.layout.id() != id {
                    let entries = one.layout.differing(&other.layout).map(str::to_owned);
                    added.twins.push((other.layout.id(), entries.collect()));
                }
            }
        }
        all.sort_by_key(|one| one.layout.id());
        let list: Vec<Vec<u8>> = all.iter().map(|one| one.envelope.to_json()).collect();
        let list = [b"[".as_slice(), &list.join(&b","[..]), b"]"].concat();
        for (file, bytes) in [
            (path::layout(id), &new.file),
            (path::envelopes(code_hash), &list),
        ] {
            if self.read(&file)?.as_ref() != Some(bytes) {
                self.write(&file, bytes)?;
                added.changed = true;
            }
        }
        Ok(added)
    }
}

/// The evidence two envelopes for one layout have together. Live counts and
/// contradictions are those of the first, which is the one with a history.
fn joined(old: &LayoutEnvelope, new: &LayoutEnvelope) -> Result<LayoutEnvelope, RegistryError> {
    let invalid = |error: &dyn ToString| {
        RegistryError::invalid(&path::envelopes(new.code_hash()), error.to_string())
    };
    let read = |envelope: &LayoutEnvelope| {
        serde_json::from_slice::<Value>(&envelope.to_json()).map_err(|error| invalid(&error))
    };
    let (mut all, new_one) = (read(old)?, read(new)?);
    let better = old.build_match() != Some("exact") && new.build_match().is_some();
    if better {
        let twins = all["build"]["twins"].take();
        all["build"] = new_one["build"].clone();
        if twins.is_array() && old.build_match() == new.build_match() {
            all["build"]["twins"] = twins;
        }
    }
    for (name, evidence) in new_one["entries"].as_object().into_iter().flatten() {
        if all["entries"][name].is_null() {
            all["entries"][name] = evidence.clone();
        } else if let Some(getter) = evidence.get("getter") {
            all["entries"][name]["getter"] = getter.clone();
        }
    }
    LayoutEnvelope::parse(all.to_string().as_bytes()).map_err(|error| invalid(&error))
}
