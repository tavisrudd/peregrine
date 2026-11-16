//! File type rule patterns, the shared vocabulary of mode packages' rules
//! and the mode loader: what a rule matches, the allocation-free glob, the
//! backup-suffix retry and the commit buffer's virtual path. Names no mode.

use std::path::{Path, PathBuf};

/// What a file type rule matches.
#[derive(Clone, Copy, Debug)]
pub enum Pattern<'a> {
    /// The whole path, for a virtual buffer.
    Path(&'a str),
    /// The file name.
    Name(&'a str),
    /// The extension, ignoring case.
    Extension(&'a str),
    /// A commit's virtual path (see [`git_show_location`]).
    Commit,
    /// The file name against a glob whose `*` matches any run of
    /// characters, like an Emacs `auto-mode-alist` regexp on the name.
    NameGlob(&'a str),
    /// The whole path against a glob whose `*` matches any run within one
    /// path component, for system files such as `/etc/fstab`.
    PathGlob(&'a str),
}

/// Borrowed path decomposition shared by every ordered file-type rule.
pub struct PathMatch<'a> {
    pub path: &'a Path,
    pub name: Option<&'a std::ffi::OsStr>,
    pub extension: Option<&'a str>,
}

impl<'a> PathMatch<'a> {
    pub fn new(path: &'a Path) -> Self {
        let name = path.file_name();
        Self {
            path,
            name,
            extension: name
                .and_then(|name| Path::new(name).extension())
                .and_then(|extension| extension.to_str()),
        }
    }
}

impl Pattern<'_> {
    /// Whether the path `facts` decomposes matches this pattern.
    pub fn matches(&self, facts: &PathMatch<'_>) -> bool {
        match self {
            Self::Path(virtual_path) => facts.path == Path::new(virtual_path),
            Self::Name(name) => facts.name.is_some_and(|file| file == *name),
            Self::Extension(extension) => facts
                .extension
                .is_some_and(|found| found.eq_ignore_ascii_case(extension)),
            Self::Commit => facts
                .name
                .and_then(|name| git_show_location_with_name(facts.path, name))
                .is_some(),
            Self::NameGlob(glob) => facts
                .name
                .and_then(|name| name.to_str())
                .is_some_and(|name| glob_matches(glob.as_bytes(), name.as_bytes(), None)),
            Self::PathGlob(glob) => facts
                .path
                .to_str()
                .is_some_and(|path| glob_matches(glob.as_bytes(), path.as_bytes(), Some(b'/'))),
        }
    }
}

/// Whether `text` matches `glob`, whose only wildcard `*` matches any run of
/// bytes other than `stop`. Allocation-free backtracking over the last `*`.
fn glob_matches(glob: &[u8], text: &[u8], stop: Option<u8>) -> bool {
    let (mut g, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if glob.get(g) == Some(&b'*') {
            star = Some((g, t));
            g += 1;
        } else if glob.get(g) == Some(&text[t]) {
            g += 1;
            t += 1;
        } else if let Some((star_glob, star_text)) = star
            && Some(text[star_text]) != stop
        {
            g = star_glob + 1;
            t = star_text + 1;
            star = Some((star_glob, t));
        } else {
            return false;
        }
    }
    glob[g..].iter().all(|&byte| byte == b'*')
}

/// `name` without one backup or version suffix, which Emacs strips before
/// retrying its file type rules: a trailing `~` or `.~TAG~`, `.orig`, `.in`,
/// `.bak` in any case, or a numeric version such as `.1.2`.
pub fn without_version_suffix(name: &str) -> Option<&str> {
    if let Some(body) = name.strip_suffix('~') {
        if let Some(dot) = body.rfind(".~")
            && dot > 0
        {
            return Some(&name[..dot]);
        }
        return (!body.is_empty()).then_some(body);
    }
    for suffix in [".orig", ".in"] {
        if let Some(body) = name.strip_suffix(suffix)
            && !body.is_empty()
        {
            return Some(body);
        }
    }
    let cut = name.len().saturating_sub(4);
    if cut > 0 && name.is_char_boundary(cut) && name[cut..].eq_ignore_ascii_case(".bak") {
        return Some(&name[..cut]);
    }
    // Emacs's `\.~?[0-9]+\.[0-9][-.0-9]*~?\'`, leftmost match; the `~`
    // forms were handled above.
    let bytes = name.as_bytes();
    let tail = bytes
        .iter()
        .rposition(|byte| !(byte.is_ascii_digit() || matches!(byte, b'.' | b'-')))
        .map_or_default(|last| last + 1);
    (tail.max(1)..bytes.len())
        .filter(|&dot| bytes[dot] == b'.')
        .find(|&dot| {
            let digits = bytes[dot + 1..]
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            digits > 0
                && bytes.get(dot + 1 + digits) == Some(&b'.')
                && bytes.get(dot + 2 + digits).is_some_and(u8::is_ascii_digit)
        })
        .map(|dot| &name[..dot])
}

impl Pattern<'_> {
    /// The virtual path [`Pattern::Commit`] matches for commit `sha` in the
    /// repository at `root`: the buffer of whichever mode a package claims
    /// commits for.
    pub fn commit_path(root: &Path, sha: &str) -> PathBuf {
        root.join(".git").join("peregrine-commit").join(sha)
    }
}

/// The repository and commit a commit buffer's virtual path names.
pub fn git_show_location(path: &Path) -> Option<(&Path, &str)> {
    git_show_location_with_name(path, path.file_name()?)
}

fn git_show_location_with_name<'a>(
    path: &'a Path,
    name: &'a std::ffi::OsStr,
) -> Option<(&'a Path, &'a str)> {
    let sha = name.to_str()?;
    if !(7..=40).contains(&sha.len())
        || !sha.bytes().all(|byte| byte.is_ascii_hexdigit())
        || path.parent()?.file_name()? != "peregrine-commit"
        || path.parent()?.parent()?.file_name()? != ".git"
    {
        return None;
    }
    Some((path.parent()?.parent()?.parent()?, sha))
}

/// `text` as a ripgrep glob that matches it literally: each glob
/// metacharacter, and a leading `!` that would negate the glob, is escaped.
pub fn glob_literal(text: &str) -> String {
    let mut glob = String::with_capacity(text.len());
    for character in text.chars() {
        if matches!(character, '*' | '?' | '[' | ']' | '{' | '}' | '\\' | '!') {
            glob.push('\\');
        }
        glob.push(character);
    }
    glob
}
