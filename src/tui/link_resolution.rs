//! Worker-owned file-link resolution. Mode adapters provide only the link text
//! and the immutable origin; navigation admits the resulting path separately.

use super::FileLink;
use crate::{
    file_link::{map_path, normalize_path},
    resource::OriginDescriptor,
    worker::WorkerPermit,
};
use std::{
    io,
    path::{Path, PathBuf},
};

fn checked(permit: &WorkerPermit) -> io::Result<()> {
    permit.check().map_err(io::Error::other)
}

/// Resolve a file link while the originating worker still owns its deadline.
/// The presented namespace remains the base for mounted resources; their
/// physical origin supplies the repository and relative source path.
pub(super) fn resolve_file(
    permit: &WorkerPermit,
    current: &Path,
    target: &crate::file_link::LinkTarget,
    origin: Option<&OriginDescriptor>,
) -> io::Result<Option<FileLink>> {
    checked(permit)?;
    let Some(file) = target.resolved_file(permit).map_err(io::Error::other)? else {
        return Ok(None);
    };
    let revision = file.revision;
    let search = file.selector;
    let filename = file
        .filename
        .to_str()
        .ok_or_else(|| io::Error::other("file target is not UTF-8"))?;
    let physical_base = origin
        .filter(|origin| current == origin.path)
        .map(|origin| origin.cwd.join(origin.path.file_name().unwrap_or_default()));
    let Some(path) = resolve_path(
        permit,
        physical_base.as_deref().unwrap_or(current),
        filename,
        revision.as_deref(),
        origin.and_then(|origin| {
            origin
                .link_repository
                .as_deref()
                .or(origin.repository.as_deref())
        }),
    )?
    else {
        return Ok(None);
    };
    let line = search
        .strip_prefix("line:")
        .unwrap_or(&search)
        .parse::<usize>()
        .ok()
        .filter(|line| *line > 0);
    Ok(Some(FileLink {
        path: normalize_path(&path),
        revision,
        line,
        search: (!search.is_empty()).then(|| search.to_owned()),
        column: None,
    }))
}

/// Same-file selectors retain the captured snapshot, including authored bases.
/// Filesystem equivalence checks run only on the owning worker.
pub(super) fn local_target(
    permit: &WorkerPermit,
    target: &crate::file_link::LinkTarget,
    source: &str,
    path: &Path,
) -> Result<Option<crate::target_selection::InternalLink>, String> {
    permit.check()?;
    if !target.has_base() {
        return crate::target_selection::internal_link(source, path, target.text())
            .map_err(|error| error.to_string());
    }
    let file = target.resolved_file(permit)?.expect("authored file target");
    if file.revision.is_some() || file.selector.is_empty() {
        return Ok(None);
    }
    let same = file.filename == path
        || match (file.filename.canonicalize(), path.canonicalize()) {
            (Ok(candidate), Ok(path)) => candidate == path,
            _ => false,
        };
    permit.check()?;
    if !same {
        return Ok(None);
    }
    crate::target_selection::internal_link(source, path, &format!("file:::{}", file.selector))
        .map_err(|error| error.to_string())
}

#[derive(Default)]
struct RelatedMap {
    repos: Vec<PathBuf>,
    paths: Vec<(PathBuf, PathBuf)>,
}

/// The nearest project or Git root, using the original root policy while
/// checking every filesystem probe against the owning worker's cancellation.
pub(super) fn search_root(permit: &WorkerPermit, path: &Path) -> io::Result<PathBuf> {
    for candidate in path.ancestors() {
        checked(permit)?;
        if candidate.join(".git").exists()
            || (candidate.join("notes").is_dir() && candidate.join("AGENTS.md").is_file())
        {
            return Ok(candidate.to_owned());
        }
    }
    checked(permit)?;
    Ok(path.parent().unwrap_or(path).to_owned())
}

fn repo_roots(permit: &WorkerPermit, current: &Path) -> io::Result<Vec<PathBuf>> {
    checked(permit)?;
    let absolute = if current.is_absolute() {
        current.to_owned()
    } else {
        std::env::current_dir().unwrap_or_default().join(current)
    };
    let mut roots = vec![search_root(permit, &absolute)?];
    for ancestor in absolute.parent().into_iter().flat_map(Path::ancestors) {
        checked(permit)?;
        if ancestor.join(".git").exists() && !roots.iter().any(|root| root == ancestor) {
            roots.push(ancestor.to_owned());
        }
    }
    Ok(roots)
}

