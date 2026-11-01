//! Physical temporary base for fixtures compared after canonicalization.

pub(crate) fn fixture_temp_root() -> std::path::PathBuf {
    std::env::temp_dir().canonicalize().unwrap()
}
