//! Making snapshots of a tree on disk, and checking whole ones.

use std::collections::BTreeMap;

use alloy_primitives::{B256, keccak256};
use ethm_core::{BlockInput, HintSet, Recipe, Recipes};
use ethm_eip8317::{Layout, LayoutId};
use ethm_state::{DelegationRules, HeaderFrom, RecordedBlock};
use serde::Serialize;

use crate::{
    recipes::BUILT_IN,
    registry::envelopes_of,
    snapshot::{File, Snapshot, SnapshotId, TreeRoot, lines, shard},
    tree::{LocalTree, RegistryError, RegistrySource, checked, path},
};

/// The directories a snapshot covers. The envelopes are listed before the
/// layouts, and a job writes them the other way round: so a job that runs
/// meanwhile leaves no envelope without its layout.
const TREES: [&str; 7] = [
    "envelopes",
    "layouts",
    "rules",
    path::RECIPES,
    "hints",
    "blocks",
    "scores",
];

/// The path of every file with its hash.
type Files = BTreeMap<String, B256>;

/// A small file of this module, the same bytes for the same value.
fn text(value: &impl Serialize) -> Vec<u8> {
    let mut text = serde_json::to_vec(value).expect("names, numbers and hashes are JSON");
    text.push(b'\n');
    text
}

/// Writes a list, and gives its hash.
fn keep(tree: &LocalTree, lines: &Files) -> Result<B256, RegistryError> {
    let list: String = lines
        .iter()
        .map(|(name, hash)| format!("{name} {hash}\n"))
        .collect();
    let hash = keccak256(&list);
    if !tree.has(&path::node(hash))? {
        tree.write(&path::node(hash), list.as_bytes())?;
    }
    Ok(hash)
}

/// The newest snapshot of a tree on disk.
fn newest(tree: &LocalTree) -> Result<Option<Snapshot>, RegistryError> {
    tree.read(path::LATEST)?
        .map(|pointer| at(tree, Snapshot::pointer(&pointer)?))
        .transpose()
}

fn at(tree: &LocalTree, id: SnapshotId) -> Result<Snapshot, RegistryError> {
    let file = path::snapshot(id.number);
    let bytes = tree
        .read(&file)?
        .ok_or_else(|| RegistryError::invalid(&file, "it is not there"))?;
    Snapshot::read(id, bytes)
}

/// The published bytes of a file, whatever is at its path now.
fn published(tree: &LocalTree, file: &str, hash: B256) -> Result<Vec<u8>, RegistryError> {
    let bytes = tree
        .fetch(file, hash)?
        .ok_or_else(|| RegistryError::invalid(file, "it is not there"))?;
    checked(file, bytes, hash)
}

/// Every file of a snapshot with its hash. A reader looks for a file in one
/// list alone, so each has to be in that one, once, and in no other.
fn files_of(tree: &LocalTree, snapshot: &Snapshot) -> Result<Files, RegistryError> {
    let mut files = Files::new();
    for (name, root) in snapshot.trees() {
        let mut count = 0;
        let node = path::node(root.root);
        for (part, list) in lines(root.root, &published(tree, &node, root.root)?)? {
            let node = path::node(list);
            for (file, hash) in lines(list, &published(tree, &node, list)?)? {
                let below = file.split_once('/').is_some_and(|(dir, _)| dir == name);
                if !path::is_safe(file) || !below || shard(file) != part {
                    return Err(RegistryError::invalid(
                        &node,
                        format!("{file:?} is not a file of its place in {name}"),
                    ));
                }
                files.insert(file.to_owned(), hash);
                count += 1;
            }
        }
        if count != root.files {
            return Err(RegistryError::invalid(
                &path::snapshot(snapshot.id().number),
                format!(
                    "it says {} files of {name}, and there are {count}",
                    root.files
                ),
            ));
        }
    }
    Ok(files)
}

/// A block of an archive that is what its place says, and passes its checks.
pub(crate) fn read_block(
    file: &str,
    bytes: &[u8],
) -> Result<(RecordedBlock, BlockInput), RegistryError> {
    let invalid = |problem: String| RegistryError::invalid(file, problem);
    let block = RecordedBlock::read(bytes).map_err(|error| invalid(error.to_string()))?;
    let (input, _) = block.check().map_err(|error| invalid(error.to_string()))?;
    if file != path::block(input.chain_id(), input.number(), block.hash) {
        return Err(invalid(format!(
            "it is block {} of chain {}",
            input.number(),
            input.chain_id()
        )));
    }
    if block.header_from == HeaderFrom::Keeper {
        return Err(invalid("it does not say who vouches for its hash".into()));
    }
    Ok((block, input))
}

