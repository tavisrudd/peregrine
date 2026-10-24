//! `*help*`: every key binding, generated from the session's keymap as
//! Emacs's `describe-bindings` lists a buffer's keys. The text is Org made
//! through [`OrgNode`]: first the keys of the buffer help was opened from
//! (its major mode and the modes that mode derives from), then one heading
//! per area with a table of the keys every buffer has and the keys of the
//! pickers and the minibuffer. Each row names the command and gives its doc
//! string ([`Command::doc`]). The buffer is shown by the shared window code
//! like any Org buffer; nothing here draws.

use super::keymap::{key_order, Command, Keymap, Mode, Scope};
use crate::command_name::{Name, NameDisplay};
use crate::document::Projection;
use crate::mode::{Generator, MajorMode, SessionData, Special};
use crate::org_node::{write_document, OrgBlock, OrgInline, OrgNode, OrgText, Spacing};
use std::path::{Path, PathBuf};

/// The `*help*` buffer's special capability: its text is generated from
/// the session's key bindings.
pub(crate) struct HelpBuffer;

impl Special for HelpBuffer {
    fn buffer_name(&self, _path: &Path) -> Option<String> {
        Some("*help*".to_owned())
    }

    fn generator(&self) -> Option<&dyn Generator> {
        Some(self)
    }
}

impl Generator for HelpBuffer {
    /// The bindings are fixed for the session, so the text never goes
    /// stale while shown: it is made when the buffer is shown from another
    /// buffer, for that buffer's mode.
    fn version(&self, _session: &SessionData) -> u64 {
        0
    }

    fn generate(&self, session: &SessionData) -> Projection<'static> {
        help_source(session.keymap, session.mode)
    }
}

/// One heading of `*help*`: a group of related commands.
struct Area {
    title: &'static str,
    intro: &'static str,
    commands: &'static [Command],
    /// A minor mode whose commands the area lists besides `commands`.
    mode: Option<Mode>,
}

impl Area {
    /// The commands the area lists, in order.
    fn listed(&self) -> Vec<Command> {
        let of_mode = self.mode.into_iter().flat_map(Mode::commands);
        self.commands.iter().copied().chain(of_mode).collect()
    }
}

