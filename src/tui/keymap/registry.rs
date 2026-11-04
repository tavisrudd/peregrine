//! Who registers each named command: the global registry, a major mode or
//! a minor mode. Each registrar owns one static slice of rows. A window's
//! registered commands are its active minor modes' rows, then its major
//! mode's lineage innermost first, then [`GLOBAL`]; `M-x`, `*help*` and the
//! executor read them through [`CommandStack`]. Registration only says
//! whether a command belongs to the window's modes; whether it can run now
//! is [`Command::available`]'s question, asked separately.

use super::super::commands::{routes, Executed, Executor, Invocation};
use super::{Command, Mode};
use crate::command_name::Name;
use crate::mode::MajorMode;

/// A body a registrar supplies for one of its commands, in place of the
/// shared executor's match.
pub(in crate::tui) type Route = fn(Command, Invocation<'_>, &mut Executor<'_>) -> Executed;

/// A command a registrar owns, and the body that runs it when the owner
/// supplies one; `None` runs the shared executor body.
pub(crate) struct Registered {
    command: Command,
    run: Option<Route>,
}

impl Registered {
    pub(in crate::tui) fn command(&self) -> Command {
        self.command
    }
}

/// A static slice of rows from `Command` variants, each optionally
/// `=> route`. Its brace body keeps the variants packed on few lines.
macro_rules! rows {
    ($($command:ident $(($arg:expr))? $(=> $route:ident)?),* $(,)?) => {{
        static ROWS: &[Registered] = &[$(Registered {
            command: Command::$command $(($arg))?,
            run: rows!(@route $($route)?),
        }),*];
        ROWS
    }};
    (@route) => { None };
    (@route $route:ident) => { Some(routes::$route) };
}

/// The commands every buffer has: session, buffers, windows and the shared
/// capabilities (movement, search, outline, links, marks).
pub(in crate::tui) static GLOBAL: &[Registered] = rows! {
    KillBuffer, BuryBuffer, ToggleFundamentalMode, FindDefinition,
    OrgAnchorBacklinks => anchor_backlinks, FindReferences, ZoxideJump, OpenProjectFile,
    OpenMarkedBuffer, SplitWindowBelow, SplitWindowRight, OtherWindow, DeleteWindow,
    DeleteOtherWindows, BalanceWindows, EnlargeWindow, ShrinkWindow,
    ShrinkWindowHorizontally, EnlargeWindowHorizontally, ShrinkWindowIfLargerThanBuffer,
    MouseDragModeLine, ModelineOpenPath, ModelineHoverPath, MouseDragVerticalLine, ShowLog,
    InteractionStats, InspectAction => inspect_action, ClosePreview => close_preview,
    DumpInteractionStats, StartMemorySampling, StopMemorySampling, ToggleDamageOverlay,
    Help, PreviousBuffer, NextBuffer, Suspend, FileInfo, StoreLink, EditInEditor,
    SearchHeadings, IsearchForward, ToggleTree, SelectAndHideTree, HideTree, ShowMarks,
    FoldChildren, UnfoldChildren, FoldMoreLevels, FoldFewerLevels, OrgEnter,
    OpenLinkOtherWindow, MouseFollowLink, ToggleFold, FoldEntry, UnfoldEntry, Recenter,
    RecenterOrReload, ReloadBuffer, UpdateModeContent, LoadTheme, EnableTheme, DisableTheme,
    ToggleLineWrap, SetFrameRate, LineWrapReset, IsearchReverse, ForwardChar, BackwardChar,
    ForwardWord, BackwardWord, BeginningOfLine, EndOfLine, Start, End, LineDown, LineUp,
    PageDown, HalfPageDown, HalfPageUp, NextSibling, PreviousSibling, UpHeading,
    NarrowToSubtreeToggle, NarrowToSubtree, Widen, PopMark,
};

/// `core/outline-mode`, the base of Org and Markdown: their outline and
/// document commands.
pub(crate) static OUTLINE_COMMANDS: &[Registered] = rows! {
    OrgCycle, OrgShifttab, OrgLinkPreviewMode => link_preview_mode, OrgToggleLevelNumbers,
    SetFillColumn, FillColumnReset,
};

/// `core/org-mode`, inherited by the generated Org buffers.
pub(crate) static ORG_COMMANDS: &[Registered] = rows! {
    ToggleDrawers, OrgCycleKeywordMarkers, OutlineToggleIds, SurveyMode => survey,
};

/// `core/interaction-stats-mode`.
pub(crate) static INTERACTION_STATS_COMMANDS: &[Registered] = rows! {
    RefreshInteractionStats,
};

