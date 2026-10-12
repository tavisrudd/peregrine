//! Immutable selection candidate and exact target contracts.
//! Collection ownership and mutation remain with the window adapter.

use crate::position::SourceHint;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CandidateId {
    pub(crate) producer: &'static str,
    pub(crate) key: Arc<[u8]>,
}

#[derive(Clone, Debug)]
pub(crate) enum Target {
    File(PathBuf),
    Directory(PathBuf),
    Location { path: PathBuf, hint: SourceHint },
}
impl PartialEq for Target {
    fn eq(&self, other: &Self) -> bool {
        if self.path().as_os_str() != other.path().as_os_str() {
            return false;
        }
        match (self, other) {
            (Self::File(_), Self::File(_)) | (Self::Directory(_), Self::Directory(_)) => true,
            (Self::Location { hint, .. }, Self::Location { hint: other, .. }) => hint == other,
            _ => false,
        }
    }
}
impl Eq for Target {}
impl Hash for Target {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // The source stamp participates in equality, while this hash groups
        // proof revisions at the same physical byte. Equal targets always
        // have the same hash, without exposing FileStamp internals.
        self.path().as_os_str().hash(state);
        self.kind().hash(state);
        self.byte().hash(state);
    }
}
impl Target {
    pub(crate) fn path(&self) -> &Path {
        match self {
            Self::File(path) | Self::Directory(path) | Self::Location { path, .. } => path,
        }
    }

    pub(crate) fn kind(&self) -> u8 {
        match self {
            Self::File(_) => 1,
            Self::Directory(_) => 2,
            Self::Location { .. } => 3,
        }
    }

    #[cfg(test)]
    pub(crate) fn file(&self) -> Self {
        Self::File(self.path().to_path_buf())
    }

    pub(crate) fn byte(&self) -> Option<usize> {
        match self {
            Self::File(_) | Self::Directory(_) => None,
            Self::Location { hint, .. } => Some(hint.byte),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Candidate {
    pub(crate) id: CandidateId,
    pub(crate) target: Target,
    pub(crate) label: String,
}
