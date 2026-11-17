//! Peregrine's shared source-language engines: the capabilities and stock
//! values that language modes fill, written once and naming no language,
//! and the two ancestor modes every file mode derives from.
//!
//! It sits above `pere-core` and `pere-runtime` and below the language mode
//! crates and the application, so a language mode can name its parent and
//! fill these capabilities without depending on the viewer.
//!
//! - [`definition_rules`]: dumb-jump's reference contexts and line syntax.
//! - [`highlight`]: how the source view highlights a mode's text.
//! - [`language_server`]: how the `xref-lsp` backend reaches a server.
//! - [`line_index`]: line numbers of byte offsets in one snapshot.
//! - [`locals`]: what the `xref-locals` resolver needs from a language.
//! - [`outline`]: the symbol outline capability and its stock outlines.
//! - [`prog`]: `fundamental-mode`, `text-mode`, `prog-mode` and their
//!   package.
//! - [`tags`]: declarations from a mode's tags query.
//! - [`ts_highlight`]: the runtime of generated highlight matchers.

pub mod definition_rules;
pub mod highlight;
pub mod language_server;
pub mod line_index;
pub mod locals;
pub mod outline;
pub mod prog;
pub mod tags;
pub mod ts_highlight;