fn related_map(permit: &WorkerPermit, current: &Path, roots: &[PathBuf]) -> io::Result<RelatedMap> {
    checked(permit)?;
    let mut map = RelatedMap::default();
    let absolute = if current.is_absolute() {
        current.to_owned()
    } else {
        std::env::current_dir().unwrap_or_default().join(current)
    };
    let outermost = roots.last().map(PathBuf::as_path);
    for directory in absolute.parent().into_iter().flat_map(Path::ancestors) {
        checked(permit)?;
        let file = directory.join(".ov-related-map");
        // The shared reader opens a nonblocking regular descriptor, bounds
        // growth during the read, and checks descriptor/path stamps together.
        let contents = match crate::loading::read_file_snapshot_bounded(&file, permit, 64 * 1024) {
            Ok(snapshot) => snapshot,
            Err(_) => {
                checked(permit)?;
                if Some(directory) == outermost {
                    break;
                }
                continue;
            }
        };
        let contents = contents.bytes.text().unwrap_or_default();
        for line in contents.lines().map(str::trim) {
            checked(permit)?;
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            // `alt-root` is consumed by the project's initial picker policy;
            // it does not participate in file-link resolution.
            if let Some(path) = line
                .strip_prefix("repo ")
                .and_then(|value| map_path(directory, value))
            {
                if !map.repos.contains(&path) {
                    map.repos.push(path);
                }
            } else if let Some((from, to)) = line
                .strip_prefix("map ")
                .and_then(|value| value.split_once(" => "))
            {
                if let (Some(from), Some(to)) = (map_path(directory, from), map_path(directory, to))
                {
                    map.paths.push((from, to));
                }
            }
        }
        if Some(directory) == outermost {
            break;
        }
    }
    Ok(map)
}

pub(super) fn resolve_path(
    permit: &WorkerPermit,
    current: &Path,
    filename: &str,
    revision: Option<&str>,
    repository: Option<&Path>,
) -> io::Result<Option<PathBuf>> {
    let mut roots = repo_roots(permit, current)?;
    if let Some(repository) = repository {
        roots.insert(0, repository.to_owned());
    }
    let related = related_map(permit, current, &roots)?;
    let mut candidates = Vec::new();
    if filename.starts_with("~/") || Path::new(filename).is_absolute() {
        let Some(original) = map_path(Path::new("/"), filename) else {
            return Ok(None);
        };
        candidates.push(original.clone());
        for (from, to) in &related.paths {
            if let Ok(suffix) = original.strip_prefix(from) {
                let mapped = normalize_path(&to.join(suffix));
                if !candidates.contains(&mapped) {
                    candidates.push(mapped);
                }
            }
        }
    } else {
        checked(permit)?;
        let absolute = if current.is_absolute() {
            current.to_owned()
        } else {
            std::env::current_dir()?.join(current)
        };
        let parent = absolute.parent().unwrap_or(Path::new("."));
        candidates.push(normalize_path(&parent.join(filename)));
        for root in roots.iter().chain(&related.repos) {
            let candidate = normalize_path(&root.join(filename));
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
    }
    // Finish the ordinary current-file search before any historical probe.
    for path in &candidates {
        checked(permit)?;
        if path.is_file() || path.is_dir() {
            return Ok(Some(path.clone()));
        }
    }
    if let Some(revision) = revision {
        for path in &candidates {
            checked(permit)?;
            let root = search_root(permit, path)?;
            if let Ok(relative) = path.strip_prefix(&root) {
                let found = crate::git_resource::file_exists(permit, &root, relative, revision)?;
                checked(permit)?;
                if found {
                    return Ok(Some(path.clone()));
                }
            }
        }
    }
    checked(permit)?;
    Ok(candidates.into_iter().next())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "ov-link-resolver-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn current_candidates_precede_historical_probes_and_keep_the_original_fallback() {
        let fixture = Fixture::new();
        let current = fixture.0.join("notes/review/index.org");
        std::fs::create_dir_all(current.parent().unwrap()).unwrap();
        std::fs::create_dir_all(fixture.0.join(".git")).unwrap();
        std::fs::write(fixture.0.join("target.org"), "* Current\n").unwrap();
        let permit = WorkerPermit::for_test();
        let found = resolve_path(&permit, &current, "target.org", Some("deadbeef"), None)
            .unwrap()
            .unwrap();
        assert_eq!(found, fixture.0.join("target.org"));
        let missing = resolve_path(&permit, &current, "missing.org", Some("deadbeef"), None)
            .unwrap()
            .unwrap();
        assert_eq!(missing, fixture.0.join("notes/review/missing.org"));
    }

    #[test]
    fn oversized_or_nonregular_sidecar_cannot_change_resolution() {
        let fixture = Fixture::new();
        let review = fixture.0.join("review");
        std::fs::create_dir_all(&review).unwrap();
        let current = review.join("index.org");
        let map = review.join(".ov-related-map");
        let remote = fixture.0.join("remote");
        std::fs::create_dir_all(&remote).unwrap();
        std::fs::write(remote.join("target.org"), "* Remote\n").unwrap();
        let permit = WorkerPermit::for_test();

        std::fs::write(&map, format!("repo ../remote\n{}", "#".repeat(65_536))).unwrap();
        assert_eq!(
            resolve_path(&permit, &current, "target.org", None, None).unwrap(),
            Some(review.join("target.org"))
        );
        std::fs::remove_file(&map).unwrap();
        std::fs::create_dir(&map).unwrap();
        assert_eq!(
            resolve_path(&permit, &current, "target.org", None, None).unwrap(),
            Some(review.join("target.org"))
        );
        std::fs::remove_dir(&map).unwrap();
        std::fs::write(&map, "repo ../remote\n").unwrap();
        assert_eq!(
            resolve_path(&permit, &current, "target.org", None, None).unwrap(),
            Some(remote.join("target.org"))
        );
    }
}
