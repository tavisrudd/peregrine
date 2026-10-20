//! Ignore rules compiled once per directory scan.
//!
//! The rules follow the precedence of the `ignore` crate's walker, which this
//! scanner used to build once per directory: `.ignore` files from every
//! directory up to the filesystem root, then `.gitignore` and
//! `.git/info/exclude` up to and including the nearest repository root, then
//! the global Git excludes file, and only inside a repository for the Git
//! rules. A nearer directory's match wins within each kind, and the first kind
//! that matches decides. The global file and the directories above the scan
//! root are read once when the scan starts; each visited directory adds only
//! its own ignore files, as one frame linked to the nearest ancestor frame.
//! Directories without ignore files or a repository add no frame. The scanner
//! passes what the directory's own listing showed, so names it proves absent
//! cost no probe.
use crate::platform::ffi::OsStrExt;
use ignore::{
    gitignore::{Gitignore, GitignoreBuilder},
    Match,
};
use std::{
    ffi::OsStr,
    fs::FileType,
    io::BufRead,
    path::{Path, PathBuf},
};

/// One directory's compiled ignore files.
struct Frame {
    parent: Option<u32>,
    /// The directory as spelled when its files were read. Its rules match the
    /// rest of a path after it, as the crate's matcher stripped its root.
    directory: Box<[u8]>,
    ignore: Gitignore,
    git_ignore: Gitignore,
    git_exclude: Gitignore,
    /// The directory holds `.git` or `.jj`: Git rules stop here going up.
    has_git: bool,
    /// Above the scan root, rules match the canonical spelling of a path,
    /// as the walker matched its canonicalized parents.
    above_root: bool,
    /// This frame or an ancestor has a repository, so Git rules apply.
    any_git: bool,
    /// Building this frame or an ancestor failed to read an ignore file. The
    /// walker reported such parent errors on every visit below them, and the
    /// scanner counts them as an unreadable directory. A malformed glob is not
    /// such a failure: as in Git, that line alone is skipped.
    error_below: bool,
}

/// The nearest ancestor frame of a directory, or none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct FrameRef(Option<u32>);

/// The names a directory's ignore rules come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IgnoreName {
    Git,
    Jj,
    Ignore,
    GitIgnore,
}

impl IgnoreName {
    const ALL: [Self; 4] = [Self::Git, Self::Jj, Self::Ignore, Self::GitIgnore];

    fn spelling(self) -> &'static [u8] {
        match self {
            Self::Git => b".git",
            Self::Jj => b".jj",
            Self::Ignore => b".ignore",
            Self::GitIgnore => b".gitignore",
        }
    }

    fn bit(self) -> u8 {
        1 << self as u8
    }
}

/// Which ignore names one directory enumeration showed. Only a complete
/// enumeration proves a name absent; names are compared without ASCII case,
/// so a case-insensitive filesystem that would answer a probe for `.git`
/// with `.GIT` is still probed.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ListedNames {
    seen: u8,
    complete: bool,
}

impl ListedNames {
    /// Nothing is known: every name is probed.
    pub(super) fn unknown() -> Self {
        Self::default()
    }

    /// Note one listed entry's name.
    pub(super) fn note(&mut self, name: &OsStr) {
        let name = name.as_bytes();
        // Every ignore name starts with a dot and is at most ten bytes long.
        if name.len() > 10 || !name.starts_with(b".") {
            return;
        }
        for candidate in IgnoreName::ALL {
            if name.eq_ignore_ascii_case(candidate.spelling()) {
                self.seen |= candidate.bit();
            }
        }
    }

    /// The enumeration ended without an unreadable entry, so every name it
    /// did not show is absent.
    pub(super) fn set_complete(&mut self) {
        self.complete = true;
    }

    fn may_hold(&self, name: IgnoreName) -> bool {
        !self.complete || self.seen & name.bit() != 0
    }
}

