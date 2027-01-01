//! The files of a source on a disk.
//!
//! A source says where its files go, and it is somebody else's. So all of its
//! paths are held against each other before the first file is written, no link
//! below the directory is followed, and nothing that is there is written over.
//! It is all of them or none: what was written is taken away again when the
//! rest cannot be.

use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    os::fd::{AsFd, OwnedFd},
    path::{Path, PathBuf},
};

use ethm_query::SourcePart;
use rustix::{
    fs::{AtFlags, FileType, Mode, OFlags, Stat, fstat, mkdirat, open, openat, statat, unlinkat},
    io::Errno,
};

use crate::{
    failure::Failure,
    source::{bytes, listed},
    text::plural,
    words::grouped,
};

/// The endings of files that are written to a disk. A source that names
/// another file wants something else with it than to be read.
const ENDINGS: [&str; 4] = ["sol", "vy", "vyi", "yul"];
/// The longest name of a file or a directory.
const LONGEST_NAME: usize = 200;
/// The most names on the way to a file, with its own.
const DEEPEST: usize = 32;
/// The most files of one source.
const MOST_FILES: usize = 2_000;
/// The most that they have together.
const MOST_BYTES: usize = 32 << 20;

/// How a directory is opened: itself, and not where a link leads.
const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// Writes every file of a source below a directory, and leaves the paths and
/// the sizes of them in its place.
pub(crate) fn save(part: &mut SourcePart, directory: &Path) -> Result<(), Failure> {
    let SourcePart::Whole(files) = part else {
        return Ok(());
    };
    let files = placed(files)?;
    let tree = tree(&files)?;
    let wrong = |path: &Path, why: &str| Failure::usage(format!("{} {why}", path.display()));
    let cannot = |error: &io::Error| format!("cannot be written: {error}");
    let mut written =
        Written::below(directory).map_err(|error| wrong(directory, &cannot(&error)))?;
    for (names, text) in &tree {
        let Err((at, problem)) = written.put(names, text) else {
            continue;
        };
        let place: PathBuf = names[..=at].iter().collect();
        let why = match problem {
            Problem::Link => "is a link, and the files of a source stay in their directory".into(),
            Problem::File => "is a file, and the source has a directory there".into(),
            Problem::Other => "is there already and is something else: name a new directory".into(),
            Problem::Disk(error) => cannot(&error),
        };
        let left = match written.undo() {
            0 => String::new(),
            left => format!(
                ". {} that it made before that stayed, as somebody changed what is there or it could not be taken away",
                plural(left as u64, "place")
            ),
        };
        return Err(wrong(&directory.join(place), &(why + &left)));
    }
    *part = listed(&files);
    Ok(())
}

/// The files with the names on the way to each, when a directory can have all
/// of them at once.
fn tree(files: &BTreeMap<String, String>) -> Result<Vec<(Vec<&str>, &str)>, Failure> {
    let mut all = Vec::new();
    // What is at each place, and whether that is a file. Some disks do not
    // tell two names apart by their case, so none is told apart here. Two
    // directories that are one there still have all of their files.
    let mut taken: BTreeMap<String, (&str, bool)> = BTreeMap::new();
    for (path, text) in files {
        let names = names_in(path).ok_or_else(|| no_place(path))?;
        let ends = path.match_indices('/').map(|it| it.0).chain([path.len()]);
        for end in ends {
            let is_file = end == path.len();
            let place = path[..end].to_lowercase();
            if let Some((other, was_file)) = taken.insert(place, (path, is_file))
                && (is_file || was_file)
            {
                return Err(Failure::check(format!(
                    "the source has the files {other} and {path}, and a directory cannot have both on every disk"
                )));
            }
        }
        all.push((names, text.as_str()));
    }
    Ok(all)
}

/// What is wrong at a place on the disk.
enum Problem {
    /// There is a link.
    Link,
    /// There is a file where a directory has to be.
    File,
    /// There is something else than the file.
    Other,
    /// The disk says no.
    Disk(io::Error),
}

impl From<Errno> for Problem {
    fn from(error: Errno) -> Self {
        Self::Disk(error.into())
    }
}

/// What was made on a disk. Each place is reached from the directory that was
/// opened first, one name after the other, so nobody can put a link on the way
/// after it was looked at.
struct Written<'a> {
    root: OwnedFd,
    /// The directories that were made on the way to the root, the last first.
    above: Vec<PathBuf>,
    /// What was made below it, the last one last.
    made: Vec<(Vec<&'a str>, Made)>,
}

