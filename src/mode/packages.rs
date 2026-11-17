//! The application's mode packages. The `pere` binary lists them in load
//! order (`crates/pere-bin/src/application_packages.rs`), like the package list of an Emacs
//! init file, and passes the catalog it builds to `peregrine::run`; the
//! library never lists them itself. The packages move with their mode
//! families.

use super::*;
use pere_core::mode::package::{ModePackage, Roles, Rules};

pere_core::package_faces! {
    /// The Org package's faces: its modes' icons in the mode line and their
    /// entries in a directory-mode listing, which inherit the icons' faces.
    pub(crate) org_faces;
    /// The Org mode icon in the mode line.
    MODELINE_ICON_ORG "mode-line-icon-org" = own(fg(197, 123, 219));
    /// The Markdown mode icon in the mode line.
    MODELINE_ICON_MARKDOWN "mode-line-icon-markdown" = own(fg(221, 221, 221));
    /// Org files in a directory-mode listing.
    DIRECTORY_ENTRY_ORG "directory-entry-org" = inherits(Index::MODELINE_ICON_ORG, SAME);
    /// Markdown files in a directory-mode listing.
    DIRECTORY_ENTRY_MARKDOWN "directory-entry-markdown" = inherits(Index::MODELINE_ICON_MARKDOWN, SAME);
}

pere_core::package_faces! {
    /// The directory package's faces.
    pub(crate) directory_faces;
    /// Directories in a directory-mode listing.
    DIRECTORY_ENTRY_DIRECTORY "directory-entry-directory" = inherits_core(
        crate::faces::LINK,
        FaceAttributes {
            attrs_mask: Face::UNDERLINE,
            ..SAME
        },
    );
}

/// The Org package: the outline, Org and Markdown modes.
pub static ORG: ModePackage = ModePackage {
    name: "core/org",
    modes: &[&OUTLINE_MODE, &ORG_MODE, &MARKDOWN_MODE],
    rules: Rules {
        extensions: &[
            (Pattern::Extension("org"), &ORG_MODE),
            (Pattern::Extension("org_archive"), &ORG_MODE),
            (Pattern::Extension("md"), &MARKDOWN_MODE),
            (Pattern::Extension("markdown"), &MARKDOWN_MODE),
        ],
        ..Rules::NONE
    },
    mime_types: &[
        ("text/x-org", &ORG_MODE),
        ("text/org", &ORG_MODE),
        ("application/x-org", &ORG_MODE),
        ("text/markdown", &MARKDOWN_MODE),
        ("text/x-markdown", &MARKDOWN_MODE),
    ],
    faces: &org_faces::FACES,
    minor_modes: &[&super::survey::SURVEY_MODE],
    commands: &super::survey::COMMANDS,
    ..ModePackage::EMPTY
};

/// The directory package: the directory listing and the files launcher.
pub static DIRECTORY: ModePackage = ModePackage {
    name: "core/directory",
    modes: &[&FILES_MODE, &DIRECTORY_MODE],
    rules: Rules {
        names: &[
            (Pattern::Name(LAUNCHER_NAME), &FILES_MODE),
            (Pattern::Name("*directory*.org"), &DIRECTORY_MODE),
        ],
        ..Rules::NONE
    },
    global_bindings: &[
        ("x f", core("directory-mode")),
        ("C-x C-f", core("directory-mode")),
        ("x d", core("directory-mode")),
    ],
    roles: Roles {
        launcher: Some(&DIRECTORY_MODE),
        directory: Some(&DIRECTORY_MODE),
        ..Roles::NONE
    },
    faces: &directory_faces::FACES,
    ..ModePackage::EMPTY
};

/// The viewer's package: `special-mode`, the commit buffer and the buffers
/// the viewer's session data generates.
pub static VIEWER: ModePackage = ModePackage {
    name: "core/viewer",
    modes: &[
        &SPECIAL_MODE,
        &GIT_SHOW_MODE,
        &LOG_MODE,
        &HELP_MODE,
        &SELECTIONS_MODE,
        &INTERACTION_STATS_MODE,
        &INSPECTION_MODE,
    ],
    rules: Rules {
        virtual_paths: &[
            (Pattern::Commit, &GIT_SHOW_MODE),
            (Pattern::Path(LOG_PATH), &LOG_MODE),
            (Pattern::Path(HELP_PATH), &HELP_MODE),
            (Pattern::Path(SELECTIONS_PATH), &SELECTIONS_MODE),
            (
                Pattern::Path(INTERACTION_STATS_PATH),
                &INTERACTION_STATS_MODE,
            ),
        ],
        ..Rules::NONE
    },
    roles: Roles {
        inspection: Some(&INSPECTION_MODE),
        ..Roles::NONE
    },
    ..ModePackage::EMPTY
};

/// A generated buffer used only by the shared test catalog.
#[cfg(test)]
pub static TEST_TALLY: ModePackage = ModePackage {
    name: "test/tally",
    modes: &[&TALLY_MODE],
    rules: Rules {
        virtual_paths: &[(Pattern::Path(TALLY_PATH), &TALLY_MODE)],
        ..Rules::NONE
    },
    commands: &TALLY_COMMANDS,
    ..ModePackage::EMPTY
};

/// Native commands of the test package, which no mode names: they register
/// without changing any mode's listing.
#[cfg(test)]
static TALLY_COMMANDS: [pere_core::command_effect::NativeCommand; 3] = {
    use pere_core::command_effect::{CommandInput, NativeAnswer, NativeCommand};
    fn next_line(input: &CommandInput<'_>, effects: &mut NativeAnswer) {
        match input.text[input.byte..].find('\n') {
            Some(end) if input.byte + end + 1 < input.text.len() => {
                effects.move_point(input.byte + end + 1, false, false)
            }
            _ => effects.message("No next line", 0),
        }
    }
    fn past_end(input: &CommandInput<'_>, effects: &mut NativeAnswer) {
        effects.move_point(input.text.len() + 1, false, false);
    }
    fn nothing(_: &CommandInput<'_>, _: &mut NativeAnswer) {}
    const fn command(
        local: &'static str,
        body: pere_core::command_effect::NativeBody,
    ) -> NativeCommand {
        NativeCommand {
            namespace: &["core"],
            local,
            owner: None,
            doc: "A test package's native command.",
            requires: &[],
            waits_for_edits: false,
            body,
        }
    }
    [
        command("tally-next-line", next_line),
        command("tally-past-end", past_end),
        command("tally-nothing", nothing),
    ]
};