/// Whether a file is what its place says. Nothing is published that a reader
/// would refuse. `layout` gives a layout of the same snapshot.
fn audit(
    file: &str,
    bytes: &[u8],
    layout: impl Fn(LayoutId) -> Result<Option<Vec<u8>>, RegistryError>,
) -> Result<(), RegistryError> {
    let invalid = |problem: String| RegistryError::invalid(file, problem);
    let stem = |suffix: &str| {
        let name = file.rsplit('/').next().unwrap_or_default();
        name.strip_suffix(suffix)
            .ok_or_else(|| invalid(format!("its name does not end in {suffix}")))
    };
    let hash = |text: &str| {
        text.parse::<B256>()
            .map_err(|_| invalid("its name is not a hash".into()))
    };
    match file.split('/').next().unwrap_or_default() {
        "layouts" => {
            let layout = Layout::parse(bytes).map_err(|error| invalid(error.to_string()))?;
            if layout.id() != LayoutId(hash(stem(".json")?)?) {
                return Err(invalid(format!("it is layout {}", layout.id().0)));
            }
        }
        "envelopes" => {
            envelopes_of(hash(stem(".json")?)?, file, bytes, layout)?;
        }
        "rules" => {
            DelegationRules::parse(bytes).map_err(|error| invalid(error.to_string()))?;
        }
        path::RECIPES => {
            let recipe = Recipe::parse(bytes).map_err(|error| invalid(error.to_string()))?;
            if path::recipe(recipe.name()) != file {
                return Err(invalid(format!("it is the recipe {:?}", recipe.name())));
            }
        }
        "hints" => {
            let set = HintSet::decode(bytes).map_err(|error| invalid(error.to_string()))?;
            let mut slots = set.hints().iter().map(|hint| hint.slot());
            if file.starts_with("hints/by-slot/")
                && let Some(slot) = slots.find(|slot| path::hint(*slot) != file)
            {
                return Err(invalid(format!("it has the hint for slot {slot:#x}")));
            }
        }
        "blocks" => drop(read_block(file, bytes)?),
        _ => {
            serde_json::from_slice::<serde_json::Value>(bytes)
                .map_err(|error| invalid(error.to_string()))?;
        }
    }
    Ok(())
}

/// Whether a reader takes as many recipes as these files have.
fn count_recipes(files: &Files) -> Result<(), RegistryError> {
    let recipes = files.keys().filter(|file| file.starts_with("recipes/"));
    let recipes = recipes.count();
    if recipes > Recipes::MOST {
        let problem = format!("{recipes} recipes, and a reader takes {}", Recipes::MOST);
        return Err(RegistryError::invalid(path::RECIPES, problem));
    }
    Ok(())
}

/// The layouts a snapshot with these files has.
fn layouts_of<'a>(
    tree: &'a LocalTree,
    files: &'a Files,
) -> impl Fn(LayoutId) -> Result<Option<Vec<u8>>, RegistryError> + Copy + 'a {
    move |id| {
        let file = path::layout(id);
        let hash = files.get(&file);
        hash.map(|hash| published(tree, &file, *hash)).transpose()
    }
}