pub(super) struct Rules {
    enabled: bool,
    frames: Vec<Frame>,
    global: Gitignore,
    /// The canonical scan root, kept only when its spelling differs from the
    /// facts root and some rules above the root need it.
    canonical_root: Option<PathBuf>,
    root_frame: FrameRef,
    probe: PathBuf,
}

impl Rules {
    /// Load the global excludes file and every directory above `root` once.
    pub(super) fn load(root: &Path, no_ignore: bool) -> Self {
        let mut rules = Self {
            enabled: !no_ignore,
            frames: Vec::new(),
            global: Gitignore::empty(),
            canonical_root: None,
            root_frame: FrameRef(None),
            probe: PathBuf::new(),
        };
        if no_ignore {
            return rules;
        }
        // The walker matched the global file relative to the process working
        // directory and ignored it when that is unknown.
        if let Ok(cwd) = std::env::current_dir() {
            rules.global = GitignoreBuilder::new(cwd).build_global().0;
        }
        // Without a canonical root the walker added no parent rules at all.
        let Ok(canonical) = root.canonicalize() else {
            return rules;
        };
        let ancestors: Vec<&Path> = canonical.ancestors().skip(1).collect();
        let mut parent = FrameRef(None);
        for ancestor in ancestors.into_iter().rev() {
            parent = rules.push_frame(ancestor, parent, true, &ListedNames::unknown());
        }
        rules.root_frame = parent;
        let above_root_rules = rules.frames.iter().any(|frame| {
            !frame.ignore.is_empty()
                || !frame.git_ignore.is_empty()
                || !frame.git_exclude.is_empty()
        });
        if above_root_rules && canonical != root {
            rules.canonical_root = Some(canonical);
        }
        rules
    }

    /// The frame inherited by the scan root.
    pub(super) fn root_frame(&self) -> FrameRef {
        self.root_frame
    }

    /// Whether an ancestor's ignore files reported an error.
    pub(super) fn inherited_error(&self, frame: FrameRef) -> bool {
        frame
            .0
            .is_some_and(|index| self.frames[index as usize].error_below)
    }

    /// Whether visits read ignore files at all; without, a directory's frame
    /// is the one it inherits.
    pub(super) fn enabled(&self) -> bool {
        self.enabled
    }

    /// Read `directory`'s own ignore files below the frame it inherits; the
    /// returned frame is what its children inherit. `listed` is what the
    /// directory's own enumeration showed: a name it proves absent is not
    /// probed, so a directory without ignore files costs no extra calls.
    pub(super) fn enter(
        &mut self,
        directory: &Path,
        inherited: FrameRef,
        listed: &ListedNames,
    ) -> FrameRef {
        if !self.enabled {
            return inherited;
        }
        self.push_frame(directory, inherited, false, listed)
    }