/// The areas in the order `*help*` lists them. A bound command that no
/// area names is listed under the last one, so none is left out.
const AREAS: &[Area] = &[
    Area {
        title: "Pending key choices",
        intro: "The frame shows effective continuations while a key prefix is pending. A real pending binding or global override takes precedence over these controls.",
        commands: &[],
        mode: Some(Mode::WhichKey),
    },
    Area {
        title: "Movement",
        intro: "Point moves and the window scrolls only when point would leave it.",
        commands: &[
            Command::ForwardChar,
            Command::BackwardChar,
            Command::ForwardWord,
            Command::BackwardWord,
            Command::BeginningOfLine,
            Command::EndOfLine,
            Command::LineDown,
            Command::LineUp,
            Command::PageDown,
            Command::HalfPageDown,
            Command::HalfPageUp,
            Command::Start,
            Command::End,
            Command::Recenter,
            Command::RecenterOrReload,
            Command::ReloadBuffer,
            Command::UpdateModeContent,
        ],
        mode: None,
    },
    Area {
        title: "Search",
        intro: "Matches are listed below the window, including separate matches on one line; in a narrowed subtree a search covers only the subtree.",
        commands: &[
            Command::IsearchForward,
            Command::IsearchReverse,
            Command::IsearchCompleteWord,
            Command::SearchHeadings,
        ],
        mode: None,
    },
    Area {
        title: "Outline and folds",
        intro: "The outline is the headings of Org and Markdown, the symbols of source files and the entries of the log.",
        commands: &[
            Command::NextItem,
            Command::PreviousItem,
            Command::NextSibling,
            Command::PreviousSibling,
            Command::UpHeading,
            Command::OrgCycle,
            Command::OrgShifttab,
            Command::ToggleFold,
            Command::FoldEntry,
            Command::UnfoldEntry,
            Command::FoldChildren,
            Command::UnfoldChildren,
            Command::FoldLevel(1),
            Command::FoldMoreLevels,
            Command::FoldFewerLevels,
            Command::ToggleTree,
            Command::CancelTree,
            Command::AcceptTree,
            Command::SelectAndHideTree,
            Command::HideTree,
            Command::NarrowToSubtreeToggle,
            Command::NarrowToSubtree,
            Command::Widen,
            Command::ToggleDrawers,
        ],
        mode: None,
    },
    Area {
        title: "Reflow",
        intro: "Org and Markdown paragraphs fill to a column. Source buffers wrap to the window by default; toggling wrapping or setting a fill column changes only this buffer, in every window that shows it.",
        commands: &[
            Command::SetFillColumn,
            Command::FillColumnReset,
            Command::ToggleLineWrap,
            Command::LineWrapReset,
        ],
        mode: None,
    },
    Area {
        title: "Links and definitions",
        intro: "Ordinary links open in this window; C-RET and Ctrl-click use the other window. A stored link reaches the clipboard through the terminal (OSC 52); inside tmux, its set-clipboard option must be on.",
        commands: &[
            Command::OrgEnter,
            Command::OpenLinkOtherWindow,
            Command::MouseFollowLink,
            Command::OrgAnchorBacklinks,
            Command::FindDefinition,
            Command::FindReferences,
            Command::EditInEditor,
            Command::StoreLink,
            Command::OrgLinkPreviewMode,
            Command::InspectAction,
            Command::ClosePreview,
        ],
        mode: None,
    },
    Area {
        title: "Buffers and files",
        intro: "Every buffer the window showed stays loaded as it was left, with its folds and point.",
        commands: &[
            Command::KillBuffer,
            Command::BuryBuffer,
            Command::ToggleFundamentalMode,
            Command::Quit,
            Command::PreviousBuffer,
            Command::NextBuffer,
            Command::OpenProjectFile,
            crate::mode::OPEN_DIRECTORY,
            Command::OpenMarkedBuffer,
            Command::FileInfo,
            Command::ShowLog,
            Command::InteractionStats,
            Command::RefreshInteractionStats,
            Command::DumpInteractionStats,
            Command::StartMemorySampling,
            Command::StopMemorySampling,
            Command::ToggleDamageOverlay,
            Command::Help,
        ],
        mode: None,
    },
    Area {
        title: "Windows",
        intro: "Windows split side by side or top and bottom, and each can split again. Each has its own buffer, point and outline tree; keys act on the selected window, the mouse on the window under it. A frame too narrow or short for the full layout shows the selected window alone and retains the others. Windows need at least three rows and the minimum width (10 columns by default, set by `windows.min-width` in `config.toml`), plus a separate frame echo row.",
        commands: &[
            Command::SplitWindowBelow,
            Command::SplitWindowRight,
            Command::OtherWindow,
            Command::DeleteWindow,
            Command::DeleteOtherWindows,
            Command::BalanceWindows,
            Command::EnlargeWindow,
            Command::ShrinkWindow,
            Command::ShrinkWindowHorizontally,
            Command::EnlargeWindowHorizontally,
            Command::ShrinkWindowIfLargerThanBuffer,
            Command::MouseDragModeLine,
            Command::MouseDragVerticalLine,
        ],
        mode: None,
    },
    Area {
        title: "Marks",
        intro: "Leaving a place by a link, a picker or a jump puts a mark on the global mark ring.",
        commands: &[Command::PopMark, Command::ShowMarks, Command::ShowFileMarks],
        mode: None,
    },
    Area {
        title: "Pickers and the minibuffer",
        intro: "These keys work in every picker, search and prompt. Directory, zoxide and native contents, heading and tree searches share core/minibuffer-self-insert. Printable fallback inserts text when no explicit key binding wins. Queries use per-term smart case, literal or simple-regex bare terms, explicit literals, /regex/, OR, negation, anchors, fuzzy matching, initialism and annotations (see Searching in the README).",
        commands: &[
            Command::MenuNext,
            Command::MenuPrevious,
            Command::MenuNextWrap,
            Command::MenuPreviousWrap,
            Command::MenuAccept,
            Command::MenuCancel,
            Command::SelectionStart,
            Command::SelectionEnd,
            Command::InputSelfInsert,
            Command::InputStart,
            Command::InputEnd,
            Command::InputBackwardChar,
            Command::InputForwardChar,
            Command::InputBackwardWord,
            Command::InputForwardWord,
            Command::InputDeleteWord,
            Command::InputCapitalizeWord,
            Command::InputLowercaseWord,
            Command::InputUppercaseWord,
            Command::InputKillLine,
            Command::InputKillAll,
            Command::InputKillBackwardWord,
            Command::InputDeleteBackward,
            Command::InputDeleteForward,
            Command::PreviewHover,
            Command::PreviewScrollUp,
            Command::PreviewScrollDown,
            Command::PreviewOpenPoint,
        ],
        mode: None,
    },
    Area {
        title: "Selection collector",
        intro: "M-x core/picker-mode toggles multi-selection in an ordinary entry window. TAB toggles the focused target and advances; M-RET collects its file. Filtering and root navigation retain the collection. In ov pick, Enter validates and returns the collection, or the focused target when empty; Escape cancels without results. Directories remain navigation actions. core/picker-accept and core/picker-cancel provide named invocation commands.",
        commands: &[Command::PickerMode],
        mode: Some(Mode::Picker),
    },
    Area {
        title: "File picker",
        intro: "The keys of core/find-file-mode, the picker for project files; the name of each command starts with core/find-file.",
        commands: &[],
        mode: Some(Mode::FindFile),
    },
    Area {
        title: "Zoxide directories",
        intro: "M-z opens an ordered directory tree from the zoxide database, which ov reads itself. Shared ancestors collapse; amber names mark Git project roots. C-s and C-r step to the next and previous query match, skipping connecting directory rows. Enter chooses a leaf immediately. On a shared stem, Enter narrows first; a second consecutive Enter chooses the stem itself. Query edits and navigation reset that sequence. C-l restores the previous scope, query and focus. M-p filters to Git project roots. Selection uses the existing directory preview. Choosing a directory starts a fresh directory or file listing there. Escape or C-g keeps the invoking view. The zoxide executable is needed only for database formats ov cannot read.",
        commands: &[Command::ZoxideJump, Command::ZoxideProjects, Command::EntryParent],
        mode: None,
    },
    Area {
        title: "Directory trees",
        intro: "x f, C-x C-f and modeline filename clicks open the temporary directory view at the project root or invocation directory; M-. and C-x C-f within it share the root-toggle and directory-zoom return action. It filters with Orderless terms. Preview appears above the tree on narrow screens and to its right on wide screens. Enter opens files or reroots at directories. Escape or C-g closes the view and returns to its invoking buffer. The query remains while this view is active, including under overlays; C-u clears it. A new x d starts fresh.",
        commands: &[
            Command::EntrySearch,
            Command::EntryNextMatch,
            Command::EntryPreviousMatch,
            Command::EntrySelectRow,
            Command::EntryParent,
            Command::EntryToggleRoot,
            Command::EntryRefresh,
            Command::EntryHidden,
            Command::EntryIgnore,
            Command::EntryContentScope,
            Command::EntryContentView,
        ],
        mode: None,
    },
    Area {
        title: "Confirmation window",
        intro: "A web link asks in a small window before it opens, showing the whole link and a countdown; with no answer it says no after 5 seconds. Its buttons can be clicked, and keys it does not bind do nothing while it is open.",
        commands: &[],
        mode: Some(Mode::Confirm),
    },
    Area {
        title: "Survey mode",
        intro: "core/survey-mode answers the checkbox list items of an Org buffer and writes each answer to the file at once: the checkbox is ticked, → yes, → no or → other: TEXT ends the item's text and the heading's [n/m] or [n%] cookie is updated. A file with #+ov_survey: t starts in it; M-x core/survey-mode toggles it. The modeline shows Survey with the answered and total questions. Links work as usual.",
        commands: &[Command::SurveyMode],
        mode: Some(Mode::Survey),
    },
    Area {
        title: "Choice lists",
        intro: "The keys of core/choice-list-mode, the minibuffer menu that M-x load-theme, enable-theme, disable-theme and set-frame-rate open. Typing filters the entries with Orderless terms; a term starting with & matches an entry's note. Enter chooses the selected entry; Escape or C-g closes the menu and changes nothing. The theme commands preview each theme as the selection moves.",
        commands: &[
            Command::SetFrameRate,
            Command::LoadTheme,
            Command::EnableTheme,
            Command::DisableTheme,
        ],
        mode: Some(Mode::ChoiceList),
    },
    Area {
        title: "Other",
        intro: "Commands without a key of their own run from M-x by name.",
        commands: &[
            Command::Execute,
            Command::Suspend,
            Command::OrgToggleLevelNumbers,
            Command::OrgCycleKeywordMarkers,
            Command::OutlineToggleIds,
        ],
        mode: None,
    },
];

