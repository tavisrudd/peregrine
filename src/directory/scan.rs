use super::ignore_rules::{DirectoryMatcher, FrameRef, Rules, Verdict};
use super::{Children, EntryKind, Facts, Limit, Limits, Node, Policy};
use crate::worker::WorkerPermit;
use std::{collections::VecDeque, ffi::OsStr, ops::Range, os::unix::ffi::OsStrExt, path::Path};

/// Mutable discovery state is moved between workers without rescanning parents.
/// Ignore rules are compiled once per scan: the global and parent rules on
/// creation, then each visited directory's own files as one frame.
struct Scanner {
    facts: Facts,
    limits: Limits,
    queue: VecDeque<(usize, FrameRef)>,
    rules: Rules,
    matcher: DirectoryMatcher,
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
        let rules = Rules::load(root, policy.no_ignore);
        Ok(Self {
            facts,
            limits,
            queue: VecDeque::from([(0, rules.root_frame())]),
            rules,
            matcher: DirectoryMatcher::default(),
        })
    }

    fn visit_next(&mut self, permit: &WorkerPermit) -> Result<bool, String> {
        let Some((parent, frame)) = self.queue.pop_front() else {
            return Ok(false);
        };
        self.visit(parent, frame, permit)?;
        Ok(true)
    }

    fn visit(
        &mut self,
        parent: usize,
        frame: FrameRef,
        permit: &WorkerPermit,
    ) -> Result<(), String> {
        let Self {
            facts,
            limits,
            queue,
            rules,
            matcher,
        } = self;
        let policy = facts.policy;
        permit.check()?;
        if facts.nodes[parent].depth >= limits.depth {
            facts.nodes[parent].state = Children::DepthLimited;
            for (entry, _) in queue.drain(..) {
                permit.check()?;
                facts.nodes[entry].state = Children::DepthLimited;
            }
            facts.limit = Some(Limit::Depth);
            return Ok(());
        }
        let path = facts.path(parent);
        // Errors in an ancestor's ignore files were reported on every visit
        // below them by the walker this replaces.
        let mut unreadable = rules.inherited_error(frame);
        let frame = rules.enter(&path, frame);
        matcher.prepare(rules, frame, &path, &facts.root);
        let start = facts.nodes.len();
        match std::fs::read_dir(&path) {
            Err(_) => unreadable = true,
            Ok(entries) => {
                for entry in entries {
                    permit.check()?;
                    let Ok(entry) = entry else {
                        unreadable = true;
                        continue;
                    };
                    let Ok(file_type) = entry.file_type() else {
                        unreadable = true;
                        continue;
                    };
                    let name = entry.file_name();
                    let name = name.as_os_str();
                    let kind = if file_type.is_symlink() {
                        EntryKind::Symlink
                    } else if file_type.is_dir() {
                        EntryKind::Directory
                    } else if file_type.is_file() {
                        EntryKind::File
                    } else {
                        EntryKind::Other
                    };
                    match matcher.matched(rules, name, kind == EntryKind::Directory) {
                        Verdict::Ignore => continue,
                        Verdict::None if !policy.hidden && name.as_bytes().starts_with(b".") => {
                            continue
                        }
                        Verdict::None | Verdict::Whitelist => {}
                    }
                    // Generated directories and binary extensions are always excluded,
                    // just as in paths::file_listing_command, even with ignores off.
                    if kind == EntryKind::Directory
                        && crate::paths::JUNK_DIRECTORIES
                            .iter()
                            .any(|excluded| name == OsStr::new(excluded))
                    {
                        continue;
                    }
                    if kind != EntryKind::Directory
                        && crate::mode::excluded_listing_path(Path::new(name))
                    {
                        continue;
                    }
                    if facts.nodes.len() >= limits.nodes {
                        facts.limit = Some(Limit::Nodes);
                        break;
                    }
                    let used = facts.names.len()
                        + facts.labels.len()
                        + (facts.nodes.len() + 1) * std::mem::size_of::<Node>();
                    let Some((name, label)) = pack_name(
                        &mut facts.names,
                        &mut facts.labels,
                        name,
                        limits.bytes.saturating_sub(used),
                    ) else {
                        facts.limit = Some(Limit::Bytes);
                        break;
                    };
                    facts.nodes.push(Node {
                        parent: Some(parent),
                        name,
                        label,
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
            }
        }
        let end = facts.nodes.len();
        sort_children(&mut facts.nodes[start..end], &facts.names);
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
        queue.extend(
            (start..end)
                .filter(|entry| facts.is_dir(*entry))
                .map(|entry| (entry, frame)),
        );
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

/// Copy raw identity and safe display text into their packed arenas. Clean UTF-8
/// borrows through both decoding and sanitation, allocating only arena growth.
pub(super) fn pack_name(
    names: &mut Vec<u8>,
    labels: &mut String,
    name: &OsStr,
    available: usize,
) -> Option<(Range<usize>, Range<usize>)> {
    let raw = name.as_bytes();
    let decoded = name.to_string_lossy();
    let label = ov_text::sanitize_label(&decoded);
    if raw.len().saturating_add(label.len()) > available {
        return None;
    }
    let name_start = names.len();
    let label_start = labels.len();
    names.extend_from_slice(raw);
    labels.push_str(&label);
    Some((name_start..names.len(), label_start..labels.len()))
}

pub(super) fn sort_children(nodes: &mut [Node], names: &[u8]) {
    nodes.sort_unstable_by(|a, b| {
        let left = &names[a.name.clone()];
        let right = &names[b.name.clone()];
        left.iter()
            .map(u8::to_ascii_lowercase)
            .cmp(right.iter().map(u8::to_ascii_lowercase))
            .then_with(|| left.cmp(right))
            // Packed, nonempty filenames have unique increasing offsets. This
            // preserves the old stable insertion order even if a changing
            // directory enumeration repeats a raw filename.
            .then_with(|| a.name.start.cmp(&b.name.start))
    });
}

/// The scan after its root enumeration, which a launcher starts before the
/// viewport's enumeration budget is known.
pub(super) struct StartedScan {
    scanner: Scanner,
    more: bool,
}

/// Resolve the root and enumerate it: the first step of every navigation load.
pub(super) fn start_navigation(
    root: &Path,
    policy: Policy,
    limits: Limits,
    permit: &WorkerPermit,
) -> Result<StartedScan, String> {
    // Stages name the startup listing's phases for the interaction trace; each
    // covers whole directory enumerations, so none is recorded per entry.
    let _root_stage = crate::event_trace::stage("directory root read");
    let mut scanner = Scanner::new(root, policy, limits, permit)?;
    let more = scanner.visit_next(permit)?;
    Ok(StartedScan { scanner, more })
}

impl StartedScan {
    /// Admit one immutable prefix after whole-directory enumerations, retaining
    /// the original traversal for completion. The node threshold is checked
    /// between directories so accepted children stay sorted and form
    /// contiguous ranges.
    pub(super) fn finish(
        self,
        budget: usize,
        permit: &WorkerPermit,
    ) -> Result<crate::tui::entry_view::EntryLoad, String> {
        use crate::event_trace::{self as trace, AttributeValue};
        use crate::{tui::entry_view::OwnedSnapshot, worker::WorkerJob};
        use std::sync::Arc;
        let Self {
            mut scanner,
            mut more,
        } = self;
        let prefix_stage = trace::stage("directory prefix scan");
        let mut attempts = 1;
        let mut enumerations = usize::from(more);
        while more && attempts < budget.max(1) && scanner.facts.len() < 4096 {
            more = scanner.visit_next(permit)?;
            attempts += 1;
            enumerations += usize::from(more);
        }
        trace::attribute(
            "ov.directory.enumerations",
            AttributeValue::U64(enumerations as u64),
        );
        trace::attribute(
            "ov.directory.nodes",
            AttributeValue::U64(scanner.facts.len() as u64),
        );
        drop(prefix_stage);
        if scanner.queue.is_empty() {
            scanner.facts.discovery_complete = true;
            return Ok(crate::tui::entry_view::EntryLoad {
                snapshot: Arc::new(scanner.facts),
                discovery: None,
            });
        }
        let copy_stage = trace::stage("directory prefix copy");
        let snapshot = Arc::new(scanner.facts.clone());
        drop(copy_stage);
        // The rest of the traversal is follow-up work: its task span outlives the
        // interaction that started it and is not one of its foreground barriers.
        let discovery = WorkerJob::spawn_waking("entry-discovery", move |permit| {
            let facts = scanner.finish(permit)?;
            trace::attribute(
                "ov.directory.nodes",
                AttributeValue::U64(facts.len() as u64),
            );
            Ok(OwnedSnapshot::new(Arc::new(facts)))
        });
        Ok(crate::tui::entry_view::EntryLoad {
            snapshot,
            discovery: Some(discovery),
        })
    }
}

pub(super) fn scan_navigation(
    root: &Path,
    policy: Policy,
    limits: Limits,
    budget: usize,
    permit: &WorkerPermit,
) -> Result<crate::tui::entry_view::EntryLoad, String> {
    start_navigation(root, policy, limits, permit)?.finish(budget, permit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ignore::WalkBuilder;

    /// The scan this module used to run, one `ignore` walker per directory,
    /// kept as the reference for ignore-rule parity.
    fn walker_scan(root: &Path, policy: Policy, limits: Limits) -> Facts {
        let mut facts = Facts::seed(root, policy);
        let mut queue = VecDeque::from([0]);
        while let Some(parent) = queue.pop_front() {
            if facts.nodes[parent].depth >= limits.depth {
                facts.nodes[parent].state = Children::DepthLimited;
                for entry in queue.drain(..) {
                    facts.nodes[entry].state = Children::DepthLimited;
                }
                facts.limit = Some(Limit::Depth);
                break;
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
                let Ok(entry) = entry else {
                    unreadable = true;
                    continue;
                };
                if entry.depth() == 0 {
                    continue;
                }
                let file_type = entry.file_type().unwrap();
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
                if kind == EntryKind::Directory
                    && crate::paths::JUNK_DIRECTORIES
                        .iter()
                        .any(|excluded| name == OsStr::new(excluded))
                {
                    continue;
                }
                if kind != EntryKind::Directory && crate::mode::excluded_listing_path(entry.path())
                {
                    continue;
                }
                if facts.nodes.len() >= limits.nodes {
                    facts.limit = Some(Limit::Nodes);
                    break;
                }
                let used = facts.names.len()
                    + facts.labels.len()
                    + (facts.nodes.len() + 1) * std::mem::size_of::<Node>();
                let Some((name, label)) = pack_name(
                    &mut facts.names,
                    &mut facts.labels,
                    name,
                    limits.bytes.saturating_sub(used),
                ) else {
                    facts.limit = Some(Limit::Bytes);
                    break;
                };
                facts.nodes.push(Node {
                    parent: Some(parent),
                    name,
                    label,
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
            sort_children(&mut facts.nodes[start..end], &facts.names);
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
                break;
            }
            queue.extend((start..end).filter(|entry| facts.is_dir(*entry)));
        }
        facts.discovery_complete = true;
        facts
    }

    fn paths(facts: &Facts) -> Vec<String> {
        (1..facts.len())
            .map(|entry| facts.relative_label(entry))
            .collect()
    }

    #[test]
    fn compiled_ignore_rules_match_the_per_directory_walker() {
        let tree = crate::directory::tests::Tree::new();
        let write = |path: &str, text: &str| {
            let path = tree.0.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        // Rules above the scan root: an ignore file outside the repository,
        // the repository's own ignore files and its exclude file.
        write("outer/.ignore", "outer-ignored.org\n!kept-by-ignore.log\n");
        write("outer/repo/.git/info/exclude", "excluded-*.org\n");
        write(
            "outer/repo/.gitignore",
            "*.log\n/build/\nsub/anchored/*.org\n!important.log\n",
        );
        for file in [
            "a.org",
            "b.log",
            "important.log",
            "kept-by-ignore.log",
            "outer-ignored.org",
            "excluded-1.org",
            ".hidden.org",
            ".shown",
            "local-x.org",
            "picture.png",
            "build/x.org",
            "anchored/gone.org",
            "anchored/kept.md",
            "child/local-y.org",
            "child/b2.log",
            "child/b3.log",
            "child/grand/local-z.org",
            "inner/c.log",
            "inner/local-w.org",
            "errors/kid/f.org",
            "__pycache__/x.org",
            ".dot-dir/y.org",
        ] {
            write(&format!("outer/repo/sub/{file}"), "text");
        }
        write("outer/repo/sub/.gitignore", "local-*\n!.shown\n");
        write("outer/repo/sub/child/.ignore", "!local-y.org\n");
        write("outer/repo/sub/child/.gitignore", "!b2.log\n");
        // A nested repository ends the parent repository's Git rules.
        std::fs::create_dir_all(tree.0.join("outer/repo/sub/inner/.git")).unwrap();
        // An unclosed alternate is an ignore-file error the walker reported
        // on every visit below the directory holding it.
        write("outer/repo/sub/errors/.gitignore", "x{y\n");
        std::os::unix::fs::symlink(tree.0.join("outer/repo/sub"), tree.0.join("sub-link")).unwrap();
        let permit = WorkerPermit::for_test();
        for root in [tree.0.join("outer/repo/sub"), tree.0.join("sub-link")] {
            for (hidden, no_ignore) in [(false, false), (true, false), (false, true), (true, true)]
            {
                let policy = Policy { hidden, no_ignore };
                let expected = walker_scan(&root, policy, Limits::default());
                let actual = scan(&root, policy, Limits::default(), &permit).unwrap();
                assert_eq!(paths(&actual), paths(&expected), "{root:?} {policy:?}");
                assert_eq!(
                    actual.unreadable_directories, expected.unreadable_directories,
                    "{root:?} {policy:?}"
                );
                assert!(
                    actual.same_discovery(&expected, &permit).unwrap(),
                    "{root:?} {policy:?}"
                );
            }
            let facts = scan(&root, Policy::default(), Limits::default(), &permit).unwrap();
            let listed = paths(&facts);
            for shown in [
                "a.org",
                "important.log",
                "kept-by-ignore.log",
                ".shown",
                "build/x.org",
                "anchored/kept.md",
                "child/local-y.org",
                "child/b2.log",
                "inner/c.log",
                "inner/local-w.org",
            ] {
                assert!(
                    listed.iter().any(|path| path == shown),
                    "{shown}: {listed:?}"
                );
            }
            for hidden in [
                "b.log",
                "outer-ignored.org",
                "excluded-1.org",
                ".hidden.org",
                "local-x.org",
                "picture.png",
                "anchored/gone.org",
                "child/b3.log",
                "child/grand/local-z.org",
                "__pycache__",
            ] {
                assert!(
                    !listed.iter().any(|path| path == hidden),
                    "{hidden}: {listed:?}"
                );
            }
            assert_eq!(facts.unreadable_directories, 1, "{listed:?}");
        }
    }

    /// Parity on a real checkout: `OV_DIRECTORY_PARITY_ROOT=DIR cargo test
    /// --release walker_parity_on_a_real_tree -- --ignored`.
    #[test]
    #[ignore]
    fn walker_parity_on_a_real_tree() {
        let root = std::path::PathBuf::from(std::env::var_os("OV_DIRECTORY_PARITY_ROOT").unwrap());
        let permit = WorkerPermit::for_test();
        for hidden in [false, true] {
            let policy = Policy {
                hidden,
                no_ignore: false,
            };
            let expected = walker_scan(&root, policy, Limits::default());
            let actual = scan(&root, policy, Limits::default(), &permit).unwrap();
            assert!(actual.same_discovery(&expected, &permit).unwrap());
            println!("{root:?} hidden={hidden}: {} nodes", actual.len());
        }
    }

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