/// Makes the next snapshot of a tree on disk. When nothing changed since the
/// last one, that one is given and nothing is written.
///
/// Every file that is new is checked first, and one that is not what its
/// place says stops it. An envelope is held against the layouts of the new
/// snapshot, so one whose layout went away stops it too. A tree with no
/// delegation rules gets those of this build: they decide which layout an
/// account is read with, so a snapshot that did not name them would not say
/// how a row was made. For the same reason one with no directory of recipes
/// gets those of this build, and one where it is empty has none.
pub fn seal(tree: &LocalTree) -> Result<Snapshot, RegistryError> {
    if !tree.has(path::RULES)? {
        tree.write(path::RULES, DelegationRules::built_in())?;
    }
    if !tree.has_dir(path::RECIPES)? {
        for (name, recipe) in BUILT_IN {
            tree.write(&path::recipe(name), recipe)?;
        }
    }
    let last = newest(tree)?;
    let known = match &last {
        Some(last) => files_of(tree, last)?,
        None => Files::new(),
    };
    let mut files = Files::new();
    let mut listed = Vec::new();
    for name in TREES {
        listed.extend(tree.list(name)?);
    }
    for file in listed {
        let bytes = tree
            .read(&file)?
            .ok_or_else(|| RegistryError::invalid(&file, "it went away"))?;
        let hash = keccak256(&bytes);
        if known.get(&file) != Some(&hash) && path::changes(&file) {
            tree.hold(&file, &bytes, hash)?;
        }
        files.insert(file, hash);
    }
    count_recipes(&files)?;
    let is_gone = |file: &String| file.starts_with("layouts/") && !files.contains_key(file);
    let layout_gone = known.keys().any(is_gone);
    for (file, hash) in &files {
        let again = layout_gone && file.starts_with("envelopes/");
        if known.get(file) != Some(hash) || again {
            let bytes = published(tree, file, *hash)?;
            audit(file, &bytes, layouts_of(tree, &files))?;
        }
    }

    let mut parts: BTreeMap<&str, BTreeMap<String, Files>> = BTreeMap::new();
    for (file, hash) in files {
        let name = TREES
            .into_iter()
            .find(|name| file.starts_with(&format!("{name}/")));
        let lists = parts
            .entry(name.expect("it was listed under one"))
            .or_default();
        lists.entry(shard(&file)).or_default().insert(file, hash);
    }
    let mut trees = BTreeMap::new();
    for (name, parts) in parts {
        let files = parts.values().map(|part| part.len() as u64).sum();
        let lists = parts
            .into_iter()
            .map(|(part, files)| Ok((part, keep(tree, &files)?)))
            .collect::<Result<_, RegistryError>>()?;
        let root = keep(tree, &lists)?;
        trees.insert(name.to_owned(), TreeRoot { root, files });
    }
    if let Some(last) = &last
        && last.file.trees == trees
    {
        return Ok(last.clone());
    }
    let number = last.as_ref().map_or(1, |last| last.id().number + 1);
    let file = File {
        snapshot: 1,
        number,
        parent: last.map(|last| last.id().id),
        trees,
    };
    let bytes = text(&file);
    let id = SnapshotId {
        number,
        id: keccak256(&bytes),
    };
    tree.write(&path::snapshot(number), &bytes)?;
    tree.hold(&path::snapshot(number), &bytes, id.id)?;
    // Last, so a reader never finds a snapshot whose files are not there.
    tree.write(path::LATEST, &text(&id))?;
    Ok(Snapshot { id, file })
}

/// Checks a tree on disk against its newest snapshot, or an older one, with
/// no network: the snapshot's own hash, every one before it down to the
/// first, that its lists are whole, and every file. An envelope is held
/// against the layouts that snapshot has. Gives the snapshot and how many
/// files it has.
pub fn verify(tree: &LocalTree, number: Option<u64>) -> Result<(Snapshot, usize), RegistryError> {
    let missing = || RegistryError::NoSnapshot(tree.name());
    let mut snapshot = newest(tree)?.ok_or_else(missing)?;
    let mut wanted = None;
    loop {
        let id = snapshot.id();
        // Under the name a reader with a root looks for.
        published(tree, &path::published(id.id), id.id)?;
        if number.is_none_or(|number| number == id.number) && wanted.is_none() {
            wanted = Some(snapshot.clone());
        }
        let Some(parent) = snapshot.parent() else {
            break;
        };
        let before = SnapshotId {
            number: id.number - 1,
            id: parent,
        };
        snapshot = at(tree, before)?;
    }
    let wanted = wanted.ok_or_else(|| {
        RegistryError::invalid(path::LATEST, "there is no snapshot with that number")
    })?;
    let files = files_of(tree, &wanted)?;
    count_recipes(&files)?;
    // Every hash first: a file is only looked into when the ones it refers to
    // are the published ones.
    for (file, hash) in &files {
        published(tree, file, *hash)?;
    }
    for (file, hash) in &files {
        let bytes = published(tree, file, *hash)?;
        audit(file, &bytes, layouts_of(tree, &files))?;
    }
    Ok((wanted, files.len()))
}
