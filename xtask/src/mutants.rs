//! Stored mutants of the source: one change to the code that a named test has
//! to catch.
//!
//! They are made one after another in one copy of the workspace, so the tree
//! somebody works in is never changed. The copy builds into the same `target`,
//! where the crates it does not contain are already built, and a mutant
//! compiles again only what depends on the file it changes.
//!
//! Cargo takes a crate for built when no file of it is newer than the build.
//! So every file that is put into the copy or put back gets the time of now.
//! With its old time, the last mutant would still be in the build of the next.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::SystemTime,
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
    let mut mutants = Vec::new();
    for entry in fs::read_dir(root().join("fixtures/mutants/source"))? {
        let path = entry?.path();
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        let mutant: Mutant = serde_json::from_slice(&fs::read(&path)?)?;
        mutants.push((name.into_owned(), mutant));
    }
    // Those of one file follow each other, so nothing is compiled in between
    // only to undo a change.
    mutants.sort_by(|(name, one), (other_name, other)| {
        (&one.file, name).cmp(&(&other.file, other_name))
    });
    let copy = Copy::new(root().join("target/mutants/work"))?;
    let mut uncaught = Vec::new();
    for (name, mutant) in mutants {
        let file = copy.0.join(&mutant.file);
        let source = fs::read_to_string(&file)
            .map_err(|error| format!("the mutant {name}: {}: {error}", mutant.file))?;
        let result = caught(&mutant, &copy.0, &source);
        // The next one starts from the code as it is, whatever came of this.
        fs::write(&file, &source)?;
        match result {
            Ok(()) => println!("caught by {}: {}", mutant.caught_by, mutant.about),
            Err(why) => uncaught.push(format!("the mutant {name}: {why}")),
        }
    }
    Ok(uncaught)
}

/// A copy of the workspace, which goes away with this value.
struct Copy(PathBuf);

impl Copy {
    fn new(to: PathBuf) -> Result<Self> {
        // One may be left from a run that was stopped.
        let _ = fs::remove_dir_all(&to);
        let copy = Self(to);
        copy_dir(&root(), &copy.0, &LEFT_OUT)?;
        // Tests read the fixtures, and none is changed here.
        std::os::unix::fs::symlink(root().join("fixtures"), copy.0.join("fixtures"))?;
        Ok(copy)
    }
}

impl Drop for Copy {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Makes the mutant of `source`, its file, and runs the test that must fail.
fn caught(mutant: &Mutant, copy: &Path, source: &str) -> Result {
    if source.matches(&mutant.find).count() != 1 {
        return Err(format!("{} does not have `{}` once", mutant.file, mutant.find).into());
    }
    let changed = source.replace(&mutant.find, &mutant.replace);
    fs::write(copy.join(&mutant.file), changed)?;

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
            // A copy can come with the time of its source.
            fs::copy(entry.path(), &to)?;
            fs::File::options()
                .append(true)
                .open(to)?
                .set_modified(SystemTime::now())?;
        }
    }
    Ok(())
}
