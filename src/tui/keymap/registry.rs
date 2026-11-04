//! Who registers each named command: the global registry, a major mode or
//! a minor mode. Each registrar owns one static slice of rows. A window's
//! registered commands are its active minor modes' rows, then its major
//! mode's lineage innermost first, then [`GLOBAL`]; `M-x` and `*help*` read
//! them through [`CommandStack`]. Registration only says whether a command
//! belongs to the window's modes; whether it can run now is
//! [`Command::available`]'s question, asked separately.

use super::super::commands::{self as routes, Executed};
use super::super::frame_state::SessionRuntime;
use super::{Command, CommandContext, Mode};
use crate::command_name::NameDisplay;
use crate::mode::MajorMode;

/// A body a registrar supplies for one of its commands, which the executor
/// runs in place of its shared match.
pub(in crate::tui) type Route = fn(&mut SessionRuntime, Command) -> Executed;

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

/// Each built-in minor mode's rows and the list of them, from one table:
/// the generated match is exhaustive, so a new minor mode must be listed.
macro_rules! minor_modes {
    ($($mode:ident => { $($rows:tt)* })*) => {
        /// Every built-in minor mode, for enumerating every registrar.
        pub(in crate::tui) const MINOR_MODES: &[Mode] = &[$(Mode::$mode),*];

        impl Mode {
            pub(in crate::tui) fn rows(self) -> &'static [Registered] {
                match self {
                    $(Self::$mode => rows! { $($rows)* },)*
                    Self::Custom(_) => &[],
                }
            }
        }
    };
}

minor_modes! {
    Tree => { CancelTree, AcceptTree }
    Picker => {
        PickerToggleSelection, PickerCollectFile, PickerClearSelection, PickerReviewSelection,
    }
    EntrySearch => {
        EntrySelectOrAcceptRow, EntryRootClick, EntryRootHover, EntryPreviewClick,
        EntryPreviewHover, EntryToggleRoot, EntryContentScope, EntryContentView,
    }
    // The zoxide menu hosts directory entries over any buffer.
    Zoxide => {
        ZoxideProjects, EntrySelectRow, EntrySearch, EntryNextMatch, EntryPreviousMatch,
        EntryParent, EntryRefresh, EntryHidden, EntryIgnore, EntryContentScope, EntryContentView,
    }
    Isearch => { IsearchCompleteWord }
    HeadingSearch => {}
    TreeSearch => {}
    MarkSearch => {}
    FindFile => {
        FindFileParentDirectory, FindFileChildDirectory(1), FindFileAnchorDirectory,
        FindFileToggleRoot, FindFileToggleHidden, FindFilePreviousRoot, FindFileNextRoot,
    }
    BufferSearch => {}
    CommandPalette => {}
    Xref => {}
    ChoiceList => {}
    WhichKey => { WhichKeyPreviousPage, WhichKeyNextPage, WhichKeyHelp }
    Minibuffer => {
        InputSelfInsert, InputStart, InputEnd, InputBackwardChar, InputForwardChar,
        InputBackwardWord, InputForwardWord, InputDeleteWord, InputCapitalizeWord,
        InputLowercaseWord, InputUppercaseWord, InputKillLine, InputKillAll, InputKillBackwardWord,
        InputDeleteBackward, InputDeleteForward, PreviewScrollUp, PreviewScrollDown,
        PreviewOpenPoint, PreviewHover, SelectionStart, SelectionEnd,
    }
    Confirm => { ConfirmYes, ConfirmNo }
    Survey => {
        SurveyYes => survey, SurveyNo => survey, SurveyOther => survey, SurveyClear => survey,
        SurveyNextUnanswered => survey, SurveyPreviousUnanswered => survey,
    }
    Card => {}
    CompanionPreview => {}
}

impl Mode {
    /// The commands this minor mode registers, for `*help*` and for
    /// customizing a mode's commands together.
    pub(in crate::tui) fn commands(self) -> impl Iterator<Item = Command> {
        self.rows().iter().map(Registered::command)
    }
}