/// Mouse input retained outside the keymap pending the pointer-command card.
const OTHER_INPUT: &[&str] = &[
    "Mouse wheel: scroll the window; point stays on screen.",
    "Click: move point there; on a link, follow it. Org headings and files open in this window, source files in the source view.",
    "Alt-click on a link: open it externally, in the editor.",
    "A web link opens the confirmation window; y or its [y] Open button opens the link with xdg-open.",
];

/// A binding's keys and the minor modes it is limited to (none when it
/// works in the buffer itself).
struct Row {
    command: Command,
    keys: Vec<String>,
    minors: Vec<Mode>,
    fallbacks: Vec<Mode>,
}

impl Row {
    fn entry(rows: &mut Vec<Row>, command: Command) -> &mut Row {
        let index = match rows
            .iter()
            .position(|row| row.command.is_same_command(command))
        {
            Some(index) => index,
            None => {
                rows.push(Row {
                    command,
                    keys: Vec::new(),
                    minors: Vec::new(),
                    fallbacks: Vec::new(),
                });
                rows.len() - 1
            }
        };
        &mut rows[index]
    }

    fn add_fallback(rows: &mut Vec<Row>, command: Command, mode: Mode) {
        let row = Self::entry(rows, command);
        if !row.fallbacks.contains(&mode) {
            row.fallbacks.push(mode);
        }
    }

    fn add(rows: &mut Vec<Row>, command: Command, keys: String, minor: Option<Mode>) {
        let row = Self::entry(rows, command);
        if !row.keys.contains(&keys) {
            row.keys.push(keys);
        }
        if let Some(mode) = minor {
            if !row.minors.contains(&mode) {
                row.minors.push(mode);
            }
        }
    }

