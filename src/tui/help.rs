//! `*help*`: every key binding, generated from the session's keymap as
//! Emacs's `describe-bindings` lists a buffer's keys. The text is Org made
//! through [`OrgNode`]: first the keys of the buffer help was opened from
//! (its major mode and the modes that mode derives from), then one heading
//! per area with a table of the keys every buffer has and the keys of the
//! pickers and the minibuffer. Each row names the command and gives its doc
//! string ([`Command::doc`]). The buffer is shown by the shared window code
//! like any Org buffer; nothing here draws.

use super::keymap::registry::{CommandStack, Registry};
use super::keymap::{BindingInputs, Command, Keymap, Mode, Scope, key_order};
use crate::command_name::{Name, NameDisplay};
use crate::document::prepared_text::Projection;
use crate::mode::{Generator, SessionData, Special};
use crate::org_node::{OrgBlock, OrgInline, OrgNode, OrgText, Spacing, write_document};
use pere_core::mode::MajorMode;
use std::collections::HashSet;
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
    /// Bindings and registry publication advance this input authority;
    /// changing a window's active scopes or pending prefix does not.
    fn version(&self, session: &SessionData) -> u64 {
        session.keymap.bindings_revision()
    }

    fn snapshot(&self, session: &SessionData) -> crate::mode::GeneratedInput {
        let bindings = session.keymap.binding_snapshot();
        let version = session.keymap.input_version();
        let mode = session.mode;
        let picking = session.hosted_pick_invocation;
        let hosted = session.hosted_help.map(crate::mode::HostedHelp::snapshot);
        crate::mode::GeneratedInput::new(Some(version), move |permit| {
            permit.check()?;
            #[cfg(test)]
            assert!(crate::worker::WorkerPermit::current().is_some());
            let keymap = bindings.keymap();
            Ok(match &hosted {
                Some(host) => host(&keymap, mode, picking),
                None => help_source_for(&keymap, mode, None, None, false),
            })
        })
    }
}

/// One heading of `*help*`: a group of related commands.
#[derive(Clone, Copy)]
struct Area {
    title: &'static str,
    intro: &'static str,
    commands: &'static [Command],
    /// A minor mode whose commands the area lists besides `commands`.
    mode: Option<Mode>,
    /// The command after which the area lists the commands that the mode
    /// packages' global keys run, as the session's catalog declares them.
    package_keys_after: Option<Command>,
}

impl Area {
    /// The commands the area lists, in order, with `package_keys` (the
    /// commands the packages' global keys run) where the area takes them.
    fn listed(&self, package_keys: &[Command], registry: &Registry) -> Vec<Command> {
        let mut listed = Vec::new();
        for &command in self.commands {
            listed.push(command);
            if self.package_keys_after == Some(command) {
                listed.extend_from_slice(package_keys);
            }
        }
        if let Some(mode) = self.mode {
            let record = mode.record();
            if record.help.is_some() && record.doc.is_some() {
                listed.push(Command::ToggleMinorMode(record));
            }
            listed.extend_from_slice(registry.minor_rows(mode));
        }
        listed
    }

    /// The place in [`AREAS`] of the registered minor modes' own areas
    /// ([`pere_core::mode::MinorMode::help`]), which [`areas`] fills.
    const MINOR_MODES: Self = Self {
        title: "",
        intro: "",
        commands: &[],
        mode: None,
        package_keys_after: None,
    };
}

/// [`AREAS`] with each registered minor mode that states its help as its
/// own area, keyed on the mode, at [`Area::MINOR_MODES`]: the area lists
/// the mode's toggle and commands under its introduction, so no such mode
/// is left out of `*help*`.
fn areas(registry: &Registry) -> Vec<Area> {
    let mut areas = Vec::with_capacity(AREAS.len() + registry.minor_records().len());
    for area in AREAS {
        if !area.title.is_empty() {
            areas.push(*area);
            continue;
        }
        areas.extend(registry.minor_records().iter().filter_map(|&record| {
            let (title, intro) = record.help?;
            Some(Area {
                title,
                intro,
                commands: &[],
                mode: Some(Mode::of(record)),
                package_keys_after: None,
            })
        }));
    }
    areas
}

/// Every area's listed commands in [`areas`] order, read once per `*help*`
/// text from the session's keymap.
struct Listing(Vec<Vec<Command>>);