/// What was made at a place.
enum Made {
    Directory,
    /// A file, and what the disk said of it once it was written. Without that
    /// nobody can tell it from another one.
    File(Option<Stat>),
}

impl Made {
    /// Whether what is there now is what was made. A file that somebody put in
    /// its place or wrote to is theirs. The number of a file can be given to
    /// the next one when it is gone, so that alone does not tell them apart.
    fn is_still(&self, parent: &OwnedFd, name: &str) -> bool {
        let Self::File(made) = self else {
            // Only an empty one can be taken away.
            return true;
        };
        let of = |it: &Stat| {
            let written = (it.st_size, it.st_mtime, it.st_mtime_nsec);
            (it.st_dev, it.st_ino, written)
        };
        let there = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW).ok();
        made.is_some() && made.as_ref().map(of) == there.as_ref().map(of)
    }
}

impl<'a> Written<'a> {
    /// The reader named this directory, so it is theirs to be a link.
    fn below(directory: &Path) -> io::Result<Self> {
        let above = directory.ancestors();
        let above = above.take_while(|it| !it.as_os_str().is_empty() && !it.exists());
        let above: Vec<PathBuf> = above.map(Path::to_owned).collect();
        fs::create_dir_all(directory)?;
        let flags = DIRECTORY.difference(OFlags::NOFOLLOW);
        Ok(Self {
            root: open(directory, flags, Mode::empty())?,
            above,
            made: Vec::new(),
        })
    }

