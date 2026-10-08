use super::{Children, EntryKind, Facts, Limit, Limits, Node, Policy};
use crate::worker::WorkerPermit;
use ignore::WalkBuilder;
use std::{collections::VecDeque, ffi::OsStr, os::unix::ffi::OsStrExt, path::Path};

/// Mutable discovery state is moved between workers without rescanning parents.
struct Scanner {
    facts: Facts,
    limits: Limits,
    queue: VecDeque<usize>,
}

impl Scanner {
    fn new(
        root: &Path,
        policy: Policy,
        limits: Limits,
        permit: &WorkerPermit,
    ) -> Result<Self, String> {
        permit.check()?;
        if !root.is_dir() {
            return Err("Directory root is unavailable".to_owned());
        }
        let facts = Facts::seed(root, policy);
        let label = facts.label(0).len();
        if limits.nodes == 0 || label + std::mem::size_of::<Node>() > limits.bytes {
            return Err("Directory limits cannot hold the root".to_owned());
        }
        Ok(Self {
            facts,
            limits,
            queue: VecDeque::from([0]),
        })
    }

    fn visit_next(&mut self, permit: &WorkerPermit) -> Result<bool, String> {
        let Some(parent) = self.queue.pop_front() else {
            return Ok(false);
        };
        self.visit(parent, permit)?;
        Ok(true)
    }

    fn visit(&mut self, parent: usize, permit: &WorkerPermit) -> Result<(), String> {
        let Self {
            facts,
            limits,
            queue,
        } = self;
        let policy = facts.policy;
        permit.check()?;
        if facts.nodes[parent].depth >= limits.depth {
            facts.nodes[parent].state = Children::DepthLimited;
            for entry in queue.drain(..) {
                permit.check()?;
                facts.nodes[entry].state = Children::DepthLimited;
            }
            facts.limit = Some(Limit::Depth);
            return Ok(());
        }
        let path = facts.path(parent);
        let mut builder = WalkBuilder::new(&path);
        builder
            .max_depth(Some(1))
            .follow_links(false)
            .hidden(!policy.hidden)
            .ignore(!policy.no_ignore)
            .git_ignore(!policy.no_ignore)
            .git_global(!policy.no_ignore)
            .git_exclude(!policy.no_ignore);
        let start = facts.nodes.len();
        let mut unreadable = false;
        for entry in builder.build() {
            permit.check()?;
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => {
                    unreadable = true;
                    continue;
                }
            };
            if entry.depth() == 0 {
                continue;
            }
            let Some(file_type) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name();
            let kind = if file_type.is_symlink() {
                EntryKind::Symlink
            } else if file_type.is_dir() {
                EntryKind::Directory
            } else if file_type.is_file() {
                EntryKind::File
            } else {
                EntryKind::Other
            };
            // Generated directories and binary extensions are always excluded,
            // just as in paths::file_listing_command, even with ignores off.
            if kind == EntryKind::Directory
                && crate::paths::JUNK_DIRECTORIES
                    .iter()
                    .any(|excluded| name == OsStr::new(excluded))
            {
                continue;
            }
            if kind != EntryKind::Directory && crate::mode::excluded_listing_path(entry.path()) {
                continue;
            }
            let raw = name.as_bytes();
            let label =
                crate::input_safety::sanitize_label_owned(name.to_string_lossy().into_owned());
            if facts.nodes.len() >= limits.nodes {
                facts.limit = Some(Limit::Nodes);
                break;
            }
            let bytes = facts.names.len()
                + facts.labels.len()
                + (facts.nodes.len() + 1) * std::mem::size_of::<Node>()
                + raw.len()
                + label.len();
            if bytes > limits.bytes {
                facts.limit = Some(Limit::Bytes);
                break;
            }
            let name_start = facts.names.len();
            facts.names.extend_from_slice(raw);
            let label_start = facts.labels.len();
            facts.labels.push_str(&label);
            facts.nodes.push(Node {
                parent: Some(parent),
                name: name_start..facts.names.len(),
                label: label_start..facts.labels.len(),
                kind,
                children: 0..0,
                state: if kind == EntryKind::Directory {
                    Children::Pending
                } else {
                    Children::Complete
                },
                depth: facts.nodes[parent].depth + 1,
            });
        }
        let end = facts.nodes.len();
        let names = &facts.names;
        facts.nodes[start..end].sort_by(|a, b| {
            let left = &names[a.name.clone()];
            let right = &names[b.name.clone()];
            left.iter()
                .map(u8::to_ascii_lowercase)
                .cmp(right.iter().map(u8::to_ascii_lowercase))
                .then_with(|| left.cmp(right))
        });
        facts.nodes[parent].children = start..end;
        if unreadable {
            facts.unreadable_directories += 1;
        }
        facts.nodes[parent].state = if facts.limit.is_some() {
            Children::Pending
        } else if unreadable {
            Children::Unreadable
        } else {
            Children::Complete
        };
        if facts.limit.is_some() {
            queue.clear();
            return Ok(());
        }
        queue.extend((start..end).filter(|entry| facts.is_dir(*entry)));
        Ok(())
    }

    fn finish(mut self, permit: &WorkerPermit) -> Result<Facts, String> {
        while self.visit_next(permit)? {}
        self.facts.discovery_complete = true;
        Ok(self.facts)
    }
}

pub(super) fn scan(
    root: &Path,
    policy: Policy,
    limits: Limits,
    permit: &WorkerPermit,
) -> Result<Facts, String> {
    Scanner::new(root, policy, limits, permit)?.finish(permit)
}

/// Admit one immutable prefix after whole-directory enumerations, retaining the
/// original traversal for completion. The node threshold is checked between
/// directories so accepted children stay sorted and form contiguous ranges.
pub(super) fn scan_navigation(
    root: &Path,
    policy: Policy,
    limits: Limits,
    budget: usize,
    permit: &WorkerPermit,
) -> Result<crate::tui::entry_view::EntryLoad, String> {
    use crate::{tui::entry_view::OwnedSnapshot, worker::WorkerJob};
    use std::sync::Arc;
    let mut scanner = Scanner::new(root, policy, limits, permit)?;
    for _ in 0..budget.max(1) {
        if !scanner.visit_next(permit)? || scanner.facts.len() >= 4096 {
            break;
        }
    }
    if scanner.queue.is_empty() {
        scanner.facts.discovery_complete = true;
        return Ok(crate::tui::entry_view::EntryLoad {
            snapshot: Arc::new(scanner.facts),
            discovery: None,
        });
    }
    let snapshot = Arc::new(scanner.facts.clone());
    let discovery = WorkerJob::spawn_waking("entry-discovery", move |permit| {
        Ok(OwnedSnapshot::new(Arc::new(scanner.finish(permit)?)))
    });
    Ok(crate::tui::entry_view::EntryLoad {
        snapshot,
        discovery: Some(discovery),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resumed_scanner_does_not_enumerate_finished_parents_again() {
        let tree = crate::directory::tests::Tree::new();
        tree.file("branch/old.org");
        let permit = WorkerPermit::for_test();
        let mut scanner =
            Scanner::new(&tree.0, Policy::default(), Limits::default(), &permit).unwrap();
        assert!(scanner.visit_next(&permit).unwrap());
        tree.file("new-root.org");
        tree.file("branch/new-child.org");
        let facts = scanner.finish(&permit).unwrap();
        let paths: Vec<_> = (0..facts.len()).map(|entry| facts.path(entry)).collect();
        assert!(!paths.contains(&tree.0.join("new-root.org")));
        assert!(paths.contains(&tree.0.join("branch/new-child.org")));
    }
}
