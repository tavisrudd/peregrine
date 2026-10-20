//! Ordered immutable directory facts for generated entry providers.
//! Providers supply ranked paths; the shared tree owns grouping and presentation.
use super::{EntryProjection, EntryRow};
use crate::search_pattern::{Orderless, QueryOptions};
use crate::tui::{faces, label::compact_path_label, outline_tree::TreeGutter};
use crate::worker::WorkerPermit;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(crate) struct PathTree {
    nodes: Vec<Node>,
    ranked: Vec<usize>,
}
struct Node {
    path: PathBuf,
    label: String,
    parent: Option<usize>,
    depth: usize,
    children: Vec<usize>,
    project: bool,
    project_ancestor: Option<usize>,
}
impl PathTree {
    /// Called on the provider's loading worker. Raw lookup spellings are keys:
    /// symlinks and `..` must never be canonicalized into another destination.
    pub(crate) fn from_paths(
        paths: impl IntoIterator<Item = PathBuf>,
        permit: &WorkerPermit,
    ) -> Result<Self, String> {
        let mut tree = Self::default();
        let mut index = HashMap::<OsString, usize>::new();
        let mut missing = Vec::new();
        for path in paths {
            permit.check()?;
            missing.clear();
            let mut current = Some(path.as_path());
            while let Some(path) = current {
                permit.check()?;
                if index.contains_key(path.as_os_str()) {
                    break;
                }
                missing.push(path.to_owned());
                current = path.parent();
            }
            let mut parent = current.and_then(|path| index.get(path.as_os_str()).copied());
            for path in missing.drain(..).rev() {
                permit.check()?;
                let project = path.join(".git").metadata().is_ok();
                let id = tree.nodes.len();
                let depth = parent.map_or(0, |parent| tree.nodes[parent].depth + 1);
                let project_ancestor = if project {
                    Some(id)
                } else {
                    parent.and_then(|parent| tree.nodes[parent].project_ancestor)
                };
                let label = crate::paths::display_home_path(&path);
                index.insert(path.as_os_str().to_owned(), id);
                tree.nodes.push(Node {
                    path,
                    label,
                    parent,
                    depth,
                    children: Vec::new(),
                    project,
                    project_ancestor,
                });
                if let Some(parent) = parent {
                    tree.nodes[parent].children.push(id);
                }
                parent = Some(id);
            }
            if let Some(id) = parent {
                tree.ranked.push(id);
            }
        }
        Ok(tree)
    }
    fn common_ancestor(&self, mut left: usize, mut right: usize) -> Option<usize> {
        // Compare tree identity rather than Path::starts_with: that operation
        // normalizes `.` and can conflate distinct raw zoxide destinations.
        while left != right {
            if self.nodes[left].depth >= self.nodes[right].depth {
                left = self.nodes[left].parent?;
            } else {
                right = self.nodes[right].parent?;
            }
        }
        Some(left)
    }
    pub(crate) fn project(
        &self,
        query: &str,
        scope: Option<&Path>,
        projects_only: bool,
        geometry: (usize, usize),
        selected: Option<&Path>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        let (budget, columns) = geometry;
        let matcher = Orderless::with_options(query, QueryOptions::PATH);
        if !matcher.errors().is_empty() {
            return Err(matcher.errors().join("; "));
        }
        let scope_id = scope.and_then(|scope| {
            self.nodes
                .iter()
                .position(|node| node.path.as_os_str() == scope.as_os_str())
        });
        let mut matches = vec![false; self.nodes.len()];
        let mut retained = vec![false; self.nodes.len()];
        let mut targets = Vec::new();
        // Project roots may be ancestors absent from the zoxide database. Visit
        // each once in the order of its first ranked descendant.
        for &ranked in &self.ranked {
            permit.check()?;
            let id = if projects_only {
                let Some(project) = self.nodes[ranked].project_ancestor else {
                    continue;
                };
                project
            } else {
                ranked
            };
            let node = &self.nodes[id];
            if matches[id]
                || (scope.is_some()
                    && scope_id.is_none_or(|scope| self.common_ancestor(scope, id) != Some(scope)))
            {
                continue;
            }
            if !matcher.matches(&node.label)
                && !matcher.matches(node.path.to_string_lossy().as_ref())
            {
                continue;
            }
            matches[id] = true;
            targets.push(id);
            let mut ancestor = Some(id);
            while let Some(id) = ancestor {
                if retained[id] {
                    break;
                }
                retained[id] = true;
                ancestor = self.nodes[id].parent;
            }
        }
        let mut root = targets.first().copied();
        for &target in &targets {
            permit.check()?;
            root = root.and_then(|common| self.common_ancestor(common, target));
        }
        let common = root;
        // A narrowed root remains present even if it is not a ranked result.
        if !targets.is_empty() && scope.is_some() {
            root = scope_id;
        }
        let mut rows = Vec::new();
        let mut stack = Vec::new();
        if let Some(root) = root {
            stack.push((root, 0, Vec::<bool>::new()));
        }
        while let Some((id, depth, chain)) = stack.pop() {
            permit.check()?;
            let node = &self.nodes[id];
            let mut prefix = String::new();
            crate::directory::directory_prefix(
                &mut prefix,
                chain.iter().take(chain.len().saturating_sub(1)).copied(),
                chain.last().copied(),
            );
            // Keep a label visible in very narrow windows and deeply nested trees.
            let prefix = if columns <= 4 {
                String::new()
            } else {
                compact_path_label(&prefix, columns - 4).into_owned()
            };
            let label = if depth == 0 {
                node.label.clone()
            } else {
                node.path
                    .components()
                    .next_back()
                    .map(|component| component.as_os_str())
                    .map(|name| ov_text::sanitize_label_owned(name.to_string_lossy().into_owned()))
                    .unwrap_or_else(|| node.label.clone())
            };
            let label = format!("{}/", label.trim_end_matches('/'));
            let label_columns = columns.saturating_sub(crate::render::visible_width(&prefix));
            let fitted = if label_columns == 0 {
                String::new()
            } else {
                compact_path_label(&label, label_columns).into_owned()
            };
            let offset = prefix.chars().count();
            let highlights = matcher
                .ranges(&fitted)
                .into_iter()
                .map(|(a, b)| (a + offset, b + offset))
                .collect();
            let face = if node.project {
                faces::PATH_TREE_PROJECT
            } else if node.project_ancestor.is_some() {
                faces::PATH_TREE_DIRECTORY
            } else {
                faces::PATH_TREE_ANCESTOR
            };
            let mut styled = format!("{}{prefix}\x1b[0m{}", faces::PATH_TREE_CONNECTOR, face);
            // A compact root can include its project component. Color only that
            // component, leaving the path inside the project in normal text.
            if depth == 0 && !node.project {
                if let Some(project) = node.project_ancestor {
                    let project = &self.nodes[project];
                    let basename = project
                        .path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy();
                    let end = project.label.chars().count();
                    let start = end.saturating_sub(basename.chars().count());
                    let skipped = label.chars().count().saturating_sub(fitted.chars().count());
                    let mut active = face;
                    for (column, ch) in fitted.chars().enumerate() {
                        let original = column + skipped;
                        let wanted = if (start..end).contains(&original) {
                            faces::PATH_TREE_PROJECT
                        } else {
                            face
                        };
                        if wanted != active {
                            styled.push_str(wanted.ansi);
                            active = wanted;
                        }
                        styled.push(ch);
                    }
                } else {
                    styled.push_str(&fitted);
                }
            } else {
                styled.push_str(&fitted);
            }
            styled.push_str("\x1b[0m");
            rows.push(EntryRow {
                candidate: None,
                text: styled,
                highlights,
                level: depth,
                matched: matches[id],
                target: (!projects_only || matches[id]).then(|| (node.path.clone(), true)),
                location: None,
                gutter: TreeGutter::default(),
            });
            let children: Vec<_> = node
                .children
                .iter()
                .copied()
                .filter(|&id| retained[id])
                .collect();
            for (position, &child) in children.iter().enumerate().rev() {
                let mut next_chain = chain.clone();
                next_chain.push(position + 1 < children.len());
                stack.push((child, depth + 1, next_chain));
            }
        }
        let selected = selected
            .filter(|selected| {
                rows.iter().any(|row| {
                    row.target
                        .as_ref()
                        .is_some_and(|(path, _)| path.as_os_str() == selected.as_os_str())
                })
            })
            .map(Path::to_owned)
            .or_else(|| {
                common
                    .filter(|&id| {
                        self.nodes[id].parent.is_some() && (!projects_only || matches[id])
                    })
                    .or_else(|| targets.first().copied())
                    .map(|id| self.nodes[id].path.clone())
            });
        Ok(EntryProjection {
            keyboard_start_row: 0,
            match_face: crate::tui::faces::SEARCH_MATCH,
            matched: targets.len(),
            overflow: rows.len() > budget,
            rows,
            partial: false,
            selected,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tree(paths: &[&str]) -> PathTree {
        PathTree::from_paths(paths.iter().map(PathBuf::from), &WorkerPermit::for_test()).unwrap()
    }
    fn paths(projection: &EntryProjection) -> Vec<&Path> {
        projection
            .rows
            .iter()
            .filter_map(|row| row.target.as_ref().map(|(path, _)| path.as_path()))
            .collect()
    }
    #[test]
    fn shared_branches_keep_first_occurrence_order_and_common_focus() {
        let tree = tree(&["/src/b/one", "/src/a/two", "/src/b/three"]);
        let view = tree
            .project(
                "src",
                None,
                false,
                (30, 54),
                None,
                &WorkerPermit::for_test(),
            )
            .unwrap();
        assert_eq!(
            paths(&view),
            [
                "/src",
                "/src/b",
                "/src/b/one",
                "/src/b/three",
                "/src/a",
                "/src/a/two"
            ]
            .map(Path::new)
        );
        assert_eq!(view.selected.as_deref(), Some(Path::new("/src")));
        assert_eq!(view.matched, 3);
        let text: Vec<_> = view
            .rows
            .iter()
            .map(|row| ov_text::strip_ansi(&row.text))
            .collect();
        assert_eq!(text[0], " /src/");
        assert_eq!(text[3], " │  └─ three/");
    }
    #[test]
    fn scoped_queries_do_not_leak_siblings_and_keep_scope_context() {
        let tree = tree(&["/src/b/one", "/src/a/two", "/src/b/three"]);
        let permit = WorkerPermit::for_test();
        let view = tree
            .project(
                "three",
                Some(Path::new("/src/b")),
                false,
                (30, 54),
                None,
                &permit,
            )
            .unwrap();
        assert_eq!(paths(&view), ["/src/b", "/src/b/three"].map(Path::new));
        assert_eq!(view.selected.as_deref(), Some(Path::new("/src/b/three")));
        let empty = tree
            .project(
                "two",
                Some(Path::new("/src/b")),
                false,
                (30, 54),
                None,
                &permit,
            )
            .unwrap();
        assert!(empty.rows.is_empty() && empty.selected.is_none());
    }
    #[test]
    fn scoped_queries_keep_raw_path_branches_distinct() {
        let tree = tree(&["/src/./same/inside", "/src/same/outside"]);
        let permit = WorkerPermit::for_test();
        let view = tree
            .project(
                "outside",
                Some(Path::new("/src/./same")),
                false,
                (30, 54),
                None,
                &permit,
            )
            .unwrap();
        assert_eq!(view.matched, 0);
        assert!(view.rows.is_empty() && view.selected.is_none());
        let inside = tree
            .project(
                "",
                Some(Path::new("/src/./same")),
                false,
                (30, 54),
                None,
                &permit,
            )
            .unwrap();
        assert_eq!(inside.matched, 1);
        assert_eq!(
            paths(&inside),
            ["/src/./same", "/src/./same/inside"].map(Path::new)
        );
    }
    #[test]
    fn projects_only_matches_project_roots_and_retains_context_without_targets() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[
            ("src/b/.git", b"gitdir: elsewhere"),
            ("src/a/.git/config", b""),
            ("src/plain/file", b""),
        ]);
        let root = fixture.path();
        let paths = [
            root.join("src/b/deep"),
            root.join("src/plain"),
            root.join("src/a/deep"),
        ];
        let permit = WorkerPermit::for_test();
        let tree = PathTree::from_paths(paths, &permit).unwrap();
        let view = tree
            .project("src", None, true, (30, 54), None, &permit)
            .unwrap();
        assert_eq!(
            self::paths(&view),
            [root.join("src/b"), root.join("src/a")]
                .iter()
                .map(PathBuf::as_path)
                .collect::<Vec<_>>()
        );
        assert_eq!(view.rows.len(), 3);
        assert!(view.rows[0].target.is_none());
        let empty = tree
            .project("deep", None, true, (30, 54), None, &permit)
            .unwrap();
        assert!(
            empty.rows.is_empty(),
            "project queries match roots rather than their children"
        );
    }
    #[test]
    fn prepared_selection_preserves_distinct_raw_path_spellings() {
        let facts = tree(&["/src/./same", "/src/same"]);
        let view = facts
            .project(
                "same",
                None,
                false,
                (30, 54),
                Some(Path::new("/src/same")),
                &WorkerPermit::for_test(),
            )
            .unwrap();
        let prepared = super::super::Prepared::new(0, view);
        let row = &prepared.projection.rows[prepared.selectable[prepared.selected]];
        assert_eq!(
            row.target.as_ref().unwrap().0.as_os_str(),
            Path::new("/src/same").as_os_str()
        );
    }

    #[test]
    fn prepared_path_tree_drawing_allocates_nothing() {
        use crate::tui::outline_tree::{OutlineTree, TreeDrawing, TreeSelection, TreeViewport};
        let facts = tree(&["/src/b/one", "/src/a/two", "/src/b/three"]);
        for width in [54, 100] {
            let projection = facts
                .project(
                    "src",
                    None,
                    false,
                    (30, width),
                    None,
                    &WorkerPermit::for_test(),
                )
                .unwrap();
            let tree = OutlineTree::new(projection.rows.len());
            let mut canvas = crate::tui::canvas::Canvas::new(width, 30);
            let mut draw = || {
                tree.draw_with_selection(
                    &projection,
                    &mut canvas,
                    TreeViewport {
                        body_start: 0,
                        height: 30,
                        width,
                    },
                    None,
                    TreeDrawing {
                        focused: true,
                        active: true,
                        selection: TreeSelection::Marker,
                    },
                )
            };
            draw();
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..128 {
                    draw();
                }
            });
            assert_eq!(allocations, 0);
        }
    }

    #[test]
    fn narrow_unicode_rows_preserve_destinations_and_visible_match_spans() {
        let tree = tree(&["/src/界/very-long/target", "/src/界/very-long/other"]);
        for width in [0, 1, 4, 12, 54] {
            let view = tree
                .project(
                    "target",
                    None,
                    false,
                    (30, width),
                    None,
                    &WorkerPermit::for_test(),
                )
                .unwrap();
            for row in &view.rows {
                let text = ov_text::strip_ansi(&row.text);
                assert!(
                    crate::render::visible_width(&text) <= width,
                    "{width}: {text}"
                );
                assert!(row
                    .highlights
                    .iter()
                    .all(|&(a, b)| a < b && b <= text.chars().count()));
            }
            assert_eq!(
                view.selected.as_deref(),
                Some(Path::new("/src/界/very-long/target"))
            );
        }
    }
}
