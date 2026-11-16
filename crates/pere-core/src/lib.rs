//! Peregrine's core interfaces: the values and types that mode packages and
//! the viewer share, below every other workspace crate except the leaves.
//!
//! The crate names no mode, grammar or package (window plan,
//! `decision-modes-outside-core`): packages fill its interfaces, so a new
//! mode or package never edits it. The application's
//! `pere_core_names_no_mode_grammar_or_package` test enforces this over the
//! crate's sources and manifest.
//!
//! - [`capability`]: typed capability records, the keyed list of what a
//!   mode can do that each capability's owner declares.
//! - [`command_effect`]: the effects a command body returns for the viewer
//!   to apply, shared by extension and native commands.
//! - [`command_name`]: qualified name values, their display policy, and
//!   the command references mode keys bind.
//! - [`faces`]: the face table, package face declarations and the active
//!   resolved theme every render and draw path reads.
//! - [`mode`]: the element kinds, the grammar descriptor and the capability
//!   traits whose answers are plain values.
//! - [`rules`]: file type rule patterns, the vocabulary of packages' rules
//!   and the loader.

pub mod capability;
pub mod command_effect;
pub mod command_name;
pub mod faces;
pub mod mode;
pub mod rules;
