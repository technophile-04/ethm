//! Putting a layout with its evidence into a tree on disk.

use std::collections::BTreeSet;

use alloy_primitives::B256;
use ethm_eip8317::{Layout, LayoutEnvelope};
use ethm_state::DelegationRules;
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
    /// The entries that the compiler's layouts for the same code describe
    /// differently, among all that are there now. They have no grade. `None`
    /// when it gave only one layout. Partial matches count only while there
    /// is no exact one.
    pub twins: Option<BTreeSet<String>>,
}

impl LocalTree {
    /// Every layout the tree has now for the code with this hash.
    pub fn candidates(&self, code_hash: B256) -> Result<Vec<Candidate>, RegistryError> {
        let file = path::envelopes(code_hash);
        match self.read(&file)? {
            Some(bytes) => {
                envelopes_of(code_hash, &file, &bytes, |id| self.read(&path::layout(id)))
            }
            None => Ok(Vec::new()),
        }
    }

    /// The delegation rules the tree has now, or those of this build.
    pub fn rules(&self) -> Result<DelegationRules, RegistryError> {
        match self.read(path::RULES)? {
            Some(bytes) => DelegationRules::parse(&bytes)
                .map_err(|error| RegistryError::invalid(path::RULES, error)),
            None => Ok(DelegationRules::default()),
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
        all.sort_by_key(|one| one.layout.id());
        let (partial, exact) = (twins(&mut all, "partial"), twins(&mut all, "exact"));
        let is_exact = |one: &Candidate| one.envelope.build_match() == Some("exact");
        let mut added = Added {
            changed: false,
            twins: if all.iter().any(is_exact) {
                exact
            } else {
                partial
            },
        };
        added.changed = self.put(&path::layout(id), &new.file)?;
        added.changed |= self.put(&path::envelopes(code_hash), &listed(&all))?;
        Ok(added)
    }

    /// Puts a layout with exactly this evidence in place of what the tree had
    /// for that file. Gives whether anything changed.
    pub(crate) fn replace(
        &self,
        file: &[u8],
        layout: &Layout,
        envelope: &LayoutEnvelope,
    ) -> Result<bool, RegistryError> {
        let mut all = self.candidates(envelope.code_hash())?;
        all.retain(|one| one.layout.id() != layout.id());
        all.push(Candidate {
            layout: layout.clone(),
            envelope: envelope.clone(),
        });
        all.sort_by_key(|one| one.layout.id());
        let changed = self.put(&path::layout(layout.id()), file)?;
        Ok(self.put(&path::envelopes(envelope.code_hash()), &listed(&all))? || changed)
    }

    /// Puts evidence in place of what the tree had for the same layout.
    pub(crate) fn note(&self, envelope: &LayoutEnvelope) -> Result<bool, RegistryError> {
        let mut all = self.candidates(envelope.code_hash())?;
        for one in &mut all {
            if one.layout.id() == envelope.layout() {
                one.envelope = envelope.clone();
            }
        }
        self.put(&path::envelopes(envelope.code_hash()), &listed(&all))
    }

    /// Writes a file that is not there with these bytes yet.
    fn put(&self, file: &str, bytes: &[u8]) -> Result<bool, RegistryError> {
        let is_new = self.read(file)?.as_deref() != Some(bytes);
        if is_new {
            self.write(file, bytes)?;
        }
        Ok(is_new)
    }
}

/// The file with the evidence of every layout for one code.
fn listed(all: &[Candidate]) -> Vec<u8> {
    let list: Vec<Vec<u8>> = all.iter().map(|one| one.envelope.to_json()).collect();
    [b"[".as_slice(), &list.join(&b","[..]), b"]"].concat()
}

/// Tells each layout of source that matches with this quality of the others.
/// Gives the entries they differ on, when there is more than one layout.
fn twins(all: &mut [Candidate], quality: &str) -> Option<BTreeSet<String>> {
    let is_one = |one: &&Candidate| one.envelope.build_match() == Some(quality);
    let layouts: Vec<Layout> = all
        .iter()
        .filter(is_one)
        .map(|one| one.layout.clone())
        .collect();
    let layouts: Vec<&Layout> = layouts.iter().collect();
    let mut differing = BTreeSet::new();
    for one in all.iter_mut().filter(|one| is_one(&&**one)) {
        one.envelope = one.envelope.clone().with_twins(&one.layout, &layouts);
        let others = layouts.iter().flat_map(|other| one.layout.differing(other));
        differing.extend(others.map(str::to_owned));
    }
    (layouts.len() > 1).then_some(differing)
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
        all["build"] = new_one["build"].clone();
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
