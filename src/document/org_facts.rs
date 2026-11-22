//! Org facts attached to a canonical preparation.
use crate::document::structure::SourceFacts;
use crate::render::TodoKeywords;
use crate::render::conversion::Facts;
use std::sync::{Arc, OnceLock};

#[derive(Default)]
pub(super) struct OrgPreparedFacts {
    pub(super) conversion: OnceLock<Arc<Facts>>,
    pub(super) structure: OnceLock<Arc<SourceFacts>>,
    pub(super) todo: OnceLock<Arc<TodoKeywords>>,
}