    fn push_frame(
        &mut self,
        directory: &Path,
        parent: FrameRef,
        above_root: bool,
        listed: &ListedNames,
    ) -> FrameRef {
        // One reused probe path: a directory without ignore files costs no
        // allocation once the buffer is warm. Each probe is the same call the
        // walker made, so a listed name resolves exactly as it did there
        // (a dangling `.git` link is still no repository).
        let probe = &mut self.probe;
        probe.as_mut_os_string().clear();
        // Room for the longest probe name, so a skipped probe leaves the
        // buffer as warm for the next, deeper directory as a made one.
        probe.reserve(directory.as_os_str().len() + "/.gitignore".len());
        probe.push(directory);
        probe.push(".git");
        let git_type = if listed.may_hold(IgnoreName::Git) {
            probe.metadata().ok().map(|metadata| metadata.file_type())
        } else {
            None
        };
        probe.set_file_name(".jj");
        let has_git = git_type.is_some() || (listed.may_hold(IgnoreName::Jj) && probe.exists());
        let mut error = false;
        let ignore = if listed.may_hold(IgnoreName::Ignore) {
            probe.set_file_name(".ignore");
            load_file(probe, &mut error)
        } else {
            Gitignore::empty()
        };
        let git_ignore = if listed.may_hold(IgnoreName::GitIgnore) {
            probe.set_file_name(".gitignore");
            load_file(probe, &mut error)
        } else {
            Gitignore::empty()
        };
        // Without `.git` there is no exclude file to stat; a `.git` file names
        // the real directory through its common directory.
        let git_exclude = match git_type {
            None => Gitignore::empty(),
            Some(file_type) => match git_common_directory(directory, file_type) {
                Ok(git_directory) => load_file(&git_directory.join("info/exclude"), &mut error),
                Err(failed) => {
                    error |= failed;
                    Gitignore::empty()
                }
            },
        };
        if !has_git
            && !error
            && ignore.is_empty()
            && git_ignore.is_empty()
            && git_exclude.is_empty()
        {
            return parent;
        }
        let inherited = parent.0.map(|index| &self.frames[index as usize]);
        let frame = Frame {
            parent: parent.0,
            directory: directory.as_os_str().as_bytes().into(),
            ignore,
            git_ignore,
            git_exclude,
            has_git,
            above_root,
            any_git: has_git || inherited.is_some_and(|frame| frame.any_git),
            error_below: error || inherited.is_some_and(|frame| frame.error_below),
        };
        let index = u32::try_from(self.frames.len()).expect("ignore frames fit u32");
        self.frames.push(frame);
        FrameRef(Some(index))
    }
}

/// The ignore file at `path`; a missing file is no rules. The rules are
/// compiled with the root `.`, for which the crate's matcher strips nothing:
/// the caller matches each path relative to the file's directory itself.
fn load_file(path: &Path, error: &mut bool) -> Gitignore {
    if !path.exists() {
        return Gitignore::empty();
    }
    let mut builder = GitignoreBuilder::new(".");
    // The builder keeps every well-formed line when others fail to compile, so
    // a malformed glob needs no handling beyond not counting as a read error.
    if let Some(failure) = builder.add(path) {
        *error |= !failure.is_io() && !only_malformed_globs(&failure);
    }
    match builder.build() {
        Ok(rules) => rules,
        Err(_) => {
            *error = true;
            Gitignore::empty()
        }
    }
}

/// Whether every failure in `error` is a glob that did not compile.
fn only_malformed_globs(error: &ignore::Error) -> bool {
    match error {
        ignore::Error::Partial(errors) => errors.iter().all(only_malformed_globs),
        ignore::Error::WithLineNumber { err, .. }
        | ignore::Error::WithPath { err, .. }
        | ignore::Error::WithDepth { err, .. } => only_malformed_globs(err),
        ignore::Error::Glob { .. } => true,
        _ => false,
    }
}

/// The repository directory holding `info/exclude`, as the walker resolved it:
/// `Err(true)` is a reported error and `Err(false)` a silently skipped file.
fn git_common_directory(directory: &Path, git_type: FileType) -> Result<PathBuf, bool> {
    let git = directory.join(".git");
    if !git_type.is_file() {
        return Ok(git);
    }
    let first_line = |file: std::fs::File| -> Result<String, bool> {
        match std::io::BufReader::new(file).lines().next() {
            Some(Ok(line)) => Ok(line),
            Some(Err(_)) => Err(true),
            None => Err(false),
        }
    };
    let line = first_line(std::fs::File::open(&git).map_err(|_| true)?)?;
    let Some(real) = line.strip_prefix("gitdir: ") else {
        return Err(false);
    };
    let real = PathBuf::from(real);
    let Ok(file) = std::fs::File::open(real.join("commondir")) else {
        return Err(false);
    };
    let common = first_line(file)?;
    Ok(if common.starts_with('.') {
        real.join(common)
    } else {
        PathBuf::from(common)
    })
}