/// Every registrar's rows: [`GLOBAL`], each major mode's own (not
/// inherited) rows, then each minor mode's.
fn every_row() -> impl Iterator<Item = &'static Registered> {
    GLOBAL
        .iter()
        .chain(crate::mode::MODES.iter().flat_map(|mode| mode.commands))
        .chain(MINOR_MODES.iter().flat_map(|mode| mode.rows()))
}

/// Every registered command, for lookup by name (scripting and prepared
/// buttons); a command several registrars own repeats.
pub(in crate::tui) fn every_command() -> impl Iterator<Item = Command> {
    every_row().map(Registered::command)
}

/// The body a registrar supplies for `command`, from a short list built on
/// first use. It does not depend on the window: each routed command has one
/// body, which runs wherever the executor admits the command.
pub(in crate::tui) fn route(command: Command) -> Option<Route> {
    static ROUTES: std::sync::OnceLock<Vec<(Command, Route)>> = std::sync::OnceLock::new();
    let routes = ROUTES.get_or_init(|| {
        every_row()
            .filter_map(|row| Some((row.command, row.run?)))
            .collect()
    });
    routes
        .iter()
        .find(|(routed, _)| *routed == command)
        .map(|(_, run)| *run)
}

/// Where `command` works when it is not global, for a message that names
/// it: the major mode that owns it, else the minor mode. A base mode that is
/// no command (`outline-mode`) is named by the modes derived from it.
pub(in crate::tui) fn owner(command: Command) -> Option<String> {
    let owns = |rows: &[Registered]| rows.iter().any(|row| row.command.is_same_command(command));
    if owns(GLOBAL) {
        return None;
    }
    if let Some(mode) = crate::mode::MODES.iter().find(|mode| owns(mode.commands)) {
        let names: Vec<_> = mode
            .entered_as()
            .map(|name| name.render(NameDisplay::Qualified))
            .collect();
        return Some(names.join(" or "));
    }
    MINOR_MODES
        .iter()
        .find(|mode| owns(mode.rows()))
        .map(|mode| mode.name().render(NameDisplay::Qualified))
}

/// The registrars of the window a [`CommandContext`] describes, innermost
/// first: its active minor modes, its major mode's lineage, then
/// [`GLOBAL`]. Buffer-local minor modes count whenever they are on, not only
/// when their keymap wins: the tree's focus does not hide the survey's
/// commands from `M-x`.
pub(in crate::tui) struct CommandStack {
    major: &'static MajorMode,
    minors: Vec<Mode>,
}

impl CommandStack {
    pub(in crate::tui) fn new(context: &CommandContext) -> Self {
        let minibuffer = context.hosted_mode.is_some()
            || context.native_search.is_some()
            || context.entries_live;
        let minors = [
            minibuffer.then_some(Mode::Minibuffer),
            context.hosted_mode,
            context.native_search,
            context.entries_live.then_some(Mode::EntrySearch),
            context.picker_active.then_some(Mode::Picker),
            context.tree_focused.then_some(Mode::Tree),
            context.survey_active.then_some(Mode::Survey),
            context.explicit_preview.then_some(Mode::CompanionPreview),
        ];
        Self {
            major: context.mode,
            minors: minors.into_iter().flatten().collect(),
        }
    }

    /// The window's registered commands, innermost owner first; a command
    /// several registrars own repeats.
    pub(in crate::tui) fn commands(&self) -> impl Iterator<Item = Command> + '_ {
        self.minors
            .iter()
            .rev()
            .map(|mode| mode.rows())
            .chain(self.major.registered())
            .chain(std::iter::once(GLOBAL))
            .flat_map(|rows| rows.iter().map(Registered::command))
    }

    /// Whether a registrar of this window owns `command`.
    #[cfg(test)]
    pub(in crate::tui) fn registers(&self, command: Command) -> bool {
        self.commands().any(|owned| owned.is_same_command(command))
    }
}

#[cfg(test)]
mod tests;
