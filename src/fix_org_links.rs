//! Conservative maintenance of revision-pinned links in tracked Org files.
//! Git facts are read on one bounded worker; only a completed plan may write.

use crate::file_link::{map_path, parsed_file_target, LinkTarget};
use crate::worker::{run_command, WorkerJob, WorkerPermit};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) type SearchValidator = fn(&str, &Path, &str) -> Result<(), String>;

const GIT_LIMIT: Duration = Duration::from_secs(20);
const OUTPUT_LIMIT: usize = 64 * 1024 * 1024;
const FILE_LIMIT: u64 = 16 * 1024 * 1024;

fn git(
    root: &Path,
    args: &[&str],
    input: Option<Vec<u8>>,
    permit: &WorkerPermit,
) -> Result<crate::worker::ProcessOutput, String> {
    permit.check()?;
    let mut command = Command::new("git");
    command.arg("-C").arg(root).args(args);
    command.env("GIT_OPTIONAL_LOCKS", "0");
    let output = run_command(
        &mut command,
        input.map(Arc::new),
        Instant::now() + GIT_LIMIT,
        None,
        crate::worker::CapturePolicy::stdout(OUTPUT_LIMIT),
        |_| true,
    )
    .map_err(|error| format!("git {}: {error}", args[0]))?;
    permit.check()?;
    if output.code().is_none() {
        return Err(format!("git {} exceeded its time or output limit", args[0]));
    }
    Ok(output)
}

