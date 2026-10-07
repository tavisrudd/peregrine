use super::{Children, EntryKind, Facts, Limit, Limits, Node, Policy};
use crate::worker::WorkerPermit;
use ignore::WalkBuilder;
use std::{collections::VecDeque, ffi::OsStr, os::unix::ffi::OsStrExt, path::Path};

pub(super) fn scan(
    root: &Path,
    policy: Policy,
    limits: Limits,
    permit: &WorkerPermit,
) -> Result<Facts, String> {
    permit.check()?;
    if !root.is_dir() {
        return Err("Directory root is unavailable".to_owned());
    }
    let label = crate::input_safety::sanitize_label_owned(
        root.file_name()
            .unwrap_or(root.as_os_str())
            .to_string_lossy()
            .into_owned(),
    );
    if limits.nodes == 0 || label.len() + std::mem::size_of::<Node>() > limits.bytes {
        return Err("Directory limits cannot hold the root".to_owned());
    }
    let mut facts = Facts {
        root: root.to_owned(),
        policy,
        limit: None,
        unreadable_directories: 0,
        nodes: vec![Node {
            parent: None,
            name: 0..0,
            label: 0..label.len(),
            kind: EntryKind::Directory,
            children: 0..0,
            state: Children::Pending,
            depth: 0,
        }],
        names: Vec::new(),
        labels: label,
    };
    let mut queue = VecDeque::from([0]);
    while let Some(parent) = queue.pop_front() {
        permit.check()?;
        if facts.nodes[parent].depth >= limits.depth {
            facts.nodes[parent].state = Children::DepthLimited;
            for entry in queue.drain(..) {
                permit.check()?;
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
            break;
        }
        queue.extend((start..end).filter(|entry| facts.is_dir(*entry)));
    }
    Ok(facts)
}
