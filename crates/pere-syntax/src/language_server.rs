//! What a mode tells the `xref-lsp` backend about its language server.

use pere_runtime::worker::WorkerPermit;
use std::{path::Path, process::Command, time::Duration};

/// How long a launcher's readiness check may take.
pub const PROBE_BUDGET: Duration = Duration::from_secs(1);

/// `LanguageServer` is the capability key of the language server a mode's buffers ask
/// ([`pere_core::mode::MajorMode::get`]).
impl pere_core::capability::Capability for LanguageServer {
    type Value = Self;
}

/// What a mode tells the backend about its language server.
pub struct LanguageServer {
    /// The LSP `languageId` of the mode's buffers.
    pub language_id: &'static str,
    pub launcher: &'static dyn Launcher,
}

/// How to reach one kind of language server.
pub trait Launcher: Sync {
    /// The client command, speaking LSP on its standard input and output.
    fn command(&self) -> Command;

    /// Whether a server is already warm for `root`, so that attaching costs
    /// no indexing. Capture failures propagate; an unavailable tool or cold
    /// server returns `Ok(false)`.
    fn serving(&self, root: &Path, permit: &WorkerPermit) -> Result<bool, String>;
}
