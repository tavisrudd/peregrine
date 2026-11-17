//! The sample mode family, [`SAMPLE`]: a major mode with a file rule and a
//! command, and a minor mode that owns a command bound to a key. It uses
//! only the public package interfaces of `pere-core` and the text mode of
//! `pere-syntax`, in its own `sample` namespace. The application's tests
//! append it to the application's catalog to show that a mode family needs
//! no edit to the core, the viewer library or another package; no production
//! crate depends on it.

use pere_core::command_effect::{CommandInput, NativeAnswer, NativeCommand};
use pere_core::command_name::{CommandRef, Name, Namespace};
use pere_core::mode::package::{ModePackage, Rules};
use pere_core::mode::{MajorMode, MinorMode};
use pere_core::rules::Pattern;
use pere_syntax::prog::TEXT_MODE;

/// The family's namespace; commands and modes are named `sample/sample-...`.
pub const NAMESPACE: Namespace = Namespace::new(&["sample"]);

/// The extension the major mode's file rule claims.
pub const EXTENSION: &str = "sample";

/// What the major mode's command says when it runs.
pub const GREETING: &str = "Hello from the sample mode";

/// What the minor mode's command says when it runs.
pub const STAMP: &str = "Stamped by the sample minor mode";

/// The major mode: prose text with the sample command.
pub static SAMPLE_MODE: MajorMode = MajorMode {
    name: Name::new(NAMESPACE, "sample-mode"),
    label: "Sample",
    doc: Some("Text of the sample family, with a greeting command"),
    parent: Some(&TEXT_MODE),
    commands: &[Name::new(NAMESPACE, "sample-greet")],
    ..MajorMode::BASE
};

/// The minor mode: with a doc it is a command that switches it on and off in
/// one window; its key runs the command it owns while it is on.
pub static SAMPLE_MARKS_MODE: MinorMode = MinorMode {
    name: Name::new(NAMESPACE, "sample-marks-mode"),
    doc: Some("Bind a stamping command to a key in this window"),
    keys: &[(
        "C-c s",
        CommandRef::new(Name::new(NAMESPACE, "sample-marks-stamp")),
    )],
    ..MinorMode::BASE
};

fn greet(_: &CommandInput<'_>, effects: &mut NativeAnswer) {
    effects.message(GREETING, 0);
}

fn stamp(_: &CommandInput<'_>, effects: &mut NativeAnswer) {
    effects.message(STAMP, 0);
}

static COMMANDS: [NativeCommand; 2] = [
    NativeCommand {
        namespace: &["sample"],
        local: "sample-greet",
        owner: None,
        doc: "Greet from the sample mode.",
        requires: &[],
        waits_for_edits: false,
        body: greet,
    },
    NativeCommand {
        namespace: &["sample"],
        local: "stamp",
        owner: Some(&SAMPLE_MARKS_MODE),
        doc: "Stamp from the sample minor mode.",
        requires: &[],
        waits_for_edits: false,
        body: stamp,
    },
];

/// The sample package, for appending to an application's package list.
pub static SAMPLE: ModePackage = ModePackage {
    name: "test/sample",
    modes: &[&SAMPLE_MODE],
    minor_modes: &[&SAMPLE_MARKS_MODE],
    rules: Rules {
        extensions: &[(Pattern::Extension(EXTENSION), &SAMPLE_MODE)],
        ..Rules::NONE
    },
    commands: &COMMANDS,
    ..ModePackage::EMPTY
};