    /// The row as table cells: the keys, and the command's name and doc.
    /// A command only some minor modes bind says where it works.
    fn cells(mut self, in_buffer: bool) -> Vec<OrgText> {
        self.keys.sort_by(|left, right| key_order(left, right));
        let mut doc = format!(
            "{} — {}",
            self.command.identity().render(NameDisplay::Qualified),
            self.command.doc()
        );
        if !in_buffer && !self.minors.is_empty() && self.minors.len() < 3 {
            self.minors.sort_by_key(|mode| mode.name());
            let modes: Vec<_> = self
                .minors
                .iter()
                .map(|mode| mode.name().render(NameDisplay::Qualified))
                .collect();
            doc.push_str(&format!(" (In {}.)", modes.join(", ")));
        }
        if !self.fallbacks.is_empty() {
            self.fallbacks.sort_by_key(|mode| mode.name());
            let modes: Vec<_> = self
                .fallbacks
                .iter()
                .map(|mode| mode.name().render(NameDisplay::Qualified))
                .collect();
            self.keys.push("Printable fallback".into());
            doc.push_str(&format!(" (Printable fallback in {}.)", modes.join(", ")));
        }
        vec![OrgText::from(self.keys.join(", ")), OrgText::from(doc)]
    }
}

/// Where `command` is listed among the areas, so a table lists related
/// commands together.
fn area_order(command: Command) -> usize {
    AREAS
        .iter()
        .flat_map(Area::listed)
        .position(|listed| listed.is_same_command(command))
        .unwrap_or(usize::MAX)
}

/// A table of `rows` with its header row.
fn table(rows: impl IntoIterator<Item = Vec<OrgText>>) -> OrgBlock {
    let header = vec![OrgText::from("Keys"), OrgText::from("Command")];
    OrgBlock::Table(std::iter::once(header).chain(rows).collect())
}

/// A link to the `*help*` heading `title`.
fn section_link(title: &str) -> OrgText {
    OrgInline::Link {
        target: format!("*{title}"),
        label: title.to_owned(),
    }
    .into()
}

/// The first key bound to `command` for a buffer in `mode`, for prose and
/// for the `M-x` list.
pub(super) fn keys_of(keymap: &Keymap, mode: &'static MajorMode, command: Command) -> String {
    CommandBindings::new(keymap, mode).keys_of(command)
}

/// One immutable effective keymap snapshot shared by a command listing.
pub(super) struct CommandBindings {
    bindings: Vec<(String, Command, Option<Name>)>,
}
impl CommandBindings {
    pub(super) fn new(keymap: &Keymap, mode: &'static MajorMode) -> Self {
        Self {
            bindings: effective_bindings(keymap, mode),
        }
    }
    pub(super) fn keys_of(&self, command: Command) -> String {
        self.bindings
            .iter()
            .filter(|(_, bound, _)| *bound == command)
            .map(|(keys, _, _)| keys)
            .min_by(|left, right| key_order(left, right))
            .cloned()
            .unwrap_or_default()
    }
}

/// The bindings a buffer in `mode` answers to outside any minor mode, each
/// with the major mode whose map binds it (`None` for the override and
/// global maps). A key that a map searched earlier binds shadows the same
/// key in later maps, as the keymap resolves it.
fn effective_bindings(
    keymap: &Keymap,
    mode: &'static MajorMode,
) -> Vec<(String, Command, Option<Name>)> {
    let scopes = std::iter::once((Scope::Override, None))
        .chain(
            mode.lineage_names()
                .map(|name| (Scope::Major(name), Some(name))),
        )
        .chain(std::iter::once((Scope::Global, None)));
    let mut out: Vec<(String, Command, Option<Name>)> = Vec::new();
    for (scope, name) in scopes {
        for (keys, command) in keymap.bindings(scope) {
            if !out.iter().any(|(bound, _, _)| *bound == keys) {
                out.push((keys, command, name));
            }
        }
    }
    out
}

