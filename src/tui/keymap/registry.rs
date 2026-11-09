//! Who registers each named command: the global registry, a major mode or
//! a minor mode. Each registrar owns one static slice of commands; a major
//! mode's is its descriptor's `commands`, beside its `keys`. A window's
//! registered commands are its active minor modes', then its major mode's
//! lineage innermost first, then [`GLOBAL`]; `M-x` and `*help*` read them
//! through [`CommandStack`]. Registration only says whether a command
//! belongs to the window's modes; whether it can run now is
//! [`Command::available`]'s question, asked separately. The bodies some
//! commands run in place of the executor's shared match are [`ROUTES`],
//! independent of registration.

use super::super::commands::{self as routes, Executed};
use super::super::frame_state::SessionRuntime;
use super::{Command, CommandContext, Mode};
use crate::command_name::NameDisplay;
use crate::mode::MajorMode;

/// A body that runs a command in place of the executor's shared match.
pub(in crate::tui) type Route = fn(&mut SessionRuntime, Command) -> Executed;

/// The routed commands and their bodies. Each routed command has one body,
/// which runs wherever the executor admits the command, whichever
/// registrar owns it.
static ROUTES: &[(Command, Route)] = &[
    (Command::OrgAnchorBacklinks, routes::anchor_backlinks),
    (Command::InspectAction, routes::inspect_action),
    (Command::ClosePreview, routes::close_preview),
    (Command::OrgLinkPreviewMode, routes::link_preview_mode),
    (Command::SurveyMode, routes::survey),
];

/// Minor modes whose every command runs one body: a command in the mode's
/// rows is routed there, so the list of its commands is not repeated.
static MODE_ROUTES: &[(Mode, Route)] = &[(Mode::Survey, routes::survey)];

/// A static slice of `Command` variants. Its brace body keeps the variants
/// packed on few lines.
macro_rules! commands {
    ($($command:ident $(($arg:expr))?),* $(,)?) => {{
        static COMMANDS: &[Command] = &[$(Command::$command $(($arg))?),*];
        COMMANDS
    }};
}

/// The commands every buffer has: session, buffers, windows and the shared
/// capabilities (movement, search, outline, links, marks).
pub(in crate::tui) static GLOBAL: &[Command] = commands! {
    KillBuffer, BuryBuffer, ToggleFundamentalMode, FindDefinition,
    OrgAnchorBacklinks, FindReferences, ZoxideJump, OpenProjectFile,
    OpenMarkedBuffer, SplitWindowBelow, SplitWindowRight, OtherWindow, DeleteWindow,
    DeleteOtherWindows, BalanceWindows, EnlargeWindow, ShrinkWindow,
    ShrinkWindowHorizontally, EnlargeWindowHorizontally, ShrinkWindowIfLargerThanBuffer,
    MouseDragModeLine, ModelineOpenPath, ModelineHoverPath, MouseDragVerticalLine, ShowLog,
    InteractionStats, InspectAction, ClosePreview,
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

/// Each built-in minor mode's commands and the list of them, from one table:
/// the generated match is exhaustive, so a new minor mode must be listed.
macro_rules! minor_modes {
    ($($mode:ident => { $($rows:tt)* })*) => {
        /// Every built-in minor mode, for enumerating every registrar.
        pub(in crate::tui) const MINOR_MODES: &[Mode] = &[$(Mode::$mode),*];

        impl Mode {
            pub(in crate::tui) fn rows(self) -> &'static [Command] {
                match self {
                    $(Self::$mode => commands! { $($rows)* },)*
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
        SurveyYes, SurveyNo, SurveyOther, SurveyClear, SurveyNextUnanswered,
        SurveyPreviousUnanswered,
    }
    Card => {}
    CompanionPreview => {}
}

impl Mode {
    /// The commands this minor mode registers, for `*help*` and for
    /// customizing a mode's commands together.
    pub(in crate::tui) fn commands(self) -> impl Iterator<Item = Command> {
        self.rows().iter().copied()
    }
}

/// Every registered command, for lookup by name (scripting and prepared
/// buttons): [`GLOBAL`], each major mode's own (not inherited) commands,
/// then each minor mode's; a command several registrars own repeats.
pub(in crate::tui) fn every_command() -> impl Iterator<Item = Command> {
    GLOBAL
        .iter()
        .chain(crate::mode::MODES.iter().flat_map(|mode| mode.commands))
        .chain(MINOR_MODES.iter().flat_map(|mode| mode.rows()))
        .copied()
}

/// The body that runs `command` in place of the executor's shared match.
/// It does not depend on the window.
pub(in crate::tui) fn route(command: Command) -> Option<Route> {
    let routed = |(owned, run): &(Command, Route)| (*owned == command).then_some(*run);
    ROUTES.iter().find_map(routed).or_else(|| {
        MODE_ROUTES
            .iter()
            .find(|(mode, _)| mode.rows().contains(&command))
            .map(|(_, run)| *run)
    })
}

/// Where `command` works when it is not global, for a message that names
/// it: the major mode that owns it, else the minor mode. A base mode that is
/// no command (`outline-mode`) is named by the modes derived from it.
pub(in crate::tui) fn owner(command: Command) -> Option<String> {
    let owns = |rows: &[Command]| rows.iter().any(|owned| owned.is_same_command(command));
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
            .flat_map(|rows| rows.iter().copied())
    }

    /// Whether a registrar of this window owns `command`.
    #[cfg(test)]
    pub(in crate::tui) fn registers(&self, command: Command) -> bool {
        self.commands().any(|owned| owned.is_same_command(command))
    }
}

#[cfg(test)]
mod tests;
