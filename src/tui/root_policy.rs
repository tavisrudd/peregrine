use std::path::{Path, PathBuf};

/// The stable filesystem endpoints used by directory and file navigation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RootPolicy {
    pub(crate) invocation_directory: PathBuf,
    pub(crate) project_root: Option<PathBuf>,
}

impl RootPolicy {
    /// Resolve navigation metadata before frontend defaults and local discovery.
    /// The injected discovery keeps synchronous picker construction and worker
    /// directory opening on the same precedence path.
    pub(crate) fn resolve<E>(
        current: &Path,
        navigation: Option<&crate::resource::NavigationContext>,
        discover_project: impl FnOnce(&Path) -> Result<Option<PathBuf>, E>,
    ) -> Result<Self, E> {
        if let Some(context) = navigation {
            return Ok(Self {
                invocation_directory: context.directory.clone(),
                project_root: context.project_root.clone(),
            });
        }

        let frontend_project = crate::frontend::root(current);
        let project_root = match frontend_project {
            Some(root) => Some(root),
            None => discover_project(current)?,
        };
        let invocation_directory = crate::frontend::directory(current)
            .or_else(|| current.parent().map(Path::to_owned))
            .unwrap_or_else(|| PathBuf::from("."));
        Ok(Self {
            invocation_directory,
            project_root,
        })
    }

    pub(crate) fn initial_root(&self) -> &Path {
        self.project_root
            .as_deref()
            .unwrap_or(&self.invocation_directory)
    }

    /// Directory zoom return is distinct from ordinary endpoint toggling.
    pub(crate) fn entry_toggle_target(
        &self,
        current: &Path,
        zoomed: bool,
    ) -> Result<&Path, &'static str> {
        if zoomed {
            self.project_root
                .as_deref()
                .ok_or("No project root above this directory")
        } else {
            self.toggle_target(current)
        }
    }

    pub(crate) fn toggle_target(&self, current: &Path) -> Result<&Path, &'static str> {
        let project = self
            .project_root
            .as_deref()
            .ok_or("No project root above this directory")?;
        if project == self.invocation_directory {
            return Err("The project root is this directory");
        }
        if current == self.invocation_directory {
            Ok(project)
        } else {
            Ok(&self.invocation_directory)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn metadata_is_authoritative_and_skips_discovery() {
        let called = Cell::new(false);
        let context = crate::resource::NavigationContext {
            directory: PathBuf::from("/invocation"),
            project_root: Some(PathBuf::from("/project")),
        };
        let policy = RootPolicy::resolve(Path::new("/ignored/file.org"), Some(&context), |_| {
            called.set(true);
            Ok::<_, ()>(None)
        })
        .unwrap();
        assert!(!called.get());
        assert_eq!(policy.invocation_directory, Path::new("/invocation"));
        assert_eq!(policy.project_root.as_deref(), Some(Path::new("/project")));
    }

    #[test]
    fn directory_only_metadata_does_not_infer_a_project() {
        let context = crate::resource::NavigationContext {
            directory: PathBuf::from("/invocation"),
            project_root: None,
        };
        let policy = RootPolicy::resolve(
            Path::new("/project/file.org"),
            Some(&context),
            |_| -> Result<Option<PathBuf>, ()> {
                panic!("directory-only metadata forbids project discovery")
            },
        )
        .unwrap();
        assert_eq!(policy.initial_root(), Path::new("/invocation"));
        assert_eq!(policy.project_root, None);
    }

    #[test]
    fn remembered_endpoint_lookup_allocates_nothing() {
        let policy = RootPolicy {
            invocation_directory: PathBuf::from("/project/nested"),
            project_root: Some(PathBuf::from("/project")),
        };
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            assert_eq!(policy.initial_root(), Path::new("/project"));
            assert_eq!(
                policy.toggle_target(Path::new("/project")),
                Ok(Path::new("/project/nested"))
            );
            assert_eq!(
                policy.toggle_target(Path::new("/project/nested")),
                Ok(Path::new("/project"))
            );
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn local_and_frontend_paths_share_endpoint_resolution() {
        let called = Cell::new(false);
        let policy = RootPolicy::resolve(Path::new("/project/src/file.rs"), None, |path| {
            called.set(true);
            assert_eq!(path, Path::new("/project/src/file.rs"));
            Ok::<_, ()>(Some(PathBuf::from("/project")))
        })
        .unwrap();
        assert!(called.get());
        assert_eq!(policy.invocation_directory, Path::new("/project/src"));
        assert_eq!(policy.project_root.as_deref(), Some(Path::new("/project")));

        let frontend = crate::frontend::virtual_path("cards:waiting/item.org").unwrap();
        let policy = RootPolicy::resolve(&frontend, None, |_| -> Result<Option<PathBuf>, ()> {
            panic!("virtual frontend paths do not need disk discovery")
        })
        .unwrap();
        assert_eq!(
            policy.invocation_directory,
            crate::frontend::virtual_path("cards:waiting/").unwrap()
        );
        assert_eq!(
            policy.project_root.as_deref(),
            Some(crate::frontend::virtual_path("cards:").unwrap().as_path())
        );
    }

    #[test]
    fn equal_or_missing_project_endpoints_cannot_toggle() {
        let equal = RootPolicy {
            invocation_directory: PathBuf::from("/project"),
            project_root: Some(PathBuf::from("/project")),
        };
        assert_eq!(
            equal.toggle_target(Path::new("/project")),
            Err("The project root is this directory")
        );
        let absent = RootPolicy {
            invocation_directory: PathBuf::from("/here"),
            project_root: None,
        };
        assert_eq!(
            absent.toggle_target(Path::new("/here")),
            Err("No project root above this directory")
        );
    }

    #[test]
    fn directory_zoom_returns_to_project_even_when_endpoints_are_equal() {
        for invocation in ["/project", "/project/nested"] {
            let policy = RootPolicy {
                invocation_directory: invocation.into(),
                project_root: Some("/project".into()),
            };
            assert_eq!(
                policy.entry_toggle_target(Path::new("/project/nested/deep"), true),
                Ok(Path::new("/project")),
            );
            assert_eq!(
                policy.entry_toggle_target(Path::new("/project/nested/deep"), false),
                policy.toggle_target(Path::new("/project/nested/deep")),
            );
        }
        let policy = RootPolicy {
            invocation_directory: "/without-project".into(),
            project_root: None,
        };
        assert_eq!(
            policy.entry_toggle_target(Path::new("/without-project/child"), true),
            Err("No project root above this directory"),
        );
    }

    #[test]
    fn no_project_falls_back_to_invocation_without_a_toggle_endpoint() {
        let policy =
            RootPolicy::resolve(Path::new("/work/tree/file.rs"), None, |_| Ok::<_, ()>(None))
                .unwrap();
        assert_eq!(policy.initial_root(), Path::new("/work/tree"));
        assert_eq!(policy.project_root, None);
        assert_eq!(
            policy.toggle_target(policy.initial_root()),
            Err("No project root above this directory")
        );
    }
}
