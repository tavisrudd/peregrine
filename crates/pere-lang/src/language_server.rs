//! The language servers the language modes name.

use pere_runtime::worker::{ProcessOutput, WorkerPermit};
use pere_syntax::language_server::{Launcher, PROBE_BUDGET};
use std::{path::Path, process::Command};

/// `ra-multiplex`, which shares one rust-analyzer per workspace between
/// clients (an editor's and ours).
pub struct RaMultiplex;

impl Launcher for RaMultiplex {
    fn command(&self) -> Command {
        let mut command = Command::new("ra-multiplex");
        command.arg("client");
        command
    }

    fn serving(&self, root: &Path, permit: &WorkerPermit) -> Result<bool, String> {
        let mut status = Command::new("ra-multiplex");
        status.arg("status");
        let output = ProcessOutput::optional(permit.run(&mut status, PROBE_BUDGET, 1024 * 1024))
            .map_err(|error| error.to_string())?;
        Ok(output.is_some_and(|output| {
            multiplex_paths(&String::from_utf8_lossy(&output.stdout))
                .any(|path| Path::new(path) == root)
        }))
    }
}

/// The workspace paths in `ra-multiplex status` output, one `path: "…"`
/// line per instance.
pub fn multiplex_paths(status: &str) -> impl Iterator<Item = &str> {
    status
        .lines()
        .filter_map(|line| line.trim().strip_prefix("path: \"")?.strip_suffix('"'))
}