/// The rules that apply to one directory's entries, with reusable path buffers.
#[derive(Default)]
pub(super) struct DirectoryMatcher {
    /// Frame indexes, nearest first, each with the offset in its entry path
    /// buffer where the path relative to the frame's directory starts.
    ignore: Vec<(u32, u32)>,
    git_ignore: Vec<(u32, u32)>,
    git_exclude: Vec<(u32, u32)>,
    global: bool,
    uses_canonical: bool,
    local: Vec<u8>,
    canonical: Vec<u8>,
}

/// What the rules say about one entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    None,
    Ignore,
    Whitelist,
}

impl DirectoryMatcher {
    /// Collect the frames that can match entries of `directory`, nearest first.
    /// `root` is the facts root that `directory` lies below.
    pub(super) fn prepare(
        &mut self,
        rules: &Rules,
        frame: FrameRef,
        directory: &Path,
        root: &Path,
    ) {
        self.ignore.clear();
        self.git_ignore.clear();
        self.git_exclude.clear();
        self.global = false;
        self.uses_canonical = false;
        let any_git = frame
            .0
            .is_some_and(|index| rules.frames[index as usize].any_git);
        let mut saw_git = false;
        let mut next = frame.0;
        while let Some(index) = next {
            let current = &rules.frames[index as usize];
            let mut used = false;
            if !current.ignore.is_empty() {
                self.ignore.push((index, 0));
                used = true;
            }
            if any_git && !saw_git {
                if !current.git_ignore.is_empty() {
                    self.git_ignore.push((index, 0));
                    used = true;
                }
                if !current.git_exclude.is_empty() {
                    self.git_exclude.push((index, 0));
                    used = true;
                }
            }
            saw_git |= current.has_git;
            self.uses_canonical |= used && current.above_root && rules.canonical_root.is_some();
            next = current.parent;
        }
        self.global = any_git && !rules.global.is_empty();
        if self.is_trivial() {
            return;
        }
        set_directory(&mut self.local, directory.as_os_str().as_bytes());
        if self.uses_canonical {
            let mut canonical = rules
                .canonical_root
                .clone()
                .expect("canonical rules have a canonical root");
            let relative = directory.strip_prefix(root).unwrap_or(Path::new(""));
            if !relative.as_os_str().is_empty() {
                canonical.push(relative);
            }
            set_directory(&mut self.canonical, canonical.as_os_str().as_bytes());
        }
        let Self {
            ignore,
            git_ignore,
            git_exclude,
            uses_canonical,
            local,
            canonical,
            ..
        } = self;
        for (index, start) in ignore.iter_mut().chain(git_ignore).chain(git_exclude) {
            let frame = &rules.frames[*index as usize];
            let base = if frame.above_root && *uses_canonical {
                &canonical[..]
            } else {
                &local[..]
            };
            *start = relative_start(base, &frame.directory);
        }
    }

    /// No rule can match: the caller may skip building entry paths.
    pub(super) fn is_trivial(&self) -> bool {
        self.ignore.is_empty()
            && self.git_ignore.is_empty()
            && self.git_exclude.is_empty()
            && !self.global
    }

