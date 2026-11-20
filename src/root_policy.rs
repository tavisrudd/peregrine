use crate::frontend;
use crate::resource::NavigationContext;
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
        navigation: Option<&NavigationContext>,
        discover_project: impl FnOnce(&Path) -> Result<Option<PathBuf>, E>,
    ) -> Result<Self, E> {
        if let Some(context) = navigation {
            return Ok(Self {
                invocation_directory: context.directory.clone(),
                project_root: context.project_root.clone(),
            });
        }

        let frontend_project = frontend::root(current);
        let project_root = match frontend_project {
            Some(root) => Some(root),
            None => discover_project(current)?,
        };
        let invocation_directory = frontend::directory(current)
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
#[path = "tui/root_policy/tests.rs"]
mod tests;
