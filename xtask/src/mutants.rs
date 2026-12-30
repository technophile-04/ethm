//! Stored mutants of the source: one change to the code that a named test has
//! to catch.
//!
//! Each is made in a copy of the workspace, so the tree somebody works in is
//! never changed. The copy builds into the same `target`, where the crates it
//! does not contain are already built.

use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use serde::Deserialize;

use crate::{Result, root};

/// What the copy goes without.
const LEFT_OUT: [&str; 3] = ["target", ".git", "fixtures"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mutant {
    /// What it breaks.
    about: String,
    file: String,
    /// The text to replace, which the file has once.
    find: String,
    replace: String,
    package: String,
    test: String,
    /// The one test that must fail.
    caught_by: String,
}

/// Runs every mutant in `fixtures/mutants/source` and says which are not
/// caught.
pub(crate) fn uncaught() -> Result<Vec<String>> {
    let mut uncaught = Vec::new();
    for entry in fs::read_dir(root().join("fixtures/mutants/source"))? {
        let path = entry?.path();
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        let mutant: Mutant = serde_json::from_slice(&fs::read(&path)?)?;
        let copy = root().join("target/mutants").join(&*name);
        let result = caught(&mutant, &copy);
        let _ = fs::remove_dir_all(&copy);
        match result {
            Ok(()) => println!("caught by {}: {}", mutant.caught_by, mutant.about),
            Err(why) => uncaught.push(format!("the mutant {name}: {why}")),
        }
    }
    Ok(uncaught)
}

fn caught(mutant: &Mutant, copy: &Path) -> Result {
    let _ = fs::remove_dir_all(copy);
    copy_dir(&root(), copy, &LEFT_OUT)?;
    // Tests read the fixtures, and none is changed here.
    std::os::unix::fs::symlink(root().join("fixtures"), copy.join("fixtures"))?;

    let file = copy.join(&mutant.file);
    let source = fs::read_to_string(&file)?;
    if source.matches(&mutant.find).count() != 1 {
        return Err(format!("{} does not have `{}` once", mutant.file, mutant.find).into());
    }
    fs::write(&file, source.replace(&mutant.find, &mutant.replace))?;

    // Code that does not compile fails every test, and that proves nothing.
    let built = test(mutant, copy, &["--no-run"])?;
    if !built.status.success() {
        let said = String::from_utf8_lossy(&built.stderr);
        return Err(format!("it does not compile\n{said}").into());
    }
    let ran = test(mutant, copy, &["--", "--exact", &mutant.caught_by])?;
    let failed = format!("test {} ... FAILED", mutant.caught_by);
    if ran.status.success() || !String::from_utf8_lossy(&ran.stdout).contains(&failed) {
        return Err(format!("{} does not catch it", mutant.caught_by).into());
    }
    Ok(())
}

fn test(mutant: &Mutant, copy: &Path, more: &[&str]) -> Result<Output> {
    Ok(Command::new(env!("CARGO"))
        .args(["test", "--locked", "--package", &mutant.package])
        .args(["--test", &mutant.test])
        .args(more)
        .env("CARGO_TARGET_DIR", root().join("target"))
        .current_dir(copy)
        .output()?)
}

fn copy_dir(from: &Path, to: &Path, left_out: &[&str]) -> Result {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if left_out.iter().any(|one| name == *one) {
            continue;
        }
        let to = to.join(&name);
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &to, &[])?;
        } else {
            fs::copy(entry.path(), to)?;
        }
    }
    Ok(())
}