    pub(super) fn matched(&mut self, rules: &Rules, name: &OsStr, is_dir: bool) -> Verdict {
        if self.is_trivial() {
            return Verdict::None;
        }
        let local_len = self.local.len();
        let canonical_len = self.canonical.len();
        self.local.extend_from_slice(name.as_bytes());
        if self.uses_canonical {
            self.canonical.extend_from_slice(name.as_bytes());
        }
        let local = &self.local[..];
        let canonical = &self.canonical[..];
        let first = |frames: &[(u32, u32)], pick: fn(&Frame) -> &Gitignore| -> Verdict {
            for &(index, start) in frames {
                let frame = &rules.frames[index as usize];
                let path = if frame.above_root && self.uses_canonical {
                    canonical
                } else {
                    local
                };
                let path = Path::new(OsStr::from_bytes(&path[start as usize..]));
                match pick(frame).matched(path, is_dir) {
                    Match::None => {}
                    Match::Ignore(_) => return Verdict::Ignore,
                    Match::Whitelist(_) => return Verdict::Whitelist,
                }
            }
            Verdict::None
        };
        let mut verdict = first(&self.ignore, |frame| &frame.ignore);
        if verdict == Verdict::None {
            verdict = first(&self.git_ignore, |frame| &frame.git_ignore);
        }
        if verdict == Verdict::None {
            verdict = first(&self.git_exclude, |frame| &frame.git_exclude);
        }
        if verdict == Verdict::None && self.global {
            verdict = match rules
                .global
                .matched(Path::new(OsStr::from_bytes(local)), is_dir)
            {
                Match::None => Verdict::None,
                Match::Ignore(_) => Verdict::Ignore,
                Match::Whitelist(_) => Verdict::Whitelist,
            };
        }
        self.local.truncate(local_len);
        self.canonical.truncate(canonical_len);
        verdict
    }
}

/// Where an entry path below `base` continues after `directory`, following
/// the crate matcher's root stripping step by step: a leading `./` goes from
/// both, then the directory and one separator go from the path when it starts
/// with them, unless the directory is `.`. Done once per directory instead of
/// once per entry and frame. Every entry path below `base` holds a separator
/// past this offset, as the crate's file-name exception requires.
fn relative_start(base: &[u8], directory: &[u8]) -> u32 {
    let mut start = 0;
    if base.starts_with(b"./") {
        start = 2;
    }
    let root = directory.strip_prefix(b"./").unwrap_or(directory);
    if Path::new(OsStr::from_bytes(root)) != Path::new(".") && base[start..].starts_with(root) {
        start += root.len();
        start += usize::from(base.get(start) == Some(&b'/'));
    }
    u32::try_from(start).expect("directory paths fit u32")
}

/// `directory` followed by one separator, the spelling `Path::join` gives.
fn set_directory(buffer: &mut Vec<u8>, directory: &[u8]) {
    buffer.clear();
    buffer.extend_from_slice(directory);
    if !buffer.is_empty() && !buffer.ends_with(b"/") {
        buffer.push(b'/');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Matching the rest of a path after `relative_start` with rules rooted
    /// at `.` gives what the crate's own root stripping gave for rules rooted
    /// at the directory, also for spellings no scan produces.
    #[test]
    fn relative_start_matches_the_crate_root_stripping() {
        let lines = "*.log\n/anchored.org\nsub/deep/*.org\n!keep.log\nonly-dir/\n";
        let compile = |root: &str| {
            let mut builder = GitignoreBuilder::new(root);
            for line in lines.lines() {
                builder.add_line(None, line).unwrap();
            }
            builder.build().unwrap()
        };
        let relative = compile(".");
        let mut checked = 0;
        for directory in ["/", "/repo", "/repo/", "./repo", ".", "repo", "/re"] {
            let rooted = compile(directory);
            for path in [
                "/repo/anchored.org",
                "/repo/sub/deep/x.org",
                "/repo/sub/x.log",
                "/repo/keep.log",
                "/repo/only-dir",
                "/repository/anchored.org",
                "./repo/anchored.org",
                "./repo/sub/deep/x.org",
                "repo/anchored.org",
                "repo/sub/deep/x.org",
            ] {
                let start = relative_start(path.as_bytes(), directory.as_bytes()) as usize;
                for is_dir in [false, true] {
                    let expected = rooted.matched(path, is_dir);
                    let actual = relative.matched(&path[start..], is_dir);
                    assert_eq!(
                        (expected.is_ignore(), expected.is_whitelist()),
                        (actual.is_ignore(), actual.is_whitelist()),
                        "{directory} {path} {is_dir}"
                    );
                    checked += usize::from(!expected.is_none());
                }
            }
        }
        assert!(
            checked > 20,
            "the cases must exercise matching rules: {checked}"
        );
    }
}