/// `core/directory-mode`: its listing's commands, selection mode, and a
/// `pere pick` invocation's acceptance (a single pick has no selection).
pub(crate) static DIRECTORY_COMMANDS: &[Registered] = rows! {
    EntrySearch, EntryNextMatch, EntryPreviousMatch, EntryParent, EntryRefresh, EntryHidden,
    EntryIgnore, EntrySelectOrAcceptRow, PickerMode, PickerAccept, PickerCancel,
};

/// Rows of each built-in minor mode. The single match on [`Mode`] mirrors
/// [`Mode::name`].
impl Mode {
    pub(in crate::tui) fn rows(self) -> &'static [Registered] {
        match self {
            Self::Tree => rows! {
                CancelTree, AcceptTree,
            },
            Self::Picker => rows! {
                PickerToggleSelection, PickerCollectFile, PickerClearSelection,
                PickerReviewSelection,
            },
            // The zoxide menu hosts directory entries over any buffer.
            Self::Zoxide => rows! {
                ZoxideProjects, EntrySelectRow, EntrySearch, EntryNextMatch,
                EntryPreviousMatch, EntryParent, EntryRefresh, EntryHidden, EntryIgnore,
                EntryContentScope, EntryContentView,
            },
            Self::EntrySearch => rows! {
                EntrySelectOrAcceptRow, EntryRootClick, EntryRootHover, EntryPreviewClick,
                EntryPreviewHover, EntryToggleRoot, EntryContentScope, EntryContentView,
            },
            Self::Isearch => rows! {
                IsearchCompleteWord,
            },
            Self::FindFile => rows! {
                FindFileParentDirectory, FindFileChildDirectory(1), FindFileAnchorDirectory,
                FindFileToggleRoot, FindFileToggleHidden, FindFilePreviousRoot,
                FindFileNextRoot,
            },
            Self::WhichKey => rows! {
                WhichKeyPreviousPage, WhichKeyNextPage, WhichKeyHelp,
            },
            Self::Minibuffer => rows! {
                InputSelfInsert, InputStart, InputEnd, InputBackwardChar, InputForwardChar,
                InputBackwardWord, InputForwardWord, InputDeleteWord, InputCapitalizeWord,
                InputLowercaseWord, InputUppercaseWord, InputKillLine, InputKillAll,
                InputKillBackwardWord, InputDeleteBackward, InputDeleteForward,
                PreviewScrollUp, PreviewScrollDown, PreviewOpenPoint, PreviewHover,
                SelectionStart, SelectionEnd,
            },
            Self::Confirm => rows! {
                ConfirmYes, ConfirmNo,
            },
            Self::Survey => rows! {
                SurveyYes => survey, SurveyNo => survey, SurveyOther => survey,
                SurveyClear => survey, SurveyNextUnanswered => survey,
                SurveyPreviousUnanswered => survey,
            },
            Self::HeadingSearch
            | Self::TreeSearch
            | Self::MarkSearch
            | Self::BufferSearch
            | Self::CommandPalette
            | Self::Xref
            | Self::ChoiceList
            | Self::Card
            | Self::CompanionPreview
            | Self::Custom(_) => &[],
        }
    }

    /// The commands this minor mode registers, for `*help*` and for
    /// customizing a mode's commands together.
    pub(in crate::tui) fn commands(self) -> impl Iterator<Item = Command> {
        self.rows().iter().map(Registered::command)
    }
}

/// Every built-in minor mode, for enumerating every registrar.
pub(in crate::tui) const MINOR_MODES: &[Mode] = &[
    Mode::Tree,
    Mode::Picker,
    Mode::Zoxide,
    Mode::EntrySearch,
    Mode::Isearch,
    Mode::HeadingSearch,
    Mode::TreeSearch,
    Mode::MarkSearch,
    Mode::FindFile,
    Mode::BufferSearch,
    Mode::CommandPalette,
    Mode::Xref,
    Mode::ChoiceList,
    Mode::WhichKey,
    Mode::Minibuffer,
    Mode::Confirm,
    Mode::Survey,
    Mode::Card,
    Mode::CompanionPreview,
];

/// Every registrar's rows: [`GLOBAL`], each minor mode's, then each major
/// mode's own (not inherited) rows.
fn every_row() -> impl Iterator<Item = &'static Registered> {
    GLOBAL
        .iter()
        .chain(MINOR_MODES.iter().flat_map(|mode| mode.rows()))
        .chain(crate::mode::MODES.iter().flat_map(|mode| mode.commands))
}

/// Every registered command, for lookup by name (scripting and prepared
/// buttons); a command several registrars own repeats.
pub(in crate::tui) fn every_command() -> impl Iterator<Item = Command> {
    every_row().map(Registered::command)
}