/// The Org text of `*help*` for a buffer in `mode`.
pub(super) fn help_source(keymap: &Keymap, mode: &'static MajorMode) -> Projection<'static> {
    let bindings = effective_bindings(keymap, mode);
    // The mode every mode derives from: its keys are every buffer's.
    let root = mode.lineage_names().last().unwrap_or(mode.name);
    let mut nodes = vec![about(keymap, mode), mode_section(mode, root, &bindings)];

    // Every buffer's keys and the minor modes' keys, by command.
    let mut rows = Vec::new();
    for (keys, command, owner) in &bindings {
        if owner.is_none_or(|name| name == root) {
            Row::add(&mut rows, *command, keys.clone(), None);
        }
    }
    let in_buffer: Vec<Command> = rows.iter().map(|row| row.command).collect();
    for minor in keymap.minor_modes() {
        if let Some(command) = keymap.typing_command(minor) {
            Row::add_fallback(&mut rows, command, minor);
        }
        for (keys, command) in keymap.bindings(Scope::Minor(minor)) {
            Row::add(&mut rows, command, keys, Some(minor));
        }
        for command in minor.commands() {
            if Command::EXECUTABLE.contains(&command)
                && !rows.iter().any(|row| row.command.is_same_command(command))
            {
                Row::add(
                    &mut rows,
                    command,
                    format!("M-x {}", command.identity().render(NameDisplay::Qualified)),
                    Some(minor),
                );
            }
        }
    }
    for &command in Command::EXECUTABLE {
        if command.identity().mode.is_none()
            && !rows.iter().any(|row| row.command.is_same_command(command))
        {
            Row::add(
                &mut rows,
                command,
                format!("M-x {}", command.identity().render(NameDisplay::Qualified)),
                None,
            );
        }
    }
    let mut areas: Vec<(&Area, Vec<Row>)> = AREAS.iter().map(|area| (area, Vec::new())).collect();
    for row in rows {
        let slot = AREAS
            .iter()
            .position(|area| {
                area.listed()
                    .iter()
                    .any(|listed| listed.is_same_command(row.command))
            })
            .unwrap_or(AREAS.len() - 1);
        areas[slot].1.push(row);
    }
    for (area, mut rows) in areas {
        if rows.is_empty() {
            continue;
        }
        rows.sort_by_key(|row| area_order(row.command));
        let mut node = OrgNode::new(None, area.title);
        node.body.push(OrgBlock::Paragraph(vec![area.intro.into()]));
        node.body.push(table(rows.into_iter().map(|row| {
            let in_buffer = in_buffer
                .iter()
                .any(|listed| listed.is_same_command(row.command));
            row.cells(in_buffer)
        })));
        nodes.push(node);
    }

    let mut other = OrgNode::new(None, "Mouse input");
    other.body.push(OrgBlock::Paragraph(vec![
        "Pointer interactions supported by the viewer.".into(),
    ]));
    other.body.push(OrgBlock::List(
        OTHER_INPUT.iter().map(|&line| line.into()).collect(),
    ));
    nodes.push(other);
    write_document("#+title: Help\n", nodes, 16 * 1024, Spacing::Blank)
}

/// The first heading: what the buffer is and how to move around it.
fn about(keymap: &Keymap, mode: &'static MajorMode) -> OrgNode {
    let help_mode = crate::mode::mode_for(Path::new(crate::mode::HELP_PATH));
    let key = |command| keys_of(keymap, help_mode, command);
    let mut node = OrgNode::new(None, "About this buffer");
    let what = format!(
        "Every key org-view binds, read from its key bindings when this buffer was made: first the keys of the {} buffer help was opened from, then the keys every buffer has, by area.",
        mode.label
    );
    let how = format!(
        "This buffer is Org text: {} moves to the next sibling heading, {} cycles the folds of one, {} shows the heading tree, {} searches the headings and {} searches the text. {} goes back to the buffer you came from.",
        key(Command::NextSibling),
        key(Command::OrgCycle),
        key(Command::ToggleTree),
        key(Command::SearchHeadings),
        key(Command::IsearchForward),
        key(Command::KillBuffer),
    );
    // An empty line ends a paragraph.
    node.body.push(OrgBlock::Paragraph(vec![
        what.into(),
        OrgText::default(),
        how.into(),
        OrgText::default(),
    ]));
    let mut sections = vec![section_link(&mode_title(mode))];
    sections.extend(AREAS.iter().map(|area| section_link(area.title)));
    sections.push(section_link("Mouse input"));
    node.body.push(OrgBlock::List(sections));
    if let Some(readme) = readme_link() {
        node.body.push(OrgBlock::Paragraph(vec![
            OrgText::default(),
            OrgText::from("The README explains each feature in full: ")
                .with(readme)
                .with("."),
        ]));
    }
    node
}

/// The heading of the section for `mode`'s own keys.
fn mode_title(mode: &'static MajorMode) -> String {
    format!("{} mode", mode.label)
}

/// The keys of `mode` and the modes it derives from, below the root mode
/// every buffer has, one table per mode that binds any, innermost first.
fn mode_section(
    mode: &'static MajorMode,
    root: Name,
    bindings: &[(String, Command, Option<Name>)],
) -> OrgNode {
    let mut node = OrgNode::new(None, mode_title(mode));
    let names: Vec<_> = mode.lineage_names().filter(|name| *name != root).collect();
    let mut tables = Vec::new();
    for name in &names {
        let mut rows = Vec::new();
        for (keys, command, owner) in bindings {
            if *owner == Some(*name) {
                Row::add(&mut rows, *command, keys.clone(), None);
            }
        }
        if !rows.is_empty() {
            rows.sort_by_key(|row| area_order(row.command));
            tables.push((*name, rows));
        }
    }
    let (lineage, adds, own) = if names.len() > 1 {
        (
            format!(
                "{} and the modes it derives from",
                names[0].render(NameDisplay::Qualified)
            ),
            "add",
            "their",
        )
    } else {
        (mode.name.render(NameDisplay::Qualified), "adds", "its")
    };
    if tables.is_empty() {
        node.body.push(OrgBlock::Paragraph(vec![format!(
            "{lineage} {adds} no keys of {own} own: the keys below all work in it."
        )
        .into()]));
        return node;
    }
    node.body.push(OrgBlock::Paragraph(vec![format!(
        "The keys {lineage} {adds}; they take the place of the same keys below."
    )
    .into()]));
    let single = tables.len() == 1;
    for (name, rows) in tables {
        let block = table(rows.into_iter().map(|row| row.cells(true)));
        if single {
            node.body.push(block);
        } else {
            let mut child = OrgNode::new(None, name.render(NameDisplay::Qualified));
            child.body.push(block);
            node.children.push(child);
        }
    }
    node
}

/// Where the README is installed, relative to the directory of the
/// executable: the Nix package puts it at `$out/share/doc/org-view/`.
const INSTALLED_README: &str = "../share/doc/org-view/README.md";

/// The README to link: the copy installed beside the executable, else the
/// one in the checkout the executable was built from. `exe_dir` is the
/// directory holding the running executable.
fn find_readme(exe_dir: Option<&Path>, checkout: &Path) -> Option<PathBuf> {
    exe_dir
        .map(|dir| dir.join(INSTALLED_README))
        .into_iter()
        .chain(std::iter::once(checkout.join("README.md")))
        .find(|path| path.is_file())
}

/// A link to the README's usage section, when the package installed it or
/// the checkout the viewer was built from still has it.
fn readme_link() -> Option<OrgInline> {
    let exe = std::env::current_exe().ok();
    let readme = find_readme(
        exe.as_deref().and_then(Path::parent),
        Path::new(env!("CARGO_MANIFEST_DIR")),
    )?;
    // Resolve `..` so the link shows and opens a plain path.
    let readme = readme.canonicalize().unwrap_or(readme);
    Some(OrgInline::Link {
        target: format!("file:{}::#use", readme.to_str()?),
        label: "README, Use".to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mode::mode_for;

    fn help_for(path: &str) -> String {
        help_source(&Keymap::document_defaults(), mode_for(Path::new(path)))
            .text
            .into_owned()
    }

    #[test]
    fn interaction_statistics_help_lists_snapshot_and_refresh_command() {
        let help = help_for(crate::mode::INTERACTION_STATS_PATH);
        assert!(help.contains("core/interaction-stats"));
        assert!(help.contains("core/interaction-stats-dump"));
        assert!(help.contains("refresh its frozen snapshot"));
        assert!(help.contains("Select an existing statistics window"));
        assert!(help.contains("core/interaction-stats-refresh-or-recenter"));
        assert!(help.contains("core/interaction-stats-mode"));
    }

    #[test]
    fn directory_help_groups_entry_commands_without_org_bindings() {
        let help = help_for("*directory*.org");
        assert!(help.contains("* Directory trees"));
        for command in [
            Command::EntrySearch,
            Command::EntryNextMatch,
            Command::EntryPreviousMatch,
            Command::EntrySelectRow,
            Command::EntryParent,
            Command::EntryToggleRoot,
            Command::EntryRefresh,
            Command::EntryHidden,
            Command::EntryIgnore,
            Command::EntryContentScope,
            Command::EntryContentView,
        ] {
            assert!(help.contains(&command.identity().render(NameDisplay::Qualified)));
            assert!(area_order(command) < usize::MAX);
        }
        assert!(!help.contains("* core/org-mode"));
    }

    /// Doc strings are free text: `*log*` and `*help*` keep their stars.
    #[test]
    fn doc_strings_show_as_typed() {
        let path = Path::new(crate::mode::HELP_PATH);
        let document = crate::document::OutlineDocument::from_projection(
            mode_for(path),
            help_source(&Keymap::document_defaults(), mode_for(Path::new("a.org"))),
        )
        .unwrap();
        let app = super::super::App::from_document(&document, path, 300, 40);
        let text: Vec<String> = app
            .rows()
            .iter()
            .map(|line| ov_text::strip_ansi(line))
            .collect();
        assert!(text.iter().any(|row| row.contains("*help*")), "{text:#?}");
    }

    #[test]
    fn back_and_completion_help_comes_from_bindings() {
        let mut map = Keymap::document_defaults();
        map.bind_kbd_in(
            Scope::Minor(Mode::Isearch),
            "M-c",
            Command::IsearchCompleteWord,
        )
        .unwrap();
        let text = help_source(&map, &crate::mode::ORG_MODE);
        assert!(text.contains("M-/"));
        assert!(text.contains("core/isearch-complete-word"));
        assert!(text.contains("M-c"));
        assert!(text.contains(Command::IsearchCompleteWord.doc()));
        assert!(OTHER_INPUT
            .iter()
            .all(|line| !line.contains("TAB") && !line.contains("M-/")));
    }

    /// Every bound command, in every scope, is listed with its keys and
    /// its doc string, so `*help*` cannot drift from the bindings.
    #[test]
    fn help_lists_every_binding_with_its_doc() {
        let keymap = Keymap::document_defaults();
        for path in ["a.org", "a.md", "src/main.rs", crate::mode::LOG_PATH] {
            let mode = mode_for(Path::new(path));
            let text = help_source(&keymap, mode);
            for (_, command, _) in effective_bindings(&keymap, mode) {
                assert!(text.contains(command.doc()), "{path}: {command:?}");
            }
            for minor in keymap.minor_modes() {
                for (_, command) in keymap.bindings(Scope::Minor(minor)) {
                    assert!(text.contains(command.doc()), "{path}: {command:?}");
                }
            }
        }
    }

    /// Every row names its command the way `M-x` does, not by a label.
    #[test]
    fn help_rows_show_command_names() {
        let org = help_for("a.org");
        for command in [
            Command::LineDown,
            Command::PageDown,
            Command::OrgCycle,
            Command::OrgEnter,
            Command::OpenLinkOtherWindow,
            Command::MouseFollowLink,
            Command::KillBuffer,
            Command::BuryBuffer,
            Command::Quit,
            Command::MenuAccept,
            Command::SelectionStart,
            Command::SelectionEnd,
            Command::FindFileToggleRoot,
            Command::NarrowToSubtreeToggle,
            Command::Widen,
            Command::InputBackwardWord,
            Command::InputForwardWord,
        ] {
            let row = format!(
                "{} — {}",
                command.identity().render(NameDisplay::Qualified),
                command.doc()
            );
            assert!(org.contains(&row), "{command:?}: {org}");
        }
        assert!(org.contains("C-<left>"), "{org}");
        assert!(org.contains("C-<right>"), "{org}");
        assert!(!org.contains("C-v"), "{org}");
        assert!(!org.contains("M-v"), "{org}");
        assert!(org.contains("core/scroll-up-half-command"), "{org}");
        assert!(org.contains("core/scroll-down-half-command"), "{org}");
    }

    #[test]
    fn every_command_has_a_doc_sentence() {
        for area in AREAS {
            for command in area.listed() {
                let doc = command.doc();
                assert!(doc.ends_with('.'), "{command:?}: {doc}");
            }
        }
    }

    /// Each bound command belongs to an area, so none falls into Other by
    /// accident.
    #[test]
    fn every_bound_command_has_an_area() {
        let keymap = Keymap::document_defaults();
        let mut scopes = vec![Scope::Override, Scope::Global];
        scopes.extend(
            crate::mode::MODES
                .iter()
                .map(|mode| Scope::Major(mode.name)),
        );
        scopes.extend(keymap.minor_modes().into_iter().map(Scope::Minor));
        for scope in scopes {
            for (keys, command) in keymap.bindings(scope) {
                assert!(
                    AREAS.iter().any(|area| area
                        .listed()
                        .iter()
                        .any(|listed| listed.is_same_command(command))),
                    "{keys} runs {command:?}, which no area lists"
                );
            }
        }
    }

    #[test]
    fn the_mode_section_lists_the_buffers_own_keys() {
        let org = help_for("a.org");
        assert!(org.contains("* Org mode\n"), "{org}");
        assert!(org.contains("| TAB | core/org-cycle — "), "{org}");
        // Help lists the directory search's C-h alias beside the global key.
        assert!(
            org.contains("| ?, C-h | core/describe-bindings — "),
            "{org}"
        );
        // `k` is Org's next item, so the movement row keeps only the arrow.
        assert!(org.contains("| <down> | core/next-line — "), "{org}");
        assert!(org.contains("| k | core/next-item-or-heading"), "{org}");

        let rust = help_for("src/main.rs");
        assert!(rust.contains("* Rust mode\n"), "{rust}");
        assert!(
            rust.contains("core/rust-mode and the modes it derives from add no keys of their own")
        );
        assert!(rust.contains("| k, <down> | core/next-line — "), "{rust}");
        assert!(
            !rust.contains("| TAB | core/outline-next-visible-heading"),
            "{rust}"
        );

        let log = help_for(crate::mode::LOG_PATH);
        assert!(log.contains("** core/log-mode\n") && log.contains("** core/org-mode\n"));
        assert!(log.contains("| C-g, ESC | core/kill-buffer — "), "{log}");
    }

    #[test]
    fn the_file_picker_area_lists_the_modes_commands_with_their_keys() {
        let org = help_for("a.org");
        let area = org.split("* File picker\n").nth(1).unwrap();
        let area = area.split("\n* ").next().unwrap();
        assert!(
            area.contains("| M-. | core/find-file-toggle-root — "),
            "{area}"
        );
        for command in Mode::FindFile.commands() {
            assert!(area.contains(command.doc()), "{command:?}");
        }
        assert!(
            area.contains("| M-1, M-2, M-3, M-4, M-o | core/find-file-child-directory — "),
            "{area}"
        );
    }

    #[test]
    fn minor_mode_keys_say_where_they_work() {
        let org = help_for("a.org");
        assert!(org.contains(
            "| C-l | core/find-file-parent-directory — Search from the parent directory. (In core/find-file-mode.) |"
        ));
        assert!(org.contains("core/menu-next — Select the next result."));
        assert!(org.contains("<directory-row> <wheel-down>"));
        assert!(org.contains("<directory-row> <wheel-up>"));
        let menu_row = org
            .lines()
            .find(|line| line.contains("core/menu-next —"))
            .unwrap();
        assert!(
            menu_row.contains("C-n") && menu_row.contains("<down>"),
            "{menu_row}"
        );
        assert!(org.contains(
            "| C-a | core/minibuffer-start-of-input — Move to the start of the input. (In core/minibuffer-mode.) |"
        ));
        for area in AREAS {
            assert!(
                org.contains(&format!("* {}\n", area.title)),
                "{}",
                area.title
            );
            assert!(org.contains(&format!("[[*{0}][{0}]]", area.title)));
        }
    }

    /// The text is Org the help mode renders: headings in the outline, and
    /// every row fits at phone width without losing text.
    #[test]
    fn help_renders_as_an_org_buffer_at_phone_width() {
        let text = help_for("a.org");
        let path = Path::new(crate::mode::HELP_PATH);
        for width in [100, 54, 30] {
            let app = crate::tui::App::new(&text, path, width, 30);
            let titles: Vec<_> = app.outline.iter().map(|item| item.path.as_str()).collect();
            assert!(titles.contains(&"Movement"), "{titles:?}");
            assert!(titles.contains(&"Org mode"), "{titles:?}");
            for line in &app.plain_rows() {
                assert!(
                    unicode_width::UnicodeWidthStr::width(line.as_str()) <= width,
                    "{width}: {line}"
                );
            }
            if width >= 54 {
                let plain = app.plain_rows().join(" ");
                assert!(plain.contains("Move point down a"), "{width}");
            }
        }
    }

    #[test]
    fn readme_is_found_beside_the_executable_before_the_checkout() {
        let root = std::env::temp_dir().join(format!("ov-readme-{}", std::process::id()));
        let bin = root.join("pkg/bin");
        let doc = root.join("pkg/share/doc/org-view");
        let checkout = root.join("checkout");
        for dir in [&bin, &doc, &checkout] {
            std::fs::create_dir_all(dir).unwrap();
        }
        // Only the checkout has one: it is the fallback.
        std::fs::write(checkout.join("README.md"), "checkout").unwrap();
        let found = find_readme(Some(&bin), &checkout).unwrap();
        assert_eq!(found, checkout.join("README.md"));
        // Once installed, the installed copy wins.
        std::fs::write(doc.join("README.md"), "installed").unwrap();
        let found = find_readme(Some(&bin), &checkout).unwrap();
        assert_eq!(std::fs::read_to_string(found).unwrap(), "installed");
        // No executable directory: the checkout again; neither: nothing.
        assert_eq!(
            find_readme(None, &checkout).unwrap(),
            checkout.join("README.md")
        );
        assert!(find_readme(Some(&bin), &root.join("gone")).is_some());
        std::fs::remove_file(doc.join("README.md")).unwrap();
        assert!(find_readme(Some(&bin), &root.join("gone")).is_none());
        std::fs::remove_dir_all(&root).unwrap();
    }
    #[test]
    fn help_lists_bound_and_unbound_collector_commands() {
        let map = Keymap::document_defaults();
        let text = help_source(&map, &crate::mode::DIRECTORY_MODE)
            .text
            .into_owned();
        assert!(text.contains("Selection collector"));
        for name in [
            "core/picker-mode",
            "core/picker-toggle-selection",
            "core/picker-collect-file",
            "core/picker-clear-selection",
            "core/picker-review-selection",
        ] {
            assert!(text.contains(name), "{name}");
        }
        assert!(text.contains("M-x core/picker-clear-selection"));
    }
    #[test]
    fn help_reads_fallback_rebinding_and_removal_from_the_map() {
        let mut map = Keymap::default();
        let mode = Mode::Custom(8);
        map.set_typing_command(mode, Some(Command::InputEnd));
        let source = help_source(&map, &crate::mode::ORG_MODE);
        let row = source
            .text
            .lines()
            .find(|line| line.contains("core/minibuffer-end-of-input —"))
            .unwrap();
        assert!(row.contains("Printable fallback"));
        assert!(row.contains("core/custom-mode"));
        assert!(map.bindings(Scope::Minor(mode)).is_empty());
        map.set_typing_command(mode, None);
        let source = help_source(&map, &crate::mode::ORG_MODE);
        assert!(!source.text.contains("Printable fallback"));
    }

    #[test]
    fn help_exposes_printable_fallback_without_fabricating_a_key() {
        let map = Keymap::document_defaults();
        let source = help_source(&map, &crate::mode::ORG_MODE);
        let row = source
            .text
            .lines()
            .find(|line| line.contains("core/minibuffer-self-insert —"))
            .expect("self-insert fallback has a help row");
        assert!(row.contains("Printable fallback"));
        assert_eq!(
            source.text.matches("core/minibuffer-self-insert —").count(),
            1
        );
        assert!(!source.text.contains("core/entry-search-self-insert"));
        for mode in [Mode::EntrySearch, Mode::Isearch, Mode::Zoxide] {
            assert!(!map
                .bindings(Scope::Minor(mode))
                .iter()
                .any(|(key, _)| key.contains("Printable")));
        }
    }

    #[test]
    fn help_exposes_zoxide_jump_with_qualified_name() {
        let text = help_for("a.org");
        assert!(text.contains("Zoxide directories"));
        assert!(text.contains("core/zoxide-jump"));
        assert!(text.contains("M-z"));
    }
}