fn git_bytes(root: &Path, args: &[&str], permit: &WorkerPermit) -> Result<Vec<u8>, String> {
    let output = git(root, args, None, permit)?;
    if !output.success() {
        return Err(format!(
            "git {}: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output.stdout)
}

fn utf8(bytes: Vec<u8>) -> Result<String, String> {
    String::from_utf8(bytes).map_err(|_| "Git returned a non-UTF-8 path or record".to_owned())
}

struct Repository {
    validate: SearchValidator,
    root: PathBuf,
    reachable: HashSet<String>,
    commits: HashMap<String, Option<String>>,
    names: HashMap<String, HashSet<String>>,
    patches: Option<HashMap<String, Vec<String>>>,
    renames: Option<HashMap<String, HashSet<String>>>,
}

enum Repair {
    Target(String),
    Unresolved(String),
}

impl Repository {
    fn new(
        root: PathBuf,
        validate: SearchValidator,
        permit: &WorkerPermit,
    ) -> Result<Self, String> {
        let reachable = utf8(git_bytes(&root, &["rev-list", "--all", "HEAD"], permit)?)?
            .lines()
            .map(str::to_owned)
            .collect();
        Ok(Self {
            validate,
            root,
            reachable,
            commits: HashMap::new(),
            names: HashMap::new(),
            patches: None,
            renames: None,
        })
    }

    fn commit(&mut self, revision: &str, permit: &WorkerPermit) -> Result<Option<String>, String> {
        if let Some(found) = self.commits.get(revision) {
            return Ok(found.clone());
        }
        let object = format!("{revision}^{{commit}}");
        let output = git(
            &self.root,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &object,
            ],
            None,
            permit,
        )?;
        let found = if output.success() {
            Some(utf8(output.stdout)?.trim().to_owned())
        } else if output.code() == Some(1) {
            None
        } else {
            return Err(format!(
                "git rev-parse: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        };
        self.commits.insert(revision.to_owned(), found.clone());
        Ok(found)
    }

    fn names(&mut self, revision: &str, permit: &WorkerPermit) -> Result<&HashSet<String>, String> {
        if !self.names.contains_key(revision) {
            let mut names: HashSet<String> = utf8(git_bytes(
                &self.root,
                &[
                    "ls-tree",
                    "-r",
                    "-t",
                    "-z",
                    "--name-only",
                    "--full-tree",
                    revision,
                ],
                permit,
            )?)?
            .split('\0')
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect();
            // ls-tree lists descendants, while the commit itself also names its root tree.
            names.insert(String::new());
            self.names.insert(revision.to_owned(), names);
        }
        Ok(&self.names[revision])
    }

    fn successor(&mut self, revision: &str, permit: &WorkerPermit) -> Result<Repair, String> {
        let patch = git_bytes(
            &self.root,
            &[
                "show",
                "--format=",
                "--no-ext-diff",
                "--no-textconv",
                "--binary",
                revision,
            ],
            permit,
        )?;
        let output = git(&self.root, &["patch-id", "--stable"], Some(patch), permit)?;
        if !output.success() {
            return Err("git patch-id failed".to_owned());
        }
        let patch = utf8(output.stdout)?;
        let Some(id) = patch.split_whitespace().next() else {
            return Ok(Repair::Unresolved(
                "unreachable commit has no patch ID".to_owned(),
            ));
        };
        if self.patches.is_none() {
            let history = git_bytes(
                &self.root,
                &[
                    "log",
                    "--all",
                    "HEAD",
                    "--no-merges",
                    "--format=%H",
                    "--patch",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--binary",
                ],
                permit,
            )?;
            let output = git(&self.root, &["patch-id", "--stable"], Some(history), permit)?;
            if !output.success() {
                return Err("git patch-id failed".to_owned());
            }
            let mut patches: HashMap<String, Vec<String>> = HashMap::new();
            for line in utf8(output.stdout)?.lines() {
                permit.check()?;
                if let Some((id, commit)) = line.split_once(' ') {
                    patches
                        .entry(id.to_owned())
                        .or_default()
                        .push(commit.to_owned());
                }
            }
            self.patches = Some(patches);
        }
        match self.patches.as_ref().unwrap().get(id).map(Vec::as_slice) {
            Some([only]) => Ok(Repair::Target(only.clone())),
            Some(matches) => Ok(Repair::Unresolved(format!(
                "unreachable commit has {} patch-ID successors",
                matches.len()
            ))),
            None => Ok(Repair::Unresolved(
                "unreachable commit has no reachable patch-ID successor".to_owned(),
            )),
        }
    }

    fn renamed_path(
        &mut self,
        name: &str,
        revision: &str,
        permit: &WorkerPermit,
    ) -> Result<Repair, String> {
        if self.renames.is_none() {
            let history = utf8(git_bytes(
                &self.root,
                &[
                    "log",
                    "--all",
                    "HEAD",
                    "--format=",
                    "--name-status",
                    "-z",
                    "--find-renames",
                    "--diff-filter=R",
                ],
                permit,
            )?)?;
            let mut records = history.split('\0');
            let mut renames: HashMap<String, HashSet<String>> = HashMap::new();
            while let Some(status) = records.next() {
                permit.check()?;
                if status.trim_start_matches('\n').starts_with('R') {
                    let old = records.next().ok_or("incomplete Git rename record")?;
                    let new = records.next().ok_or("incomplete Git rename record")?;
                    renames
                        .entry(old.to_owned())
                        .or_default()
                        .insert(new.to_owned());
                    renames
                        .entry(new.to_owned())
                        .or_default()
                        .insert(old.to_owned());
                }
            }
            self.renames = Some(renames);
        }
        let mut visited = HashSet::from([name.to_owned()]);
        let mut pending = VecDeque::from([name.to_owned()]);
        while let Some(path) = pending.pop_front() {
            permit.check()?;
            if let Some(neighbors) = self.renames.as_ref().unwrap().get(&path) {
                for neighbor in neighbors {
                    if visited.insert(neighbor.clone()) {
                        pending.push_back(neighbor.clone());
                    }
                }
            }
        }
        let mut matches: Vec<_> = visited
            .intersection(self.names(revision, permit)?)
            .cloned()
            .collect();
        matches.sort();
        match matches.as_slice() {
            [only] => Ok(Repair::Target(only.clone())),
            [] => Ok(Repair::Unresolved(
                "path is absent at the pinned commit with no renamed target".to_owned(),
            )),
            _ => Ok(Repair::Unresolved(format!(
                "path has {} renamed targets at the pinned commit",
                matches.len()
            ))),
        }
    }

    fn repair(
        &mut self,
        revision: &str,
        filename: &str,
        search: &str,
        path: &Path,
        relative_root: Option<&Path>,
        permit: &WorkerPermit,
    ) -> Result<Repair, String> {
        let Some(mut commit) = self.commit(revision, permit)? else {
            return Ok(Repair::Unresolved(
                "commit is unavailable or ambiguous".to_owned(),
            ));
        };
        let replaced = !self.reachable.contains(&commit);
        if replaced {
            commit = match self.successor(&commit, permit)? {
                Repair::Target(commit) => commit,
                unresolved => return Ok(unresolved),
            };
        }
        let name = path
            .strip_prefix(&self.root)
            .map_err(|_| "link path escaped its repository")?
            .to_str()
            .ok_or("link path is not UTF-8")?;
        let renamed = !self.names(&commit, permit)?.contains(name);
        let name = if renamed {
            match self.renamed_path(name, &commit, permit)? {
                Repair::Target(name) => name,
                unresolved => return Ok(unresolved),
            }
        } else {
            name.to_owned()
        };
        if !search.is_empty() {
            let object = format!("{commit}:{name}");
            let content = git_bytes(&self.root, &["show", "--no-ext-diff", &object], permit)?;
            let source = match std::str::from_utf8(&content) {
                Ok(source) => source,
                Err(_) => {
                    return Ok(Repair::Unresolved(
                        "search target is not UTF-8 text".to_owned(),
                    ))
                }
            };
            if let Ok(line) = search
                .strip_prefix("line:")
                .unwrap_or(search)
                .parse::<usize>()
            {
                if line == 0 || line > source.lines().count() {
                    return Ok(Repair::Unresolved(
                        "line target is outside the pinned file".to_owned(),
                    ));
                }
            }
            if let Err(error) = (self.validate)(source, path, search) {
                return Ok(Repair::Unresolved(format!(
                    "missing or invalid search target: {error}"
                )));
            }
        }
        let revision = if replaced || revision.len() > 8 {
            utf8(git_bytes(
                &self.root,
                &["rev-parse", "--short=8", &commit],
                permit,
            )?)?
            .trim()
            .to_owned()
        } else {
            revision.to_owned()
        };
        let filename = if !renamed {
            filename.to_owned()
        } else {
            let absolute = self.root.join(name);
            relative_root
                .filter(|_| !Path::new(filename).is_absolute() && !filename.starts_with("~/"))
                .and_then(|base| absolute.strip_prefix(base).ok())
                .unwrap_or(&absolute)
                .to_string_lossy()
                .into_owned()
        };
        Ok(Repair::Target(format!(
            "file-rev:{revision}:{filename}{}",
            if search.is_empty() {
                String::new()
            } else {
                format!("::{search}")
            }
        )))
    }
}

struct Auditor<'a> {
    validate: SearchValidator,
    root: PathBuf,
    repositories: HashMap<PathBuf, Repository>,
    permit: &'a WorkerPermit,
}

impl Auditor<'_> {
    fn repair(
        &mut self,
        current: &Path,
        target: &str,
        offset: usize,
        facts: &crate::document::structure::SourceFacts,
    ) -> Result<Repair, String> {
        let Some((Some(revision), filename, search)) = parsed_file_target(target) else {
            return Ok(Repair::Unresolved(
                "malformed revision-pinned link".to_owned(),
            ));
        };
        // Absolute and home-relative filenames ignore authored base errors,
        // exactly as document navigation does. All relative declarations are
        // prepared once from the original source, before any replacement.
        let directory = if crate::file_link::is_absolute_file_link(target) {
            None
        } else {
            match facts.link_base(offset) {
                Ok(base) => base,
                Err(error) => return Ok(Repair::Unresolved(error.to_string())),
            }
        };
        let authored_base = directory
            .as_ref()
            .map(|base| base.resolve(self.permit))
            .transpose()?;
        let mut candidates = Vec::new();
        if directory.is_some() {
            // Keep filename bytes and selectors separate, as navigation does.
            let file = LinkTarget::new(target, directory)
                .resolved_file(self.permit)?
                .expect("validated pinned target");
            candidates.push(file.filename);
        } else {
            for base in [current.parent().unwrap_or(&self.root), &self.root] {
                if let Some(path) = map_path(base, filename) {
                    if !candidates.contains(&path) {
                        candidates.push(path);
                    }
                }
            }
        }
        let mut reason = Repair::Unresolved("target repository is unavailable".to_owned());
        for path in candidates {
            let Some(root) = path.ancestors().find(|root| root.join(".git").exists()) else {
                continue;
            };
            let root = root.canonicalize().map_err(|error| error.to_string())?;
            if !self.repositories.contains_key(&root) {
                self.repositories.insert(
                    root.clone(),
                    Repository::new(root.clone(), self.validate, self.permit)?,
                );
            }
            let repair = self.repositories.get_mut(&root).unwrap().repair(
                &revision,
                filename,
                search,
                &path,
                authored_base
                    .as_deref()
                    .or_else(|| (root == self.root).then_some(self.root.as_path())),
                self.permit,
            )?;
            if let Repair::Target(mut updated) = repair {
                // An empty search suffix is valid syntax, not a fourth repair kind.
                if search.is_empty() && target.ends_with("::") {
                    updated.push_str("::");
                }
                return Ok(Repair::Target(updated));
            }
            reason = repair;
        }
        Ok(reason)
    }
}

struct FileEdit {
    path: PathBuf,
    original: Vec<u8>,
    replacement: Vec<u8>,
}
struct Plan {
    edits: Vec<FileEdit>,
    output: String,
    unresolved: usize,
}

fn fixture(path: &Path) -> bool {
    path.starts_with("tests")
        || path.starts_with("examples/link-test")
        || path
            .components()
            .any(|part| matches!(part.as_os_str().to_str(), Some("fixtures" | "corpus")))
}

fn placeholder(target: &str) -> bool {
    let revision = target
        .strip_prefix("file-rev:")
        .and_then(|s| s.split_once(':'))
        .map(|s| s.0)
        .unwrap_or("");
    matches!(
        revision
            .trim_matches(['<', '>'])
            .to_ascii_uppercase()
            .as_str(),
        "SHA" | "REV" | "COMMIT" | "HASH"
    )
}

fn escaped(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if ch.is_control() {
                ch.escape_default().to_string()
            } else {
                ch.to_string()
            }
        })
        .collect()
}

fn plan(
    cwd: PathBuf,
    paths: Vec<PathBuf>,
    validate: SearchValidator,
    permit: &WorkerPermit,
) -> Result<Plan, String> {
    let root = PathBuf::from(
        utf8(git_bytes(&cwd, &["rev-parse", "--show-toplevel"], permit)?)?.trim_end_matches('\n'),
    );
    let tracked = utf8(git_bytes(
        &root,
        &["ls-files", "-z", "--", crate::mode::ORG_FILE_GLOB],
        permit,
    )?)?;
    let mut selections = Vec::new();
    for path in paths {
        let path = cwd
            .join(path)
            .canonicalize()
            .map_err(|error| error.to_string())?;
        if !path.starts_with(&root) {
            return Err("selected path is outside the current Git repository".to_owned());
        }
        selections.push(path);
    }
    let mut auditor = Auditor {
        validate,
        root: root.clone(),
        repositories: HashMap::new(),
        permit,
    };
    let mut edits = Vec::new();
    let mut output = String::new();
    let (mut repaired, mut unchanged, mut unresolved, mut skipped, mut placeholders) =
        (0, 0, 0, 0, 0);
    let mut selected = HashSet::new();
    for name in tracked.split('\0').filter(|s| !s.is_empty()) {
        permit.check()?;
        let path = root.join(name);
        if !selections.is_empty()
            && !selections.iter().any(|selection| {
                path == *selection || (selection.is_dir() && path.starts_with(selection))
            })
        {
            continue;
        }
        selected.extend(
            selections
                .iter()
                .filter(|selection| path == **selection || path.starts_with(selection))
                .cloned(),
        );
        if fixture(Path::new(name)) {
            output.push_str(&format!(
                "{}: skipped: fixture or copied corpus\n",
                escaped(name)
            ));
            skipped += 1;
            continue;
        }
        let metadata =
            std::fs::symlink_metadata(&path).map_err(|error| format!("{name}: {error}"))?;
        if !metadata.is_file() || metadata.len() > FILE_LIMIT {
            return Err(format!(
                "{name}: needs a regular Org file of at most 16 MiB"
            ));
        }
        let original = std::fs::read(&path).map_err(|error| format!("{name}: {error}"))?;
        let source =
            std::str::from_utf8(&original).map_err(|_| format!("{name}: Org file is not UTF-8"))?;
        if !source.contains("[[file-rev:") {
            continue;
        }
        let facts = crate::document::structure::SourceFacts::build_with_context(
            source,
            crate::document::LiteralView::NONE,
            &crate::document::origins::Origins::default(),
            path.parent().unwrap_or(&root),
            Some(permit),
        )?;
        let mut changes = Vec::new();
        for (start, _) in source.match_indices("[[file-rev:") {
            permit.check()?;
            let start = start + 2;
            let rest = &source[start..];
            let Some(close) = crate::render::org_link_close(rest) else {
                continue;
            };
            let end = rest[..close].find("][").unwrap_or(close);
            let target = &rest[..end];
            let line = source[..start]
                .bytes()
                .filter(|byte| *byte == b'\n')
                .count()
                + 1;
            let prefix = format!("{}:{line}", escaped(name));
            if placeholder(target) {
                output.push_str(&format!("{prefix}: skipped: placeholder\n"));
                placeholders += 1;
                continue;
            }
            match auditor.repair(&path, target, start, &facts)? {
                Repair::Target(new) => {
                    output.push_str(&format!(
                        "{prefix}: {} -> {}\n",
                        escaped(target),
                        escaped(&new)
                    ));
                    if target == new {
                        unchanged += 1;
                    } else {
                        repaired += 1;
                        changes.push((start..start + end, new));
                    }
                }
                Repair::Unresolved(reason) => {
                    unresolved += 1;
                    output.push_str(&format!("{prefix}: unresolved: {}\n", escaped(&reason)));
                }
            }
        }
        if !changes.is_empty() {
            let mut replacement = source.to_owned();
            for (range, target) in changes.into_iter().rev() {
                replacement.replace_range(range, &target);
            }
            edits.push(FileEdit {
                path,
                original,
                replacement: replacement.into_bytes(),
            });
        }
    }
    if selections.iter().any(|path| !selected.contains(path)) {
        return Err("selected path contains no tracked Org files".to_owned());
    }
    output.push_str(&format!("summary: {repaired} repaired, {unchanged} unchanged, {unresolved} unresolved, {skipped} files skipped, {placeholders} placeholders skipped\n"));
    Ok(Plan {
        edits,
        output,
        unresolved,
    })
}

// Recheck regular files without admitting a replacement symlink. Rename below
// replaces the directory entry, so even a later symlink swap cannot redirect writes.
fn check_original(edit: &FileEdit) -> Result<std::fs::Metadata, String> {
    let metadata = std::fs::symlink_metadata(&edit.path).map_err(|error| error.to_string())?;
    if !metadata.is_file() {
        return Err(format!("{} is not a regular file", edit.path.display()));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&edit.path)
        .and_then(|file| file.take(FILE_LIMIT + 1).read_to_end(&mut bytes))
        .map_err(|error| error.to_string())?;
    if bytes != edit.original {
        return Err(format!(
            "{} changed during link inspection",
            edit.path.display()
        ));
    }
    Ok(metadata)
}

fn application_error(edits: &[FileEdit], published: usize, error: String) -> String {
    let paths = |files: &[FileEdit]| {
        if files.is_empty() {
            "  (none)".to_owned()
        } else {
            files
                .iter()
                .map(|edit| format!("  {}", edit.path.display()))
                .collect::<Vec<_>>()
                .join("\n")
        }
    };
    format!(
        "{error}\nAlready replaced:\n{}\nLeft untouched by fix-org-links:\n{}",
        paths(&edits[..published]),
        paths(&edits[published..])
    )
}

fn stage_edits(
    edits: &[FileEdit],
    mut write: impl FnMut(&mut std::fs::File, &[u8]) -> io::Result<()>,
) -> Result<Vec<tempfile::NamedTempFile>, String> {
    let mut staged = Vec::with_capacity(edits.len());
    for edit in edits {
        let mut stage = || -> Result<tempfile::NamedTempFile, String> {
            let metadata = check_original(edit)?;
            let mut temporary = tempfile::Builder::new()
                .prefix(".ov-fix-org-links-")
                .tempfile_in(edit.path.parent().unwrap_or_else(|| Path::new(".")))
                .map_err(|error| error.to_string())?;
            write(temporary.as_file_mut(), &edit.replacement)
                .and_then(|()| temporary.as_file().set_permissions(metadata.permissions()))
                .and_then(|()| temporary.as_file().sync_all())
                .map_err(|error| error.to_string())?;
            Ok(temporary)
        };
        staged.push(stage().map_err(|error| format!("{}: {error}", edit.path.display()))?);
    }
    Ok(staged)
}

fn check_staged(edit: &FileEdit, temporary: &tempfile::NamedTempFile) -> Result<(), String> {
    let metadata = check_original(edit)?;
    let staged_metadata = temporary
        .as_file()
        .metadata()
        .map_err(|error| error.to_string())?;
    if metadata.permissions() != staged_metadata.permissions() {
        return Err(format!(
            "{} permissions changed during link inspection",
            edit.path.display()
        ));
    }
    Ok(())
}

fn publish_edits(edits: &[FileEdit], staged: Vec<tempfile::NamedTempFile>) -> Result<(), String> {
    for (published, (edit, temporary)) in edits.iter().zip(staged).enumerate() {
        check_staged(edit, &temporary)
            .and_then(|()| {
                temporary
                    .persist(&edit.path)
                    .map(|_| ())
                    .map_err(|error| format!("{}: {error}", edit.path.display()))
            })
            .map_err(|error| application_error(edits, published, error))?;
    }
    Ok(())
}

fn apply_edits(
    edits: &[FileEdit],
    write: impl FnMut(&mut std::fs::File, &[u8]) -> io::Result<()>,
) -> Result<(), String> {
    // Finish every fallible write before publishing any file. Dropping staged
    // files removes them on every error path, including a later rename failure.
    let staged = stage_edits(edits, write).map_err(|error| application_error(edits, 0, error))?;
    for (edit, temporary) in edits.iter().zip(&staged) {
        check_staged(edit, temporary).map_err(|error| application_error(edits, 0, error))?;
    }
    publish_edits(edits, staged)
}

pub(crate) fn run(
    paths: Vec<PathBuf>,
    dry_run: bool,
    validate: SearchValidator,
) -> Result<i32, String> {
    let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
    let plan = WorkerJob::spawn_with_deadline(
        "Org link repair",
        Duration::from_secs(300),
        move |permit| plan(cwd, paths, validate, permit),
    )
    .wait_result()?;
    if !dry_run {
        apply_edits(&plan.edits, |file, bytes| file.write_all(bytes))?;
    }
    io::stdout()
        .lock()
        .write_all(plan.output.as_bytes())
        .map_err(|error| error.to_string())?;
    Ok(i32::from(plan.unresolved != 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edits(root: &Path) -> Vec<FileEdit> {
        ["first.org", "second.org", "third.org"]
            .into_iter()
            .map(|name| {
                let path = root.join(name);
                std::fs::write(&path, b"original").unwrap();
                FileEdit {
                    path,
                    original: b"original".to_vec(),
                    replacement: b"replacement".to_vec(),
                }
            })
            .collect()
    }

    fn assert_no_temps(root: &Path) {
        assert_eq!(std::fs::read_dir(root).unwrap().count(), 3);
    }

    #[test]
    fn staged_write_failure_keeps_every_original() {
        let root = tempfile::tempdir().unwrap();
        let edits = edits(root.path());
        let mut writes = 0;
        let error = apply_edits(&edits, |file, bytes| {
            writes += 1;
            if writes == 2 {
                file.write_all(&bytes[..3])?;
                return Err(io::Error::other("injected write failure"));
            }
            file.write_all(bytes)
        })
        .unwrap_err();
        assert!(error.contains("injected write failure"), "{error}");
        for edit in &edits {
            assert_eq!(std::fs::read(&edit.path).unwrap(), edit.original);
            assert!(error.contains(edit.path.to_str().unwrap()), "{error}");
        }
        assert_no_temps(root.path());
    }

    #[test]
    fn concurrent_edit_after_planning_prevents_publication() {
        let root = tempfile::tempdir().unwrap();
        let edits = edits(root.path());
        let mut writes = 0;
        let error = apply_edits(&edits, |file, bytes| {
            file.write_all(bytes)?;
            writes += 1;
            if writes == edits.len() {
                std::fs::write(&edits[0].path, b"user edit")?;
            }
            Ok(())
        })
        .unwrap_err();
        assert!(error.contains("changed during link inspection"), "{error}");
        assert!(error.contains("Already replaced:\n  (none)"), "{error}");
        assert_eq!(std::fs::read(&edits[0].path).unwrap(), b"user edit");
        for edit in &edits[1..] {
            assert_eq!(std::fs::read(&edit.path).unwrap(), edit.original);
        }
        assert_no_temps(root.path());
    }

    #[test]
    fn publication_conflict_reports_replaced_and_untouched_paths() {
        let root = tempfile::tempdir().unwrap();
        let edits = edits(root.path());
        let staged = stage_edits(&edits, |file, bytes| file.write_all(bytes)).unwrap();
        for (edit, temporary) in edits.iter().zip(&staged) {
            check_staged(edit, temporary).unwrap();
        }
        // Model an edit arriving after preflight, before this file's rename.
        std::fs::write(&edits[1].path, b"user edit").unwrap();
        let error = publish_edits(&edits, staged).unwrap_err();
        let expected = format!(
            "Already replaced:\n  {}\nLeft untouched by fix-org-links:\n  {}\n  {}",
            edits[0].path.display(),
            edits[1].path.display(),
            edits[2].path.display()
        );
        assert!(error.contains(&expected), "{error}");
        assert_eq!(std::fs::read(&edits[0].path).unwrap(), edits[0].replacement);
        assert_eq!(std::fs::read(&edits[1].path).unwrap(), b"user edit");
        assert_eq!(std::fs::read(&edits[2].path).unwrap(), edits[2].original);
        assert_no_temps(root.path());
    }

    #[test]
    fn rename_failure_stops_and_cleans_pending_files() {
        let root = tempfile::tempdir().unwrap();
        let edits = edits(root.path());
        let staged = stage_edits(&edits, |file, bytes| file.write_all(bytes)).unwrap();
        for (edit, temporary) in edits.iter().zip(&staged) {
            check_staged(edit, temporary).unwrap();
        }
        // Make the second rename fail after preflight without changing its destination.
        std::fs::remove_file(staged[1].path()).unwrap();
        let error = publish_edits(&edits, staged).unwrap_err();
        let expected = format!(
            "Already replaced:\n  {}\nLeft untouched by fix-org-links:\n  {}\n  {}",
            edits[0].path.display(),
            edits[1].path.display(),
            edits[2].path.display()
        );
        assert!(error.contains(&expected), "{error}");
        assert_eq!(std::fs::read(&edits[0].path).unwrap(), edits[0].replacement);
        for edit in &edits[1..] {
            assert_eq!(std::fs::read(&edit.path).unwrap(), edit.original);
        }
        assert_no_temps(root.path());
    }

    #[test]
    fn successful_publication_replaces_every_file() {
        let root = tempfile::tempdir().unwrap();
        let edits = edits(root.path());
        apply_edits(&edits, |file, bytes| file.write_all(bytes)).unwrap();
        for edit in &edits {
            assert_eq!(std::fs::read(&edit.path).unwrap(), edit.replacement);
        }
        assert_no_temps(root.path());
    }

    #[cfg(unix)]
    #[test]
    fn publication_preserves_permissions_including_read_only() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let edits = edits(root.path());
        for (edit, mode) in edits.iter().zip([0o444, 0o640, 0o600]) {
            std::fs::set_permissions(&edit.path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        apply_edits(&edits, |file, bytes| file.write_all(bytes)).unwrap();
        for (edit, mode) in edits.iter().zip([0o444, 0o640, 0o600]) {
            assert_eq!(
                std::fs::metadata(&edit.path).unwrap().permissions().mode() & 0o777,
                mode
            );
            assert_eq!(std::fs::read(&edit.path).unwrap(), edit.replacement);
        }
        assert_no_temps(root.path());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_swap_after_staging_is_refused_without_touching_target() {
        let root = tempfile::tempdir().unwrap();
        let edits = edits(root.path());
        let mut writes = 0;
        let error = apply_edits(&edits, |file, bytes| {
            file.write_all(bytes)?;
            writes += 1;
            if writes == edits.len() {
                std::fs::remove_file(&edits[0].path)?;
                std::os::unix::fs::symlink(&edits[1].path, &edits[0].path)?;
            }
            Ok(())
        })
        .unwrap_err();
        assert!(error.contains("not a regular file"), "{error}");
        assert!(std::fs::symlink_metadata(&edits[0].path)
            .unwrap()
            .is_symlink());
        for edit in &edits[1..] {
            assert_eq!(std::fs::read(&edit.path).unwrap(), edit.original);
        }
        assert_no_temps(root.path());
    }
}