/// Whether any registrar supplies a body for `command`. The executor asks
/// this before it builds a window's stack, so commands without routes (all
/// motion) pay one scan of a short list built on first use.
pub(in crate::tui) fn routed(command: Command) -> bool {
    static ROUTED: std::sync::OnceLock<Vec<Command>> = std::sync::OnceLock::new();
    ROUTED
        .get_or_init(|| {
            let mut routed = Vec::new();
            for row in every_row().filter(|row| row.run.is_some()) {
                if !routed.contains(&row.command) {
                    routed.push(row.command);
                }
            }
            routed
        })
        .contains(&command)
}

/// The registrar that owns `command` when it is not global, for a message
/// that names where the command works.
pub(in crate::tui) fn owner(command: Command) -> Option<Name> {
    let owns = |rows: &[Registered]| rows.iter().any(|row| row.command.is_same_command(command));
    if owns(GLOBAL) {
        return None;
    }
    MINOR_MODES
        .iter()
        .find(|mode| owns(mode.rows()))
        .map(|mode| mode.name())
        .or_else(|| {
            crate::mode::MODES
                .iter()
                .find(|mode| owns(mode.commands))
                .map(|mode| mode.name)
        })
}

/// The state that decides which minor modes a window registers commands
/// through. Buffer-local modes count whenever they are on, not only when
/// their keymap wins: the tree's focus does not hide the survey's commands
/// from `M-x`.
#[derive(Clone, Copy, Default)]
pub(in crate::tui) struct StackFacts {
    /// A menu that hosts entries over the window (the zoxide menu).
    pub hosted: Option<Mode>,
    /// The window's own native search (isearch, heading or tree search).
    pub native_search: Option<Mode>,
    /// The window shows a live directory listing.
    pub entries: bool,
    pub tree_focused: bool,
    pub survey: bool,
    pub selection: bool,
    pub companion_preview: bool,
}

/// The registrars of one window, innermost first: its active minor modes,
/// its major mode's lineage, then [`GLOBAL`]. Held inline: building and
/// searching one never allocates.
#[derive(Clone, Copy)]
pub(in crate::tui) struct CommandStack {
    major: &'static MajorMode,
    minors: [Mode; 8],
    len: usize,
}

impl CommandStack {
    pub(in crate::tui) fn new(major: &'static MajorMode, facts: StackFacts) -> Self {
        let mut stack = Self {
            major,
            minors: [Mode::Minibuffer; 8],
            len: 0,
        };
        // The minibuffer's editing map sits under every search and hosted menu.
        if facts.hosted.is_some() || facts.native_search.is_some() || facts.entries {
            stack.push(Mode::Minibuffer);
        }
        for mode in [facts.hosted, facts.native_search].into_iter().flatten() {
            stack.push(mode);
        }
        for (on, mode) in [
            (facts.entries, Mode::EntrySearch),
            (facts.selection, Mode::Picker),
            (facts.tree_focused, Mode::Tree),
            (facts.survey, Mode::Survey),
            (facts.companion_preview, Mode::CompanionPreview),
        ] {
            if on {
                stack.push(mode);
            }
        }
        stack
    }

    fn push(&mut self, mode: Mode) {
        if !self.minors[..self.len].contains(&mode) && self.len < self.minors.len() {
            self.minors[self.len] = mode;
            self.len += 1;
        }
    }

    /// Each registrar's rows, innermost first.
    fn registrars(&self) -> impl Iterator<Item = &'static [Registered]> + '_ {
        self.minors[..self.len]
            .iter()
            .rev()
            .map(|mode| mode.rows())
            .chain(self.major.registered())
            .chain(std::iter::once(GLOBAL))
    }

    /// The window's registered commands, innermost owner first; a command
    /// several registrars own repeats.
    pub(in crate::tui) fn commands(&self) -> impl Iterator<Item = Command> + '_ {
        self.registrars()
            .flat_map(|rows| rows.iter().map(Registered::command))
    }

    /// The window's registered commands without its minor modes': its major
    /// mode's lineage and [`GLOBAL`].
    pub(in crate::tui) fn buffer_commands(
        major: &'static MajorMode,
    ) -> impl Iterator<Item = Command> {
        major
            .registered()
            .chain(std::iter::once(GLOBAL))
            .flat_map(|rows| rows.iter().map(Registered::command))
    }

    /// Whether a registrar of this window owns `command`.
    #[cfg(test)]
    pub(in crate::tui) fn registers(&self, command: Command) -> bool {
        self.commands().any(|owned| owned.is_same_command(command))
    }

    /// The body the innermost owner of `command` supplies, if any. Commands
    /// are compared as values: no names, hashing or allocation.
    pub(in crate::tui) fn route(&self, command: Command) -> Option<Route> {
        self.registrars()
            .flat_map(|rows| rows.iter())
            .find(|row| row.command == command)
            .and_then(|row| row.run)
    }
}

#[cfg(test)]
mod tests;