impl Listing {
    fn new(keymap: &Keymap) -> Self {
        let registry = keymap.registry();
        let mut package_keys: Vec<Command> = Vec::new();
        for (package, bindings) in registry.modes.global_bindings() {
            let resolved = registry
                .resolve_keys(package, bindings)
                .unwrap_or_else(|err| panic!("{err}"));
            for (_, command) in resolved {
                if !package_keys.contains(&command) {
                    package_keys.push(command);
                }
            }
        }
        Self(
            areas(registry)
                .iter()
                .map(|area| area.listed(&package_keys, registry))
                .collect(),
        )
    }

    /// The area that lists `command`, if any.
    fn area_of(&self, command: Command) -> Option<usize> {
        self.0
            .iter()
            .position(|listed| listed.iter().any(|listed| listed.is_same_command(command)))
    }

    /// Where `command` is listed among the areas, so a table lists related
    /// commands together.
    fn order(&self, command: Command) -> usize {
        self.0
            .iter()
            .flatten()
            .position(|listed| listed.is_same_command(command))
            .unwrap_or(usize::MAX)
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
        package_keys_after: None,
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
            Command::ForwardParagraph,
            Command::BackwardParagraph,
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
        package_keys_after: None,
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
        package_keys_after: None,
    },
    Area {
        title: "Outline and folds",
        intro: "The outline is the headings of Org and Markdown, the symbols of source files and the entries of the log. In source contents, f 0 to f 5 set the fold depth.",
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
        package_keys_after: None,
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
        package_keys_after: None,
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
        package_keys_after: None,
    },
    Area {
        title: "Buffers and files",
        intro: "Every buffer the window showed stays loaded as it was left, with its folds and point.",
        commands: &[
            Command::KillBuffer,
            Command::BuryBuffer,
            Command::ToggleFundamentalMode,
            Command::Quit,
            Command::QuitQuietly,
            Command::SessionExitCd,
            Command::PreviousBuffer,
            Command::NextBuffer,
            Command::OpenProjectFile,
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
        package_keys_after: Some(Command::OpenProjectFile),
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
            Command::ModelineOpenPath,
            Command::ModelineHoverPath,
            Command::MouseDragVerticalLine,
        ],
        mode: None,
        package_keys_after: None,
    },
    Area {
        title: "Marks",
        intro: "Body presses and motion select through their bindings; release finishes the gesture. Shift-click extends the region. Jumps push an inactive buffer mark unless its region is active. A push from another buffer also enters the global ring; pickers browse without consuming marks.",
        commands: &[
            Command::KillRingSave,
            Command::CopyRegionVisible,
            Command::MouseSetPoint,
            Command::MouseDragRegion,
            Command::MouseExtendRegion,
            Command::SetMark,
            Command::ExchangePointAndMark,
            Command::MarkWholeBuffer,
            Command::DeactivateMark,
            Command::PopGlobalMark,
            Command::PopMark,
            Command::ShowMarks,
            Command::ShowFileMarks,
        ],
        mode: None,
        package_keys_after: None,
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
        package_keys_after: None,
    },
    Area {
        title: "Selections",
        intro: "The session keeps one collection of selections: files, directories and positions inside files. S (core/selection-dwim) selects or unselects what is at point in a file buffer, or the heading or symbol line in the tree; TAB does the same on a listing row and advances, and M-RET collects the row's file. Buffers without an unrevised file on disk refuse. The selections survive buffer switches, splits, links and leaving the listing; the modeline shows their count. M-x core/picker-mode switches a listing's TAB and M-RET keys off and on. M-x selections shows them in *selections*, one row each in selection order, with ! on a row whose file changed since; a preview of the row at point is on there (x p turns it off and on), RET visits the row's target, DEL or C-k removes it, and - and + move it one place earlier or later in the order written on exit. In pere pick, Enter validates and returns the collection, or the focused target when empty; Escape cancels without results. Directories remain navigation actions. core/picker-accept and core/picker-cancel provide named invocation commands. M-p (core/picker-browse) leaves the pick for ordinary browsing, where exiting returns the selections as the pick's results; M-p again in a listing returns to the pick.",
        commands: &[
            Command::SelectionDwim,
            Command::ShowSelections,
            Command::SelectionsVisit,
            Command::SelectionsRemove,
            Command::SelectionsCopy,
            Command::SelectionsCopyAll,
            Command::SelectionsMoveUp,
            Command::SelectionsMoveDown,
            Command::PickerMode,
            Command::PickerAccept,
            Command::PickerCancel,
            Command::PickerBrowse,
        ],
        mode: Some(Mode::Picker),
        package_keys_after: None,
    },
    Area {
        title: "File picker",
        intro: "The keys of core/find-file-mode, the picker for project files; the name of each command starts with core/find-file.",
        commands: &[],
        mode: Some(Mode::FindFile),
        package_keys_after: None,
    },
    Area {
        title: "Zoxide directories",
        intro: "M-z opens an ordered directory tree from the zoxide database, which pere reads itself. Shared ancestors collapse; amber names mark Git project roots. C-s and C-r step to the next and previous query match, skipping connecting directory rows. Enter chooses the focused directory at once in pere zoxide and the jump from a document or listing; in pere pick it opens the directory's listing, narrowing a shared stem first. M-RET opens the focused directory's listing, where Enter on a child enters it and Enter on the root accepts. C-l restores the previous scope, query and focus in a narrowing menu. M-p filters to Git project roots. Selection uses the existing directory preview. Choosing a directory starts a fresh directory or file listing there. Escape or C-g keeps the invoking view. The zoxide executable is needed only for database formats pere cannot read.",
        commands: &[
            Command::ZoxideJump,
            Command::ZoxideProjects,
            Command::ZoxideOpenListing,
            Command::EntryParent,
        ],
        mode: None,
        package_keys_after: None,
    },
    Area {
        title: "Directory trees",
        intro: "x f and C-x C-f open the temporary directory view at the project root or invocation directory; modeline path segments open their directory and the filename opens its containing directory; M-. and C-x C-f within it share the root-toggle and directory-zoom return action. It filters with Orderless terms. Preview appears above the tree on narrow screens and to its right on wide screens. Enter or a double click opens files or reroots at directories. C-j follows a symbolic link to its fully resolved directory, or selects its resolved file in the containing directory, keeping the query. Hover or click link-target components in the listing or its preview to follow them, keeping the query; M-, returns. Hover a root path segment to highlight it; click an ancestor segment to browse it. The current root segment does nothing. M-, goes back to the directory this window showed before (after Enter into a directory, C-l, M-., a root segment click or a preview click), restoring its query, cursor and selection; C-M-, goes forward again where the terminal reports it, and M-x reaches it elsewhere. The selected path in the modeline has the same hover; clicking a directory segment browses it in this view, and its basename does nothing. Escape or C-g closes the view and returns to its invoking buffer. The query remains while this view is active, including under overlays; C-u clears it. A new x d starts fresh.",
        commands: &[
            Command::EntrySearch,
            Command::EntryNextMatch,
            Command::EntryPreviousMatch,
            Command::EntrySelectRow,
            Command::EntrySelectOrAcceptRow,
            Command::EntryPreviewClick,
            Command::EntryPreviewHover,
            Command::EntryRootClick,
            Command::EntryRootHover,
            Command::EntryLinkClick,
            Command::EntryLinkHover,
            Command::EntryParent,
            Command::EntryToggleRoot,
            Command::EntryFollowLink,
            Command::EntryHistoryBack,
            Command::EntryHistoryForward,
            Command::EntryRefresh,
            Command::EntryHidden,
            Command::EntryIgnore,
            Command::EntryContentScope,
            Command::EntryContentView,
            Command::EntryCycleKinds,
        ],
        mode: None,
        package_keys_after: None,
    },
    Area {
        title: "Confirmation window",
        intro: "A web link asks in a small window before it opens, showing the whole link and a countdown; with no answer it says no after 5 seconds. Its buttons can be clicked, and keys it does not bind do nothing while it is open.",
        commands: &[],
        mode: Some(Mode::Confirm),
        package_keys_after: None,
    },
    Area::MINOR_MODES,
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
        package_keys_after: None,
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
        package_keys_after: None,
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
        row.keys.push(keys);
        if let Some(mode) = minor
            && !row.minors.contains(&mode)
        {
            row.minors.push(mode);
        }
    }

    /// The row as table cells: the keys, and the command's name and doc.
    /// A command only some minor modes bind says where it works.
    fn cells(mut self, in_buffer: bool) -> Vec<OrgText> {
        self.keys.sort_by(|left, right| key_order(left, right));
        self.keys.dedup();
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

/// A table of `rows` with its header row. Its key column yields to the
/// descriptions on narrow frames, by the rule `M-x` uses for its keys.
fn table(rows: impl IntoIterator<Item = Vec<OrgText>>) -> OrgBlock {
    let header = vec![OrgText::from("Keys"), OrgText::from("Command")];
    OrgBlock::KeyTable(std::iter::once(header).chain(rows).collect())
}

/// A link to the `*help*` heading `title`.
fn section_link(title: &str) -> OrgText {
    OrgInline::Link {
        target: format!("*{title}"),
        label: title.to_owned(),
    }
    .into()
}

/// The first keyboard key bound to `command` for a buffer in `mode`, for
/// prose and for the `M-x` list.
pub(super) fn keys_of(keymap: &Keymap, mode: &'static MajorMode, command: Command) -> String {
    CommandBindings::new(keymap, mode, BindingInputs::Keyboard).keys_of(command)
}

/// One immutable effective keymap snapshot shared by a command listing.
pub(super) struct CommandBindings {
    bindings: Vec<(String, Command, Option<Name>)>,
}
impl CommandBindings {
    pub(super) fn new(keymap: &Keymap, mode: &'static MajorMode, inputs: BindingInputs) -> Self {
        Self::for_hosted(keymap, mode, None, inputs)
    }
    pub(super) fn for_hosted(
        keymap: &Keymap,
        mode: &'static MajorMode,
        hosted: Option<Mode>,
        inputs: BindingInputs,
    ) -> Self {
        Self {
            bindings: effective_bindings_for(keymap, mode, hosted, inputs),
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
#[cfg(test)]
fn effective_bindings(
    keymap: &Keymap,
    mode: &'static MajorMode,
) -> Vec<(String, Command, Option<Name>)> {
    effective_bindings_for(keymap, mode, None, BindingInputs::All)
}

fn effective_bindings_for(
    keymap: &Keymap,
    mode: &'static MajorMode,
    hosted: Option<Mode>,
    inputs: BindingInputs,
) -> Vec<(String, Command, Option<Name>)> {
    let scopes = std::iter::once((Scope::Override, None))
        .chain(hosted.into_iter().map(|minor| (Scope::Minor(minor), None)))
        .chain(hosted.map(|_| (Scope::Minor(Mode::Minibuffer), None)))
        .chain(
            mode.lineage_names()
                .map(|name| (Scope::Major(name), Some(name))),
        )
        .chain(std::iter::once((Scope::Global, None)));
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (scope, name) in scopes {
        for (keys, command) in keymap.bindings_of(scope, inputs) {
            if seen.insert(keys.clone()) {
                out.push((keys, command, name));
            }
        }
    }
    out
}

/// The Org text of `*help*` for a buffer in `mode`.
#[cfg(test)]
pub(super) fn help_source(keymap: &Keymap, mode: &'static MajorMode) -> Projection<'static> {
    help_source_for(keymap, mode, None, None, false)
}

pub(super) fn help_source_for(
    keymap: &Keymap,
    mode: &'static MajorMode,
    hosted: Option<super::entry_view::EntryCapabilities>,
    hosted_mode: Option<Mode>,
    pick_invocation: bool,
) -> Projection<'static> {
    let mut bindings = effective_bindings_for(keymap, mode, hosted_mode, BindingInputs::All);
    let mut context = super::keymap::CommandContext::for_mode(mode);
    context.hosted_entries = hosted;
    context.pick_invocation = pick_invocation;
    if hosted.is_some() {
        bindings.retain(|(_, command, _)| command.available_binding(&context));
    }
    // The mode every mode derives from: its keys are every buffer's.
    let root = mode.lineage_names().last().unwrap_or(mode.name);
    let listing = Listing::new(keymap);
    let mut nodes = vec![mode_section(&listing, mode, root, &bindings)];
    let mut section_names = Vec::new();

    // Every buffer's keys and the minor modes' keys, by command.
    let mut rows = Vec::new();
    for (keys, command, owner) in &bindings {
        if owner.is_none_or(|name| name == root) {
            Row::add(&mut rows, *command, keys.clone(), None);
        }
    }
    let in_buffer: Vec<Command> = rows.iter().map(|row| row.command).collect();
    for minor in keymap.minor_modes() {
        if hosted_mode.is_some_and(|active| minor != active && minor != Mode::Minibuffer) {
            continue;
        }
        if let Some(command) = keymap.typing_command(minor) {
            Row::add_fallback(&mut rows, command, minor);
        }
        for (keys, command) in keymap.bindings(Scope::Minor(minor)) {
            Row::add(&mut rows, command, keys, Some(minor));
        }
        for &command in keymap.registry().minor_rows(minor) {
            if !rows.iter().any(|row| row.command.is_same_command(command)) {
                Row::add(
                    &mut rows,
                    command,
                    format!("M-x {}", command.identity().render(NameDisplay::Qualified)),
                    Some(minor),
                );
            }
        }
    }
    // The commands of this buffer's mode and the modes it derives from, and
    // the global ones; a foreign major mode's commands are not listed.
    for command in CommandStack::new(&context, keymap.registry()).commands() {
        if !rows.iter().any(|row| row.command.is_same_command(command)) {
            Row::add(
                &mut rows,
                command,
                format!("M-x {}", command.identity().render(NameDisplay::Qualified)),
                None,
            );
        }
    }
    if hosted.is_some() {
        rows.retain(|row| row.command.available_binding(&context));
    }
    let listed_areas = areas(keymap.registry());
    let catch_all = listed_areas.len() - 1;
    let mut areas: Vec<(Area, Vec<Row>)> = listed_areas
        .into_iter()
        .map(|area| (area, Vec::new()))
        .collect();
    let mut registered_sections = Vec::new();
    for row in rows {
        let group = row.command.help_group();
        let slot = if let Some(group) = group {
            areas
                .iter()
                .position(|(area, _)| area.title == group.title)
                .unwrap_or_else(|| {
                    registered_sections.push(group.title);
                    areas.push((
                        Area {
                            title: group.title,
                            intro: group.intro,
                            commands: &[],
                            mode: None,
                            package_keys_after: None,
                        },
                        Vec::new(),
                    ));
                    areas.len() - 1
                })
        } else {
            listing.area_of(row.command).unwrap_or(catch_all)
        };
        areas[slot].1.push(row);
    }
    for (area, mut rows) in areas {
        if rows.is_empty() {
            continue;
        }
        rows.sort_by_key(|row| listing.order(row.command));
        section_names.push(area.title);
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
    nodes.insert(
        0,
        about(
            keymap,
            mode,
            hosted.map(|_| section_names.as_slice()),
            &registered_sections,
        ),
    );
    write_document("#+title: Help\n", nodes, 16 * 1024, Spacing::Blank)
}

/// The first heading: what the buffer is and how to move around it.
fn about(
    keymap: &Keymap,
    mode: &'static MajorMode,
    hosted_sections: Option<&[&str]>,
    registered_sections: &[&str],
) -> OrgNode {
    let help_mode = keymap
        .registry()
        .modes
        .mode_for(Path::new(crate::mode::HELP_PATH));
    let key = |command| keys_of(keymap, help_mode, command);
    let mut node = OrgNode::new(None, "About this buffer");
    let what = if hosted_sections.is_some() {
        "Keys and commands available in the open menu, grouped by area.".to_owned()
    } else {
        format!(
            "Every key peregrine binds, read from its key bindings when this buffer was made: first the keys of the {} buffer help was opened from, then the keys every buffer has, by area.",
            mode.label
        )
    };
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
    if let Some(hosted_sections) = hosted_sections {
        sections.extend(hosted_sections.iter().map(|title| section_link(title)));
    } else {
        sections.extend(
            areas(keymap.registry())
                .iter()
                .map(|area| section_link(area.title)),
        );
        sections.extend(registered_sections.iter().map(|title| section_link(title)));
    }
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
    listing: &Listing,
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
            rows.sort_by_key(|row| listing.order(row.command));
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
        node.body.push(OrgBlock::Paragraph(vec![
            format!("{lineage} {adds} no keys of {own} own: the keys below all work in it.").into(),
        ]));
        return node;
    }
    node.body.push(OrgBlock::Paragraph(vec![
        format!("The keys {lineage} {adds}; they take the place of the same keys below.").into(),
    ]));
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
/// executable: the Nix package puts it at `$out/share/doc/peregrine/`.
const INSTALLED_README: &str = "../share/doc/peregrine/README.md";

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

/// The README path to link, resolved once at startup from the directory of
/// the running executable: the installed copy, else the build checkout's.
pub(super) fn readme_target(exe_dir: Option<&Path>) -> Option<PathBuf> {
    let readme = find_readme(exe_dir, Path::new(env!("CARGO_MANIFEST_DIR")))?;
    // Resolve `..` so the link shows and opens a plain path.
    Some(readme.canonicalize().unwrap_or(readme))
}

/// A link to the README, when the package installed it or the checkout the
/// viewer was built from had it at startup.
fn readme_link() -> Option<OrgInline> {
    let readme = super::bootstrap::startup_paths().readme.as_deref()?;
    Some(OrgInline::Link {
        target: format!("file:{}", readme.to_str()?),
        label: "README".to_owned(),
    })
}

#[cfg(test)]
mod tests;