    /// Writes one file. What went wrong comes with the place of the name that
    /// it is about.
    fn put(&mut self, names: &[&'a str], text: &str) -> Result<(), (usize, Problem)> {
        let last = names.len() - 1;
        let mut directory = self.root.try_clone().map_err(|it| (0, Problem::Disk(it)))?;
        for (at, name) in names[..last].iter().enumerate() {
            let next = self.enter(&directory, &names[..=at], name);
            directory = next.map_err(|problem| (at, problem))?;
        }
        self.file(&directory, names, text)
            .map_err(|problem| (last, problem))
    }

    /// The directory with this name in another one, made when there is none.
    fn enter(
        &mut self,
        parent: &OwnedFd,
        names: &[&'a str],
        name: &str,
    ) -> Result<OwnedFd, Problem> {
        match mkdirat(parent, name, Mode::from_raw_mode(0o777)) {
            Ok(()) => self.made.push((names.to_vec(), Made::Directory)),
            Err(Errno::EXIST) => {}
            Err(error) => return Err(error.into()),
        }
        let opened = openat(parent, name, DIRECTORY, Mode::empty());
        opened.map_err(|error| match kind(parent, name) {
            Some(FileType::Symlink) => Problem::Link,
            Some(FileType::Directory) | None => error.into(),
            Some(_) => Problem::File,
        })
    }

    fn file(&mut self, parent: &OwnedFd, names: &[&'a str], text: &str) -> Result<(), Problem> {
        let name = names[names.len() - 1];
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
        match openat(parent, name, flags, Mode::from_raw_mode(0o666)) {
            Ok(file) => {
                let mut file = fs::File::from(file);
                let written = file.write_all(text.as_bytes());
                let made = Made::File(fstat(&file).ok());
                self.made.push((names.to_vec(), made));
                written.map_err(Problem::Disk)
            }
            Err(Errno::EXIST) => match kind(parent, name) {
                Some(FileType::Symlink) => Err(Problem::Link),
                Some(FileType::RegularFile) if is_same(parent, name, text)? => Ok(()),
                _ => Err(Problem::Other),
            },
            Err(error) => Err(error.into()),
        }
    }

    /// Takes away what was made, the last first. A file that somebody replaced
    /// or changed in the meantime stays, and so does a directory in which there
    /// is something. Says how much is left.
    fn undo(self) -> usize {
        let mut left = 0;
        for (names, made) in self.made.iter().rev() {
            let (name, way) = names.split_last().expect("a place has a name");
            let flags = match made {
                Made::Directory => AtFlags::REMOVEDIR,
                Made::File(_) => AtFlags::empty(),
            };
            let parent = self.root.try_clone().map_err(|_| Errno::IO);
            let parent = way.iter().fold(parent, |parent, name| {
                openat(parent?, *name, DIRECTORY, Mode::empty())
            });
            let gone = parent.and_then(|parent| match made.is_still(&parent, name) {
                true => unlinkat(&parent, *name, flags),
                false => Err(Errno::EXIST),
            });
            left += usize::from(gone.is_err());
        }
        let above = self.above.iter().map(fs::remove_dir);
        left + above.filter(Result::is_err).count()
    }
}

/// What is there, and not where it leads.
fn kind(parent: impl AsFd, name: &str) -> Option<FileType> {
    let stat = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW).ok()?;
    Some(FileType::from_raw_mode(stat.st_mode))
}

/// Whether a file that is there has this text and nothing else.
fn is_same(parent: impl AsFd, name: &str, text: &str) -> Result<bool, Problem> {
    // It can be a pipe by now, and nobody waits for that.
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = fs::File::from(openat(parent, name, flags, Mode::empty())?);
    let mut there = Vec::new();
    let read = file.take(text.len() as u64 + 1).read_to_end(&mut there);
    read.map_err(Problem::Disk)?;
    Ok(there == text.as_bytes())
}

/// Where each file goes in a directory, by its path in the source. Somebody
/// who compiled by absolute paths gave those of their own machine, and what
/// these have in common says nothing of the source.
fn placed(files: &BTreeMap<String, String>) -> Result<BTreeMap<String, String>, Failure> {
    let size = files.values().map(String::len).sum();
    if files.len() > MOST_FILES || size > MOST_BYTES {
        return Err(Failure::check(format!(
            "the source has {} of {}, and at most {} of {} are written to a directory",
            plural(files.len() as u64, "file"),
            bytes(size),
            grouped(&MOST_FILES.to_string()),
            bytes(MOST_BYTES)
        )));
    }
    let leads_out = |path: &&String| path.split('/').any(|it| it == "..");
    if let Some(path) = files.keys().find(leads_out) {
        return Err(no_place(path));
    }
    let mut shared: Option<&str> = None;
    for path in files.keys().filter(|it| it.starts_with('/')) {
        let directory = &path[..=path.rfind('/').unwrap_or(0)];
        shared = Some(shared.map_or(directory, |shared| {
            let same = |(a, b): &(u8, u8)| a == b;
            let pairs = shared.bytes().zip(directory.bytes());
            let length = pairs.take_while(same).count();
            let end = shared.as_bytes()[..length]
                .iter()
                .rposition(|it| *it == b'/');
            &shared[..end.map_or(0, |it| it + 1)]
        }));
    }
    let mut placed = BTreeMap::new();
    for (path, text) in files {
        let place = shared.and_then(|it| path.strip_prefix(it)).unwrap_or(path);
        if placed.insert(place.to_owned(), text.clone()).is_some() {
            return Err(Failure::check(format!(
                "the source has two files that would be {place} in a directory"
            )));
        }
    }
    Ok(placed)
}

fn no_place(path: &str) -> Failure {
    Failure::check(format!(
        "the source has a file called {path}, which is no place for source in a directory"
    ))
}

/// The names on the way to a file of a source. None for a path that leads out
/// of its directory, to a hidden file, far down, or to one that is no source.
fn names_in(path: &str) -> Option<Vec<&str>> {
    let names: Vec<&str> = path.split('/').collect();
    let is_name = |name: &&str| {
        let is_plain = |it: char| !it.is_control() && !r#"\:*?"<>|"#.contains(it);
        !name.is_empty()
            && !name.starts_with('.')
            && name.len() <= LONGEST_NAME
            && name.chars().all(is_plain)
    };
    let (_, ending) = names.last()?.rsplit_once('.')?;
    let is_source = names.len() <= DEEPEST && ENDINGS.contains(&ending);
    (is_source && names.iter().all(is_name)).then_some(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn whole(files: &[(&str, &str)]) -> SourcePart {
        let files = files
            .iter()
            .map(|(path, text)| (path.to_string(), text.to_string()));
        SourcePart::Whole(files.collect())
    }

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("ethm-save-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Every path in a source is its author's. One bad path, and none of the
    /// files is written.
    #[test]
    fn no_path_leads_out_of_the_directory() {
        let scratch = Scratch::new("paths");
        let root = scratch.0.join("in");
        for bad in [
            "../evil.sol",
            "src/../../evil.sol",
            "/tmp/../evil.sol",
            "src//evil.sol",
            "./evil.sol",
            "C:/evil.sol",
            "src\\..\\evil.sol",
            ".git/hooks/evil.sol",
            "src/.evil.sol",
            "src/evil\n.sol",
            "AGENTS.md",
            "package.json",
            "evil",
            "",
            &format!("{}evil.sol", "a/".repeat(DEEPEST)),
        ] {
            let mut part = whole(&[("a/Good.sol", "good"), (bad, "evil")]);
            let failure = save(&mut part, &root).unwrap_err();
            assert_eq!(failure.exit, 4, "{bad:?}");
            assert!(!root.exists(), "{bad:?}");
        }
    }

    /// A source can have the paths of the machine that it was compiled on.
    #[test]
    fn an_absolute_path_is_taken_from_what_all_of_them_share() {
        let scratch = Scratch::new("absolute");
        let root = scratch.0.join("in");
        let mut part = whole(&[
            ("/home/one/contracts/a/Token.sol", "token"),
            ("/home/one/contracts/b/Math.sol", "math"),
            ("@lib/Base.sol", "base"),
        ]);
        save(&mut part, &root).unwrap();
        for (path, text) in [
            ("a/Token.sol", "token"),
            ("b/Math.sol", "math"),
            ("@lib/Base.sol", "base"),
        ] {
            assert_eq!(fs::read_to_string(root.join(path)).unwrap(), text);
        }
        let mut alone = whole(&[("/etc/evil.sol", "evil")]);
        save(&mut alone, &root).unwrap();
        assert!(root.join("evil.sol").is_file());
        // Two files never become one.
        let mut same = whole(&[
            ("/x/a/Token.sol", "1"),
            ("/x/b/T.sol", "2"),
            ("b/T.sol", "3"),
        ]);
        assert_eq!(save(&mut same, &root).unwrap_err().exit, 4);
    }

    #[test]
    fn no_link_is_followed_and_nothing_is_written_over() {
        let scratch = Scratch::new("links");
        let (root, outside) = (scratch.0.join("in"), scratch.0.join("out"));
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("src")).unwrap();
        let mut part = whole(&[("a/Good.sol", "good"), ("src/Evil.sol", "evil")]);
        assert_eq!(save(&mut part, &root).unwrap_err().exit, 2);
        assert!(!root.join("a").exists());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);

        fs::remove_file(root.join("src")).unwrap();
        save(&mut part, &root).unwrap();
        assert_eq!(
            fs::read_to_string(root.join("src/Evil.sol")).unwrap(),
            "evil"
        );
        assert!(matches!(&part, SourcePart::Files(files) if files.len() == 2));
        // The same once more changes nothing, and another one is refused.
        save(&mut whole(&[("a/Good.sol", "good")]), &root).unwrap();
        let mut other = whole(&[("a/Good.sol", "mine"), ("b/New.sol", "new")]);
        assert_eq!(save(&mut other, &root).unwrap_err().exit, 2);
        assert!(!root.join("b").exists());
        assert_eq!(fs::read_to_string(root.join("a/Good.sol")).unwrap(), "good");
    }

    /// A directory cannot have a file and a directory of one name, and on many
    /// disks no two names that differ in their case either.
    #[test]
    fn files_that_take_the_place_of_each_other_are_not_written() {
        let scratch = Scratch::new("collide");
        let root = scratch.0.join("in");
        for paths in [
            ["A.sol", "A.sol/B.sol"],
            ["A.sol", "a.sol"],
            ["src/A.sol", "SRC/a.sol"],
            ["a.sol", "A.sol/B.sol"],
            ["lib/x.sol/B.sol", "lib/X.sol"],
        ] {
            let mut part = whole(&[("Good.sol", "good"), (paths[0], "1"), (paths[1], "1")]);
            let failure = save(&mut part, &root).unwrap_err();
            assert_eq!(failure.exit, 4, "{paths:?}");
            let has_both = paths.iter().all(|it| failure.message.contains(it));
            assert!(has_both, "{}", failure.message);
            assert!(!root.exists(), "{paths:?}");
        }
        // Two directories that are one on such a disk still have all files.
        let mut part = whole(&[("src/A.sol", "a"), ("Src/B.sol", "b")]);
        save(&mut part, &root).unwrap();
        assert_eq!(fs::read_to_string(root.join("src/A.sol")).unwrap(), "a");
        assert_eq!(fs::read_to_string(root.join("Src/B.sol")).unwrap(), "b");
    }

    #[test]
    fn a_source_that_is_too_large_is_not_written() {
        let scratch = Scratch::new("large");
        let root = scratch.0.join("in");
        let many = (0..=MOST_FILES).map(|at| (format!("F{at}.sol"), String::new()));
        let long = [("Long.sol".to_owned(), "x".repeat(MOST_BYTES + 1))];
        for files in [many.collect(), BTreeMap::from(long)] {
            let failure = save(&mut SourcePart::Whole(files), &root).unwrap_err();
            assert_eq!(failure.exit, 4, "{}", failure.message);
            assert!(!root.exists());
        }
    }

    /// What goes wrong at the last file takes the others with it, and nothing
    /// of what was there before.
    #[test]
    fn what_was_written_is_taken_away_when_the_rest_cannot_be() {
        let scratch = Scratch::new("undo");
        let root = scratch.0.join("new/in");
        let files = [
            ("a/b/One.sol", "1"),
            ("a/Two.sol", "2"),
            ("z/Last.sol", "3"),
        ];
        fs::create_dir_all(root.join("a")).unwrap();
        fs::write(root.join("a/Two.sol"), "2").unwrap();
        fs::write(root.join("z"), "mine").unwrap();
        let failure = save(&mut whole(&files), &root).unwrap_err();
        assert!(
            failure.message.contains("z is a file"),
            "{}",
            failure.message
        );
        assert!(!root.join("a/b").exists());
        assert_eq!(fs::read_to_string(root.join("a/Two.sol")).unwrap(), "2");
        assert_eq!(fs::read_to_string(root.join("z")).unwrap(), "mine");

        // The directories on the way to it go as well, when they are new.
        let (new, mut made) = (scratch.0.join("x/y"), Vec::new());
        let mut written = Written::below(&new).unwrap();
        for (path, text) in &files {
            made.push(path.split('/').collect::<Vec<_>>());
            assert!(written.put(&made[made.len() - 1], text).is_ok());
        }
        assert!(new.join("z/Last.sol").is_file());
        assert_eq!(written.undo(), 0);
        assert!(!scratch.0.join("x").exists());
    }

    /// An editor saves over a file by another one with its name, or writes to it
    /// where it is. Both are somebody's work by then.
    #[test]
    fn a_file_that_somebody_replaced_is_not_taken_away() {
        let scratch = Scratch::new("replaced");
        let root = scratch.0.join("in");
        let mut written = Written::below(&root).unwrap();
        for name in ["Ours.sol", "Edited.sol", "Replaced.sol", "Linked.sol"] {
            assert!(written.put(&["src", name], "text").is_ok());
        }
        let at = |name: &str| root.join("src").join(name);
        fs::write(at("Edited.sol"), "mine, and longer").unwrap();
        fs::write(at("new"), "mine").unwrap();
        fs::rename(at("new"), at("Replaced.sol")).unwrap();
        fs::remove_file(at("Linked.sol")).unwrap();
        std::os::unix::fs::symlink(at("Edited.sol"), at("Linked.sol")).unwrap();
        // The next file cannot be written.
        fs::write(root.join("lib"), "mine").unwrap();
        let problem = written.put(&["lib", "Last.sol"], "text");
        assert!(matches!(problem, Err((0, Problem::File))));

        // The three, and the two directories that they are in.
        assert_eq!(written.undo(), 5);
        assert!(!at("Ours.sol").exists());
        let text = |name| fs::read_to_string(at(name)).unwrap();
        assert_eq!(text("Edited.sol"), "mine, and longer");
        assert_eq!(text("Replaced.sol"), "mine");
        assert!(at("Linked.sol").is_symlink());
    }

    /// Somebody puts a link in the way after the directory was made, and the
    /// next file goes nowhere.
    #[test]
    fn a_link_that_comes_in_between_is_not_followed() {
        let scratch = Scratch::new("between");
        let (root, outside) = (scratch.0.join("in"), scratch.0.join("out"));
        fs::create_dir_all(&outside).unwrap();
        let mut written = Written::below(&root).unwrap();
        assert!(written.put(&["src", "A.sol"], "a").is_ok());
        fs::rename(root.join("src"), root.join("old")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("src")).unwrap();
        let problem = written.put(&["src", "B.sol"], "b");
        assert!(matches!(problem, Err((0, Problem::Link))));
        // Nor is anything taken away behind it.
        fs::write(outside.join("A.sol"), "mine").unwrap();
        assert!(written.undo() > 0);
        assert_eq!(fs::read_to_string(outside.join("A.sol")).unwrap(), "mine");
    }
}
