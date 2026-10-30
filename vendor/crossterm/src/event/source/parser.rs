//! Batch adapter shared with the UI-owned streaming decoder.
pub(crate) type Parser = pere_input::BatchParser<crate::event::InternalEvent>;
