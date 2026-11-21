//! Shared integration-test helpers. Every test that launches the viewer builds
//! its command here, so the developer's own configuration and state never
//! reach the spawned process.
//!
//! Each test crate includes this module and uses only part of it, so unused
//! items are expected.
#![allow(dead_code)]

use std::path::Path;
use std::process::Command;

/// Private config, state and cache directories for the viewer runs of one test.
///
/// The directories are removed when the sandbox is dropped. Keep the sandbox
/// alive until every command built from it has finished running.
pub struct Sandbox {
    dir: tempfile::TempDir,
}

impl Sandbox {
    pub fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    /// Point `command`'s config, state and cache directories at this sandbox,
    /// and hide the developer's bat theme settings, which the viewer reads
    /// (an empty `BAT_OPTS` replaces bat's config files). The parent
    /// environment's values for those variables are overridden; other
    /// variables, including `HOME`, are left as the test set them.
    pub fn isolate<'a>(&self, command: &'a mut Command) -> &'a mut Command {
        let root: &Path = self.dir.path();
        command
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("BAT_OPTS", "")
            .env_remove("BAT_THEME")
            .env_remove("BAT_THEME_DARK")
            .env_remove("BAT_THEME_LIGHT")
    }

    /// A viewer command already isolated in this sandbox.
    pub fn viewer(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pere"));
        self.isolate(&mut command);
        command
    }
}
