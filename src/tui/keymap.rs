//! Named commands and multi-key bindings for document and menu modes.
//! A menu's local minor map precedes the shared minibuffer map, so its
//! bindings can override editing defaults without copying the whole map.

use crate::command_name::{Name, NameDisplay, Namespace};
use crate::mode::MajorMode;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use std::{collections::HashMap, sync::Arc};

use super::window::WindowId;

/// Text from CSI-u without alternate key codes is reported as an unshifted
/// character plus Shift. Terminals that provide the shifted key code arrive
/// here with the correct character and no Shift modifier.
pub(super) fn typed_char(key: KeyEvent) -> Option<char> {
    if !(key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT) {
        return None;
    }
    let KeyCode::Char(ch) = key.code else {
        return None;
    };
    if !key.modifiers.contains(KeyModifiers::SHIFT) {
        return Some(ch);
    }
    Some(match ch {
        'a'..='z' => ch.to_ascii_uppercase(),
        '1' => '!',
        '2' => '@',
        '3' => '#',
        '4' => '$',
        '5' => '%',
        '6' => '^',
        '7' => '&',
        '8' => '*',
        '9' => '(',
        '0' => ')',
        '-' => '_',
        '=' => '+',
        '[' => '{',
        ']' => '}',
        '\\' => '|',
        ';' => ':',
        '\'' => '"',
        ',' => '<',
        '.' => '>',
        '/' => '?',
        '`' => '~',
        _ => ch,
    })
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct KeyChord {
    key: ChordKey,
    modifiers: KeyModifiers,
}

/// What a chord presses: a key, or a mouse event read as Emacs reads one,
/// the screen area it lands on first (`<vertical-line>`) as a prefix, then
/// the button (`<down-mouse-1>`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum ChordKey {
    Key(KeyCode),
    Paste,
    Area(PointerArea),
    /// A button press, numbered as Emacs numbers them: 1 left, 2 middle,
    /// 3 right.
    DownMouse(u8),
    MouseMotion,
    WheelUp,
    WheelDown,
}

/// A screen area that is not a window's text, as a mouse prefix key.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum PointerArea {
    DocumentLink,
    DocumentAnchor,
    PreparedAction,
    PreviewHost,
    /// A node label in an outline companion.
    OutlineTree,
    /// The divider between two side-by-side windows.
    VerticalLine,
    /// A modeline separating top and bottom windows.
    ModeLine,
    /// A selectable row in a generated directory tree.
    DirectoryRow,
    /// The filename cells in a window's modeline.
    ModelineFilename,
    PreviewContent,
}

/// Meta is Alt, as in Emacs.
fn chord_modifiers(mut modifiers: KeyModifiers) -> KeyModifiers {
    if modifiers.contains(KeyModifiers::META) {
        modifiers.remove(KeyModifiers::META);
        modifiers.insert(KeyModifiers::ALT);
    }
    modifiers
}

impl From<KeyEvent> for KeyChord {
    /// A printed character is the key itself, whatever Shift the terminal
    /// reports with it, as in Emacs: `?` binds `?` from every terminal.
    fn from(key: KeyEvent) -> Self {
        if let Some(ch) = typed_char(key) {
            return Self {
                key: ChordKey::Key(KeyCode::Char(ch)),
                modifiers: KeyModifiers::NONE,
            };
        }
        Self {
            key: ChordKey::Key(key.code),
            modifiers: chord_modifiers(key.modifiers),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Command {
    KillBuffer,
    BuryBuffer,
    /// Toggle the buffer between fundamental and its standard major mode.
    ToggleFundamentalMode,
    /// Toggle the companion preview of the current link.
    OrgLinkPreviewMode,
    Quit,
    Start,
    End,
    EditInEditor,
    /// Copy an Org link to point to the system clipboard.
    StoreLink,
    Suspend,
    ZoxideJump,
    ZoxideProjects,
    OpenProjectFile,
    OpenMarkedBuffer,
    /// Split the selected window into top and bottom windows.
    SplitWindowBelow,
    /// Split the selected window into two side by side.
    SplitWindowRight,
    /// Select the next window.
    OtherWindow,
    /// Delete the selected window.
    DeleteWindow,
    /// Keep only the selected window.
    DeleteOtherWindows,
    /// Give the windows equal sizes.
    BalanceWindows,
    EnlargeWindow,
    ShrinkWindow,
    ShrinkWindowHorizontally,
    EnlargeWindowHorizontally,
    ShrinkWindowIfLargerThanBuffer,
    /// Resize top and bottom windows by dragging their separating modeline.
    MouseDragModeLine,
    /// Resize side-by-side windows by dragging the divider between them.
    MouseDragVerticalLine,
    ShowLog,
    InteractionStats,
    RefreshInteractionStats,
    InspectAction,
    ClosePreview,
    /// Explicitly write a JSON interaction-statistics snapshot to the state directory.
    DumpInteractionStats,
    /// Sample platform memory about every 500 ms while the collector is idle.
    StartMemorySampling,
    /// Stop idle platform-memory sampling.
    StopMemorySampling,
    ToggleDamageOverlay,
    FileInfo,
    Execute,
    FindDefinition,
    OrgAnchorBacklinks,
    FindReferences,
    SearchHeadings,
    IsearchForward,
    IsearchReverse,
    IsearchCompleteWord,
    ToggleTree,
    CancelTree,
    AcceptTree,
    SelectAndHideTree,
    HideTree,
    ShowMarks,
    ShowFileMarks,
    ToggleDrawers,
    FoldChildren,
    UnfoldChildren,
    Recenter,
    RecenterOrReload,
    ReloadBuffer,
    UpdateModeContent,
    MenuNext,
    MenuPrevious,
    MenuNextWrap,
    MenuPreviousWrap,
    MenuAccept,
    MenuCancel,
    WhichKeyPreviousPage,
    WhichKeyNextPage,
    WhichKeyHelp,
    SelectionStart,
    SelectionEnd,
    InputSelfInsert,
    InputStart,
    InputEnd,
    InputBackwardChar,
    InputForwardChar,
    InputBackwardWord,
    InputForwardWord,
    InputDeleteWord,
    InputCapitalizeWord,
    InputLowercaseWord,
    InputUppercaseWord,
    InputKillLine,
    InputKillAll,
    InputKillBackwardWord,
    InputDeleteBackward,
    InputDeleteForward,
    PreviewScrollUp,
    PreviewScrollDown,
    PreviewOpenPoint,
    PreviewHover,
    MouseFollowLink,
    OpenLinkOtherWindow,
    PickerMode,
    PickerToggleSelection,
    PickerCollectFile,
    PickerClearSelection,
    PickerReviewSelection,
    PickerAccept,
    PickerCancel,
    EntrySearch,
    EntryNextMatch,
    EntryPreviousMatch,
    EntrySelectRow,
    EntryParent,
    EntryToggleRoot,
    EntryRefresh,
    EntryHidden,
    EntryIgnore,
    EntryContentScope,
    EntryContentView,
    FindFileParentDirectory,
    /// Move the root this many directories toward the selected file, as an
    /// Emacs command takes a numeric argument: `M-o` and `M-1` one, `M-2`
    /// to `M-4` more.
    FindFileChildDirectory(u8),
    FindFileAnchorDirectory,
    FindFileToggleRoot,
    FindFileToggleHidden,
    /// Step back (`C-<up>`) or forward (`C-<down>`) through the roots the
    /// file picker searched from, as `[` and `]` step through buffers.
    FindFilePreviousRoot,
    FindFileNextRoot,
    /// `TAB`: cycle the visibility of the element at point, as Org does.
    OrgCycle,
    /// Context-sensitive Enter: prefer the link at point, then the first on the displayed line.
    OrgEnter,
    /// `S-TAB`: cycle the whole buffer through OVERVIEW, CONTENTS and SHOW ALL.
    OrgShifttab,
    NextItem,
    PreviousItem,
    NextSibling,
    PreviousSibling,
    UpHeading,
    ToggleFold,
    FoldEntry,
    UnfoldEntry,
    /// Show headline levels 1 to the number with their text (`f 3`).
    FoldLevel(u8),
    FoldMoreLevels,
    FoldFewerLevels,
    NarrowToSubtree,
    Widen,
    /// `z`: widen when narrowed, else narrow to the subtree at point.
    NarrowToSubtreeToggle,
    /// Show `*help*`, the keys of the buffer on screen and every buffer.
    Help,
    PopMark,
    PreviousBuffer,
    NextBuffer,
    ForwardChar,
    BackwardChar,
    ForwardWord,
    BackwardWord,
    BeginningOfLine,
    EndOfLine,
    LineDown,
    LineUp,
    PageDown,
    HalfPageDown,
    HalfPageUp,
    /// Show the buffer on screen again in this major mode (`M-x org-mode`).
    SetMajorMode(&'static MajorMode),
    LoadTheme,
    EnableTheme,
    DisableTheme,
    /// Show or hide the level number after each heading's bullet.
    OrgToggleLevelNumbers,
    /// Show or hide each heading's Org ID in the heading tree.
    OutlineToggleIds,
    /// Cycle how TODO keywords show their markers: off, beside, instead.
    OrgCycleKeywordMarkers,
    /// Ask for the column this buffer's paragraphs fill to.
    SetFillColumn,
    /// Give this buffer its mode's fill column again.
    FillColumnReset,
    /// Toggle this buffer's soft wrapping independently of other buffers.
    ToggleLineWrap,
    /// Cycle this frame's terminal publication rate for live comparison.
    SetFrameRate,
    /// Inherit the global line-wrap default again.
    LineWrapReset,
    ConfirmYes,
    ConfirmNo,
    /// Toggle `core/survey-mode` in the buffer on screen.
    SurveyMode,
    SurveyYes,
    SurveyNo,
    SurveyOther,
    SurveyClear,
    SurveyNextUnanswered,
    SurveyPreviousUnanswered,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Resolution {
    Command(Command),
    Prefix,
    Unbound,
    Undefined,
}

/// The winning lookup, independent of the command's declaring namespace/mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ResolvedMap {
    Scope(Scope),
    Fallback(Mode),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ResolutionEvidence {
    pub map: ResolvedMap,
    /// Complete chord count, including the prefix, before it is consumed.
    pub sequence_len: usize,
}

/// Bounded normalized keyboard description of the command's actual sequence.
/// `total > len` reports truncation; non-keyboard sequences have no witness.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ResolvedKeySequence {
    pub keys: [KeyEvent; 8],
    pub len: usize,
    pub total: usize,
}

impl ResolvedKeySequence {
    fn capture(chords: &[KeyChord]) -> Option<Self> {
        let mut result = Self {
            keys: [KeyEvent::new(KeyCode::Null, KeyModifiers::NONE); 8],
            len: chords.len().min(8),
            total: chords.len(),
        };
        for (index, chord) in chords.iter().enumerate() {
            let ChordKey::Key(code) = chord.key else {
                return None;
            };
            if index < result.len {
                result.keys[index] = KeyEvent::new(code, chord.modifiers);
            }
        }
        Some(result)
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[allow(dead_code)] // Custom modes are registered by the planned extension host.
pub(crate) enum Mode {
    Tree,
    Picker,
    Zoxide,
    EntrySearch,
    Isearch,
    HeadingSearch,
    TreeSearch,
    MarkSearch,
    FindFile,
    BufferSearch,
    CommandPalette,
    Xref,
    /// The shared choice list (`choice_list.rs`): the theme picker and
    /// the frame-rate menu.
    ChoiceList,
    WhichKey,
    Minibuffer,
    /// The confirmation window's yes-or-no question.
    Confirm,
    /// Answering the survey questions of an Org buffer (`core/survey-mode`).
    Survey,
    /// Prepared card metadata activates this buffer-local mode.
    Card,
    CompanionPreview,
    Custom(u32),
}

impl Mode {
    /// The mode's name, in the namespace of the mode: every built-in one
    /// is in `core` (`core/find-file-mode`).
    pub(crate) fn name(self) -> Name {
        Name::core(match self {
            Self::Picker => "picker-mode",
            Self::Zoxide => "zoxide-mode",
            Self::EntrySearch => "directory-search-mode",
            Self::Tree => "tree-mode",
            Self::Isearch => "isearch-mode",
            Self::HeadingSearch => "heading-search-mode",
            Self::TreeSearch => "tree-search-mode",
            Self::MarkSearch => "mark-search-mode",
            Self::FindFile => "find-file-mode",
            Self::BufferSearch => "buffer-search-mode",
            Self::CommandPalette => "command-palette-mode",
            Self::Xref => "xref-mode",
            Self::ChoiceList => "choice-list-mode",
            Self::WhichKey => "which-key-mode",
            Self::Minibuffer => "minibuffer-mode",
            Self::Confirm => "confirm-mode",
            Self::Survey => "survey-mode",
            Self::Card => "card-mode",
            Self::CompanionPreview => "companion-preview-mode",
            Self::Custom(_) => "custom-mode",
        })
    }

    /// The mode's name without its namespace and `-mode`: the part of its
    /// commands' names that says where they belong (`find-file` in
    /// `core/find-file-toggle-root`).
    pub(super) fn stem(self) -> &'static str {
        let local = self.name().local;
        local.strip_suffix(Self::SUFFIX).unwrap_or(local)
    }

    const SUFFIX: &'static str = "-mode";

    /// The commands only this mode's map binds, for `*help*` and for
    /// customizing a mode's commands together.
    pub(super) fn commands(self) -> impl Iterator<Item = Command> {
        Command::named().filter(move |command| command.identity().mode == Some(self))
    }
}

impl Namespace {
    /// The commands of this namespace (`M-x` lists them).
    pub(super) fn commands(self) -> impl Iterator<Item = Command> {
        Command::named().filter(move |command| command.identity().namespace == self)
    }
}

/// A qualified name split at its last `/`: the segments of the namespace
/// and the local part (`<mode>-<cmd>` or `<cmd>`), as a key binding in a
/// user's config would write it.
#[cfg(test)]
pub(crate) fn split_qualified(text: &str) -> Option<(Vec<&str>, &str)> {
    let (path, local) = text.rsplit_once(Namespace::SEPARATOR)?;
    let segments: Vec<_> = path.split(Namespace::SEPARATOR).collect();
    (!local.is_empty() && segments.iter().all(|segment| !segment.is_empty()))
        .then_some((segments, local))
}

/// What a command is called: the namespace it lives in, the mode whose map
/// owns it (none for a command in the global map) and its short name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CommandName {
    pub(crate) namespace: Namespace,
    pub(crate) mode: Option<Mode>,
    pub(crate) short: &'static str,
}

impl CommandName {
    const fn global(short: &'static str) -> Self {
        Self {
            namespace: Namespace::CORE,
            mode: None,
            short,
        }
    }

    const fn in_mode(mode: Mode, short: &'static str) -> Self {
        Self {
            namespace: Namespace::CORE,
            mode: Some(mode),
            short,
        }
    }

    /// The command that shows a buffer in the major mode `name`: it is
    /// named as the mode is.
    pub(crate) const fn of_mode(name: Name) -> Self {
        Self {
            namespace: name.namespace,
            mode: None,
            short: name.local,
        }
    }

    /// The name `M-x`, `*help*` and the README show: `<ns>/<mode>-<cmd>`,
    /// leaving out the mode when the command is in the global map. The
    /// namespace part is [`NameDisplay::render`]'s.
    pub(crate) fn render(self, display: NameDisplay) -> String {
        match self.mode {
            Some(mode) => {
                display.render(self.namespace, &format!("{}-{}", mode.stem(), self.short))
            }
            None => display.render(self.namespace, self.short),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum Scope {
    /// Single keys that win over every other scope and every overlay,
    /// picker or prompt handler, even in the middle of a prefix; like
    /// Emacs's `override-global-map`. `M--` (quit) lives here.
    Override,
    Global,
    /// A major mode's map, named by the mode.
    Major(Name),
    Minor(Mode),
    Context(Context),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[allow(dead_code)] // Region contexts become active with character-level point.
pub(super) enum Context {
    Link,
    Heading,
    TableCell,
    BabelBlock,
    Drawer,
    Timestamp,
    Selection,
    Custom(u32),
}

/// The binding trees of every scope: built once, then shared, immutable, by
/// every window's [`Keymap`].
#[derive(Default)]
pub(crate) struct KeyBindings {
    maps: HashMap<Scope, KeyNode>,
}

/// One window's active scope stack and pending prefix. Each window owns its
/// own, so a prefix begun in one window never completes in another.
#[derive(Default)]
pub(crate) struct KeyState {
    active: Vec<Scope>,
    pending: Vec<KeyChord>,
}

/// A frame's key input: shared bindings, the focused window's key state,
/// and the parked states of its other windows.
#[derive(Default)]
pub(crate) struct Keymap {
    bindings: Arc<KeyBindings>,
    state: KeyState,
    parked: Vec<(WindowId, KeyState)>,
    generation: u64,
    last_resolution: Option<ResolutionEvidence>,
    last_key_sequence: Option<ResolvedKeySequence>,
}

/// One next chord accepted under the current pending prefix.
pub(super) struct WhichKeyChoice {
    pub key: String,
    pub command: Option<Command>,
}

pub(super) struct WhichKeyChoices {
    pub prefix: String,
    pub entries: Vec<WhichKeyChoice>,
}

impl Keymap {
    /// The explicit owner mode installed with this window's active scope stack.
    pub(super) fn active_major_mode(&self) -> Option<Name> {
        self.state.active.iter().find_map(|scope| match scope {
            Scope::Major(name) => Some(*name),
            _ => None,
        })
    }
    /// Focus moves from window `left` to window `entered`: park the focused
    /// state under `left` and take `entered`'s own. The left window's
    /// unfinished prefix is cancelled first, so it cannot complete in another
    /// window or when the window is selected again.
    pub(super) fn select_window(&mut self, left: WindowId, entered: WindowId) {
        self.cancel();
        if left == entered {
            return;
        }
        let state = self
            .parked
            .iter()
            .position(|(window, _)| *window == entered)
            .map(|index| self.parked.swap_remove(index).1)
            .unwrap_or_default();
        let old = std::mem::replace(&mut self.state, state);
        self.parked.push((left, old));
        self.generation = self.generation.wrapping_add(1);
    }

    /// A deleted window's parked state goes with it.
    pub(super) fn forget_window(&mut self, window: WindowId) {
        self.parked.retain(|(parked, _)| *parked != window);
    }
}

#[derive(Default)]
struct KeyNode {
    /// Printable fallback belongs to a mode map, never a concrete key.
    typing_command: Option<Command>,
    command: Option<Command>,
    children: HashMap<KeyChord, KeyNode>,
}

impl KeyNode {
    fn at(&self, keys: &[KeyChord]) -> Option<&Self> {
        self.at_iter(keys.iter().copied())
    }

    fn at_iter(&self, keys: impl IntoIterator<Item = KeyChord>) -> Option<&Self> {
        keys.into_iter()
            .try_fold(self, |node, key| node.children.get(&key))
    }
}

impl Keymap {
    pub(crate) fn document_defaults() -> Self {
        let mut map = Self::default();
        // Room for a frame's parked windows, so focus changes never allocate.
        map.parked.reserve(4);
        for mode in [
            Mode::EntrySearch,
            Mode::Zoxide,
            Mode::Isearch,
            Mode::HeadingSearch,
            Mode::TreeSearch,
            Mode::FindFile,
            Mode::BufferSearch,
            Mode::MarkSearch,
            Mode::CommandPalette,
            Mode::Xref,
            Mode::ChoiceList,
        ] {
            map.set_typing_command(mode, Some(Command::InputSelfInsert));
        }
        map.bind_kbd("q", Command::KillBuffer).unwrap();
        map.bind_kbd("x q", Command::Quit).unwrap();
        map.bind_kbd_in(Scope::Override, "M--", Command::Quit)
            .unwrap();
        map.bind_kbd("C-f", Command::ForwardChar).unwrap();
        map.bind_kbd("C-b", Command::BackwardChar).unwrap();
        map.bind_kbd("<left>", Command::BackwardChar).unwrap();
        map.bind_kbd("<right>", Command::ForwardChar).unwrap();
        map.bind_kbd("C-<left>", Command::BackwardWord).unwrap();
        map.bind_kbd("C-<right>", Command::ForwardWord).unwrap();
        map.bind_kbd("C-a", Command::BeginningOfLine).unwrap();
        map.bind_kbd("C-e", Command::EndOfLine).unwrap();
        map.bind_kbd("g s", Command::Start).unwrap();
        map.bind_kbd("g e", Command::End).unwrap();
        map.bind_kbd("g m", Command::ShowFileMarks).unwrap();
        map.bind_kbd("g l", Command::ShowLog).unwrap();
        map.bind_kbd("g i", Command::InteractionStats).unwrap();
        map.bind_kbd_in(
            Scope::Minor(Mode::CompanionPreview),
            "C-g",
            Command::ClosePreview,
        )
        .unwrap();
        map.bind_kbd("<prepared-action> <down-mouse-1>", Command::InspectAction)
            .unwrap();
        map.bind_kbd("M-RET", Command::EditInEditor).unwrap();
        map.bind_kbd("C-RET", Command::OpenLinkOtherWindow).unwrap();
        map.bind_kbd("C-z", Command::Suspend).unwrap();
        for &(keys, command) in crate::mode::COMMAND_BINDINGS {
            map.bind_kbd(keys, command).unwrap();
        }
        map.bind_kbd("x b", Command::OpenMarkedBuffer).unwrap();
        map.bind_kbd("C-x b", Command::OpenMarkedBuffer).unwrap();
        map.bind_kbd("<f7> m", Command::OpenMarkedBuffer).unwrap();
        for (key, command) in [
            ("2", Command::SplitWindowBelow),
            ("3", Command::SplitWindowRight),
            ("o", Command::OtherWindow),
            ("0", Command::DeleteWindow),
            ("1", Command::DeleteOtherWindows),
            ("+", Command::BalanceWindows),
        ] {
            map.bind_kbd(&format!("C-x {key}"), command).unwrap();
            map.bind_kbd(&format!("x {key}"), command).unwrap();
        }
        for (keys, command) in [
            ("C-x ^", Command::EnlargeWindow),
            ("C-x {", Command::ShrinkWindowHorizontally),
            ("C-x }", Command::EnlargeWindowHorizontally),
            ("C-x -", Command::ShrinkWindowIfLargerThanBuffer),
            ("<mode-line> <down-mouse-1>", Command::MouseDragModeLine),
        ] {
            map.bind_kbd_in(Scope::Global, keys, command).unwrap();
        }
        map.bind_kbd(
            "<vertical-line> <down-mouse-1>",
            Command::MouseDragVerticalLine,
        )
        .unwrap();
        // Preserve the existing document click modifier contract through the map.
        for bits in 0..32 {
            let mut modifiers = KeyModifiers::NONE;
            for (index, modifier) in [
                KeyModifiers::CONTROL,
                KeyModifiers::SHIFT,
                KeyModifiers::ALT,
                KeyModifiers::SUPER,
                KeyModifiers::HYPER,
            ]
            .iter()
            .enumerate()
            {
                if bits & (1 << index) != 0 {
                    modifiers |= *modifier;
                }
            }
            let mouse = MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 0,
                row: 0,
                modifiers,
            };
            let command = if modifiers == KeyModifiers::CONTROL {
                Command::OpenLinkOtherWindow
            } else {
                Command::MouseFollowLink
            };
            map.bind(
                &Self::pointer_keys(PointerArea::PreviewHost, mouse).unwrap(),
                Command::ClosePreview,
            );
            for area in [PointerArea::DocumentLink, PointerArea::DocumentAnchor] {
                map.bind(
                    &Self::pointer_keys(area, mouse).unwrap(),
                    if area == PointerArea::DocumentAnchor && modifiers.is_empty() {
                        Command::OrgAnchorBacklinks
                    } else {
                        command
                    },
                );
            }
        }
        map.bind_kbd("x i", Command::FileInfo).unwrap();
        map.bind_kbd("c", Command::StoreLink).unwrap();
        map.bind_kbd("M-x", Command::Execute).unwrap();
        map.bind_kbd("M-z", Command::ZoxideJump).unwrap();
        map.bind_kbd("M-r", Command::ToggleFundamentalMode).unwrap();
        map.bind_kbd("?", Command::Help).unwrap();
        for (key, command) in [
            ("<prior>", Command::WhichKeyPreviousPage),
            ("<next>", Command::WhichKeyNextPage),
            ("C-h", Command::WhichKeyHelp),
        ] {
            map.bind_kbd_in(Scope::Minor(Mode::WhichKey), key, command)
                .unwrap();
        }
        map.bind_kbd_in(Scope::Global, "M-.", Command::FindDefinition)
            .unwrap();
        map.bind_kbd_in(Scope::Global, "M-k", Command::FindReferences)
            .unwrap();
        for mode in [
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
        ] {
            let scope = Scope::Minor(mode);
            for (key, command) in [
                ("<down>", Command::MenuNext),
                ("C-n", Command::MenuNext),
                ("<up>", Command::MenuPrevious),
                ("C-p", Command::MenuPrevious),
                ("M-<down>", Command::MenuNextWrap),
                ("M-<up>", Command::MenuPreviousWrap),
                ("RET", Command::MenuAccept),
                ("ESC", Command::MenuCancel),
                ("C-g", Command::MenuCancel),
            ] {
                map.bind_kbd_in(scope, key, command).unwrap();
            }
        }
        for mode in [
            Mode::Isearch,
            Mode::HeadingSearch,
            Mode::TreeSearch,
            Mode::MarkSearch,
            Mode::BufferSearch,
            Mode::CommandPalette,
            Mode::Xref,
            Mode::ChoiceList,
        ] {
            map.bind_kbd_in(Scope::Minor(mode), "C-l", Command::Recenter)
                .unwrap();
        }
        for mode in [Mode::Isearch, Mode::HeadingSearch, Mode::TreeSearch] {
            let scope = Scope::Minor(mode);
            map.bind_kbd_in(scope, "C-s", Command::IsearchForward)
                .unwrap();
            map.bind_kbd_in(scope, "C-r", Command::IsearchReverse)
                .unwrap();
        }
        map.bind_kbd_in(
            Scope::Minor(Mode::HeadingSearch),
            "M-t",
            Command::SearchHeadings,
        )
        .unwrap();
        map.bind_kbd_in(
            Scope::Minor(Mode::Isearch),
            "TAB",
            Command::IsearchCompleteWord,
        )
        .unwrap();
        map.bind_kbd_in(
            Scope::Minor(Mode::Isearch),
            "<paste>",
            Command::InputSelfInsert,
        )
        .unwrap();
        map.bind_kbd_in(Scope::Minor(Mode::HeadingSearch), "TAB", Command::MenuNext)
            .unwrap();
        for mode in [Mode::Isearch, Mode::HeadingSearch, Mode::TreeSearch] {
            map.bind_kbd_in(Scope::Minor(mode), "<backtab>", Command::MenuPrevious)
                .unwrap();
        }
        // These external menus accepted modified Escape, Return and Backspace.
        // Register those aliases as ordinary bindings, instead of recognizing
        // their physical codes after resolution. Meta normalizes to Alt.
        for mode in [
            Mode::CommandPalette,
            Mode::FindFile,
            Mode::BufferSearch,
            Mode::MarkSearch,
            Mode::ChoiceList,
            Mode::Xref,
        ] {
            let scope = Scope::Minor(mode);
            for bits in 0..=KeyModifiers::all().bits() {
                let modifiers = KeyModifiers::from_bits_retain(bits);
                for (code, command) in [
                    (KeyCode::Esc, Command::MenuCancel),
                    (KeyCode::Enter, Command::MenuAccept),
                    (KeyCode::Backspace, Command::InputDeleteBackward),
                ] {
                    map.bind_in(
                        scope,
                        &[KeyChord::from(KeyEvent::new(code, modifiers))],
                        command,
                    );
                }
                // Xref's established C-g cancellation also accepted modifiers.
                if mode == Mode::Xref && modifiers.contains(KeyModifiers::CONTROL) {
                    map.bind_in(
                        scope,
                        &[KeyChord::from(KeyEvent::new(KeyCode::Char('g'), modifiers))],
                        Command::MenuCancel,
                    );
                }
            }
            map.bind_kbd_in(scope, "<delete>", Command::InputDeleteForward)
                .unwrap();
        }
        for key in ["TAB", "<backtab>", "S-<backtab>"] {
            let command = if key == "TAB" {
                Command::MenuNext
            } else {
                Command::MenuPrevious
            };
            map.bind_kbd_in(Scope::Minor(Mode::MarkSearch), key, command)
                .unwrap();
        }
        let input = Scope::Minor(Mode::Minibuffer);
        map.bind_kbd_in(input, "M-x", Command::Execute).unwrap();
        for (key, command) in [
            ("<picker-preview> <wheel-up>", Command::PreviewScrollUp),
            ("<picker-preview> <wheel-down>", Command::PreviewScrollDown),
            ("<picker-preview> <down-mouse-1>", Command::PreviewOpenPoint),
            ("<picker-preview> <mouse-motion>", Command::PreviewHover),
        ] {
            map.bind_kbd_in(input, key, command).unwrap();
        }

        for (key, command) in [
            ("<next>", Command::HalfPageDown),
            ("<prior>", Command::HalfPageUp),
            ("<home>", Command::SelectionStart),
            ("<end>", Command::SelectionEnd),
            ("C-a", Command::InputStart),
            ("C-e", Command::InputEnd),
            ("C-b", Command::InputBackwardChar),
            ("C-f", Command::InputForwardChar),
            ("M-b", Command::InputBackwardWord),
            ("M-f", Command::InputForwardWord),
            ("C-<left>", Command::InputBackwardWord),
            ("C-<right>", Command::InputForwardWord),
            ("M-d", Command::InputDeleteWord),
            ("M-c", Command::InputCapitalizeWord),
            ("M-l", Command::InputLowercaseWord),
            ("M-u", Command::InputUppercaseWord),
            ("C-k", Command::InputKillLine),
            ("C-u", Command::InputKillAll),
            ("C-w", Command::InputKillBackwardWord),
            ("DEL", Command::InputDeleteBackward),
            ("C-d", Command::InputDeleteForward),
            ("<left>", Command::InputBackwardChar),
            ("<right>", Command::InputForwardChar),
        ] {
            map.bind_kbd_in(input, key, command).unwrap();
        }
        let picker = Scope::Minor(Mode::Picker);
        map.bind_kbd_in(picker, "TAB", Command::PickerToggleSelection)
            .unwrap();
        map.bind_kbd_in(picker, "M-RET", Command::PickerCollectFile)
            .unwrap();
        let zoxide = Scope::Minor(Mode::Zoxide);
        for (key, command) in [
            ("M-z", Command::ZoxideJump),
            ("M-p", Command::ZoxideProjects),
            ("C-s", Command::EntryNextMatch),
            ("C-r", Command::EntryPreviousMatch),
            ("C-l", Command::EntryParent),
            ("<paste>", Command::InputSelfInsert),
            ("<directory-row> <down-mouse-1>", Command::EntrySelectRow),
            ("<directory-row> <wheel-up>", Command::MenuPrevious),
            ("<directory-row> <wheel-down>", Command::MenuNext),
        ] {
            map.bind_kbd_in(zoxide, key, command).unwrap();
        }
        let file = Scope::Minor(Mode::FindFile);
        let entries = Scope::Minor(Mode::EntrySearch);
        map.bind_kbd_in(file, "<paste>", Command::InputSelfInsert)
            .unwrap();
        map.bind_kbd_in(
            Scope::Minor(Mode::BufferSearch),
            "<paste>",
            Command::InputSelfInsert,
        )
        .unwrap();
        map.bind_kbd_in(file, "M-z", Command::ZoxideJump).unwrap();
        map.bind_kbd_in(entries, "M-z", Command::ZoxideJump)
            .unwrap();
        for (key, command) in [
            ("<paste>", Command::InputSelfInsert),
            ("ESC", Command::BuryBuffer),
            ("C-g", Command::BuryBuffer),
            ("C-r", Command::EntryPreviousMatch),
            ("<directory-row> <down-mouse-1>", Command::EntrySelectRow),
            ("<directory-row> <wheel-up>", Command::MenuPrevious),
            ("<directory-row> <wheel-down>", Command::MenuNext),
            ("C-l", Command::EntryParent),
            ("M-h", Command::EntryHidden),
            ("M-i", Command::EntryIgnore),
            ("M-s", Command::EntryContentScope),
            ("M-t", Command::EntryContentView),
            ("M-.", Command::EntryToggleRoot),
            ("C-s", Command::EntryNextMatch),
            ("M-x", Command::Execute),
            ("C-h", Command::Help),
            ("C-x C-f", Command::EntryToggleRoot),
            ("C-x b", Command::OpenMarkedBuffer),
            ("C-x 2", Command::SplitWindowBelow),
            ("C-x 3", Command::SplitWindowRight),
            ("C-x o", Command::OtherWindow),
            ("C-x 0", Command::DeleteWindow),
            ("C-x 1", Command::DeleteOtherWindows),
            ("C-x +", Command::BalanceWindows),
        ] {
            map.bind_kbd_in(entries, key, command).unwrap();
        }
        map.bind_kbd_in(file, "C-l", Command::FindFileParentDirectory)
            .unwrap();
        for (key, levels) in [("M-o", 1), ("M-1", 1), ("M-2", 2), ("M-3", 3), ("M-4", 4)] {
            map.bind_kbd_in(file, key, Command::FindFileChildDirectory(levels))
                .unwrap();
        }
        map.bind_kbd_in(file, "C-o", Command::FindFileAnchorDirectory)
            .unwrap();
        map.bind_kbd_in(file, "M-.", Command::FindFileToggleRoot)
            .unwrap();
        map.bind_kbd_in(file, "M-h", Command::FindFileToggleHidden)
            .unwrap();
        map.bind_kbd_in(file, "C-<up>", Command::FindFilePreviousRoot)
            .unwrap();
        map.bind_kbd_in(file, "C-<down>", Command::FindFileNextRoot)
            .unwrap();
        let confirm = Scope::Minor(Mode::Confirm);
        map.bind_kbd_in(confirm, "y", Command::ConfirmYes).unwrap();
        for key in ["n", "q", "ESC", "C-g"] {
            map.bind_kbd_in(confirm, key, Command::ConfirmNo).unwrap();
        }
        let survey = Scope::Minor(Mode::Survey);
        for (key, command) in [
            ("y", Command::SurveyYes),
            ("n", Command::SurveyNo),
            ("o", Command::SurveyOther),
            ("u", Command::SurveyClear),
            ("N", Command::SurveyNextUnanswered),
            ("P", Command::SurveyPreviousUnanswered),
        ] {
            map.bind_kbd_in(survey, key, command).unwrap();
        }
        // Each major mode's own map, from its descriptor; a buffer's mode
        // and its parents are active, innermost first. Resolved commands enter
        // the shared executor; remaining native input adapters retain the
        // genuine key where they need text or legacy input semantics.
        for mode in crate::mode::MODES {
            for &(key, command) in mode.keys {
                map.bind_kbd_in(Scope::Major(mode.name), key, command)
                    .unwrap();
            }
        }
        // Leaving the tree takes these keys before a major mode's map sees
        // them, as `*log*`'s would close the buffer.
        for key in ["ESC", "C-g"] {
            map.bind_kbd_in(Scope::Minor(Mode::Tree), key, Command::CancelTree)
                .unwrap();
        }
        map.bind_kbd_in(Scope::Minor(Mode::Tree), "RET", Command::AcceptTree)
            .unwrap();
        for (key, command) in [
            ("TAB", Command::ToggleFold),
            ("C-l", Command::Recenter),
            ("t", Command::AcceptTree),
            ("q", Command::HideTree),
            ("-", Command::HideTree),
            ("M-<right>", Command::FoldChildren),
            ("M-<left>", Command::UnfoldChildren),
            ("f 0", Command::FoldLevel(0)),
            ("f 1", Command::FoldLevel(1)),
            ("f 2", Command::FoldLevel(2)),
            ("f 3", Command::FoldLevel(3)),
            ("f 4", Command::FoldLevel(4)),
            ("f 5", Command::FoldLevel(5)),
            ("f <right>", Command::FoldMoreLevels),
            ("f <up>", Command::FoldMoreLevels),
            ("f <left>", Command::FoldFewerLevels),
            ("f <down>", Command::FoldFewerLevels),
            ("/", Command::IsearchForward),
            ("C-s", Command::IsearchForward),
            ("C-r", Command::IsearchReverse),
        ] {
            map.bind_kbd_in(Scope::Minor(Mode::Tree), key, command)
                .unwrap();
        }
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::CONTROL,
        };
        map.bind_in(
            Scope::Minor(Mode::Tree),
            &Self::pointer_keys(PointerArea::OutlineTree, click).unwrap(),
            Command::SelectAndHideTree,
        );
        map
    }

    /// A mode map's printable fallback. Missing maps conservatively opt out.
    pub(super) fn typing_command(&self, mode: Mode) -> Option<Command> {
        self.bindings.maps.get(&Scope::Minor(mode))?.typing_command
    }

    /// Declare or remove printable fallback on the existing map itself.
    pub(super) fn set_typing_command(&mut self, mode: Mode, command: Option<Command>) {
        let bindings = Arc::get_mut(&mut self.bindings)
            .expect("bindings are complete before a window shares them");
        bindings
            .maps
            .entry(Scope::Minor(mode))
            .or_default()
            .typing_command = command;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Every key sequence `scope` binds, as `kbd` labels, with its
    /// command, sorted by [`key_order`], as Emacs's `describe-bindings`
    /// lists a map. A prefix appears only through the sequences under it.
    pub(super) fn bindings(&self, scope: Scope) -> Vec<(String, Command)> {
        fn walk(node: &KeyNode, prefix: &mut Vec<String>, out: &mut Vec<(String, Command)>) {
            if let Some(command) = node.command {
                out.push((prefix.join(" "), command));
            }
            for (key, child) in &node.children {
                prefix.push(key.label());
                walk(child, prefix, out);
                prefix.pop();
            }
        }
        let mut out = Vec::new();
        if let Some(root) = self.bindings.maps.get(&scope) {
            walk(root, &mut Vec::new(), &mut out);
        }
        out.sort_by(|(left, _), (right, _)| key_order(left, right));
        out
    }

    /// The minor modes that have a map, in a stable order.
    pub(super) fn minor_modes(&self) -> Vec<Mode> {
        let mut modes: Vec<_> = self
            .bindings
            .maps
            .keys()
            .filter_map(|scope| match scope {
                Scope::Minor(mode) => Some(*mode),
                _ => None,
            })
            .collect();
        modes.sort_by_key(|mode| mode.name());
        modes
    }

    /// Look up one exact key in a map without changing prefix/input state.
    pub(super) fn command_in(&self, scope: Scope, key: KeyEvent) -> Option<Command> {
        self.bindings
            .maps
            .get(&scope)?
            .children
            .get(&KeyChord::from(key))?
            .command
    }

    /// Every key sequence bound to `command` in `scope`, as `kbd` labels,
    /// in [`key_order`].
    #[cfg(test)]
    pub(super) fn where_is(&self, scope: Scope, command: Command) -> Vec<String> {
        self.bindings(scope)
            .into_iter()
            .filter(|(_, bound)| *bound == command)
            .map(|(keys, _)| keys)
            .collect()
    }

    pub(super) fn bind(&mut self, keys: &[KeyChord], command: Command) {
        self.bind_in(Scope::Global, keys, command);
    }

    pub(super) fn bind_in(&mut self, scope: Scope, keys: &[KeyChord], command: Command) {
        assert!(!keys.is_empty());
        let bindings = Arc::get_mut(&mut self.bindings)
            .expect("bindings are complete before a window shares them");
        let mut node = bindings.maps.entry(scope).or_default();
        for key in keys {
            node = node.children.entry(*key).or_default();
        }
        node.command = Some(command);
        self.generation = self.generation.wrapping_add(1);
    }

    pub(super) fn bind_kbd(&mut self, spec: &str, command: Command) -> Result<(), String> {
        self.bind(&kbd(spec)?, command);
        Ok(())
    }

    pub(super) fn bind_kbd_in(
        &mut self,
        scope: Scope,
        spec: &str,
        command: Command,
    ) -> Result<(), String> {
        self.bind_in(scope, &kbd(spec)?, command);
        Ok(())
    }

    /// Activate the maps of `major` and the modes it derives from, below
    /// `minors` and `contexts` (innermost last in each list).
    pub(super) fn set_modes(
        &mut self,
        major: &'static MajorMode,
        minors: &[Mode],
        contexts: &[Context],
    ) {
        // Called before every key: compare in place and rebuild the retained
        // list only when the modes changed, so an unchanged key allocates nothing.
        let active = || {
            contexts
                .iter()
                .rev()
                .copied()
                .map(Scope::Context)
                .chain(minors.iter().rev().copied().map(Scope::Minor))
                .chain(major.lineage_names().map(Scope::Major))
                .chain(std::iter::once(Scope::Global))
        };
        if !self.state.active.iter().copied().eq(active()) {
            self.cancel();
            self.state.active.clear();
            self.state.active.extend(active());
            self.generation = self.generation.wrapping_add(1);
        }
    }

    pub(super) fn last_resolution(&self) -> Option<ResolutionEvidence> {
        self.last_resolution
    }

    pub(super) fn last_key_sequence(&self) -> Option<ResolvedKeySequence> {
        self.last_key_sequence
    }

    pub(super) fn cancel(&mut self) {
        self.last_resolution = None;
        self.last_key_sequence = None;
        if !self.state.pending.is_empty() {
            self.state.pending.clear();
            self.generation = self.generation.wrapping_add(1);
        }
    }

    pub(super) fn which_key_generation(&self) -> u64 {
        self.generation
    }

    /// Next chords are candidates from the immutable maps, but their actual
    /// result comes from the same resolver used by `feed`.
    pub(super) fn which_key_choices(&self) -> Option<WhichKeyChoices> {
        if self.state.pending.is_empty() {
            return None;
        }
        let prefix = self
            .state
            .pending
            .iter()
            .copied()
            .map(KeyChord::label)
            .collect::<Vec<_>>()
            .join(" ");
        let mut chords = Vec::new();
        let scopes = if self.state.active.is_empty() {
            &[Scope::Global][..]
        } else {
            &self.state.active
        };
        for scope in scopes {
            if let Some(node) = self
                .bindings
                .maps
                .get(scope)
                .and_then(|root| root.at(&self.state.pending))
            {
                for key in node.children.keys() {
                    if !chords.contains(key) {
                        chords.push(*key);
                    }
                }
            }
            if matches!(scope, Scope::Minor(mode) if mode.shadows_later_maps()) {
                break;
            }
        }
        let mut sequence = self.state.pending.clone();
        let mut entries = Vec::new();
        for key in chords {
            if self.override_lookup(key).is_some() {
                continue;
            }
            sequence.push(key);
            let result = self.resolve_sequence(&sequence);
            sequence.pop();
            match result {
                Resolution::Command(command) => entries.push(WhichKeyChoice {
                    key: key.label(),
                    command: Some(command),
                }),
                Resolution::Prefix => entries.push(WhichKeyChoice {
                    key: key.label(),
                    command: None,
                }),
                Resolution::Unbound | Resolution::Undefined => {}
            }
        }
        entries.sort_by(|left, right| key_order(&left.key, &right.key));
        Some(WhichKeyChoices { prefix, entries })
    }

    /// Menu controls are a named minor map, consulted only while the menu is
    /// visible. Overrides and real continuations of the pending prefix win.
    #[cfg(test)]
    pub(super) fn which_key_control(&self, key: KeyEvent) -> Option<Command> {
        self.which_key_resolution(key).map(|(command, _)| command)
    }

    pub(super) fn which_key_resolution(
        &self,
        key: KeyEvent,
    ) -> Option<(Command, ResolutionEvidence)> {
        let chord = KeyChord::from(key);
        if self.state.pending.is_empty() || self.override_lookup(chord).is_some() {
            return None;
        }
        let control = self.command_in(Scope::Minor(Mode::WhichKey), key)?;
        if self.resolve_iter(
            self.state
                .pending
                .iter()
                .copied()
                .chain(std::iter::once(chord)),
        ) != Resolution::Unbound
        {
            return None;
        }
        Some((
            control,
            ResolutionEvidence {
                map: ResolvedMap::Scope(Scope::Minor(Mode::WhichKey)),
                sequence_len: 1,
            },
        ))
    }

    /// The command `key` runs from the override scope, whatever mode,
    /// overlay or pending prefix is active. The event loop asks this before
    /// any overlay, picker or prompt handler sees the key. A match drops a
    /// pending prefix.
    pub(super) fn override_command(&mut self, key: KeyEvent) -> Option<Command> {
        self.override_chord(KeyChord::from(key))
    }

    fn override_chord(&mut self, chord: KeyChord) -> Option<Command> {
        self.last_resolution = None;
        self.last_key_sequence = None;
        let command = self.override_lookup(chord)?;
        self.cancel();
        self.last_resolution = Some(ResolutionEvidence {
            map: ResolvedMap::Scope(Scope::Override),
            sequence_len: 1,
        });
        self.last_key_sequence = ResolvedKeySequence::capture(&[chord]);
        Some(command)
    }

    fn override_lookup(&self, chord: KeyChord) -> Option<Command> {
        self.bindings
            .maps
            .get(&Scope::Override)?
            .children
            .get(&chord)?
            .command
    }

    /// The command a mouse press or wheel event on `area` runs, looked up
    /// through the active maps in the order
    /// `feed` reads keys. A press ends a pending prefix, as in Emacs.
    fn pointer_keys(area: PointerArea, mouse: MouseEvent) -> Option<[KeyChord; 2]> {
        let chord = match mouse.kind {
            MouseEventKind::Down(button) => ChordKey::DownMouse(match button {
                MouseButton::Left => 1,
                MouseButton::Middle => 2,
                MouseButton::Right => 3,
            }),
            MouseEventKind::Moved => ChordKey::MouseMotion,
            MouseEventKind::ScrollUp => ChordKey::WheelUp,
            MouseEventKind::ScrollDown => ChordKey::WheelDown,
            _ => return None,
        };
        Some([
            KeyChord {
                key: ChordKey::Area(area),
                modifiers: KeyModifiers::NONE,
            },
            KeyChord {
                key: chord,
                modifiers: chord_modifiers(mouse.modifiers),
            },
        ])
    }

    pub(super) fn mouse_command(
        &mut self,
        area: PointerArea,
        mouse: MouseEvent,
    ) -> Option<Command> {
        self.last_resolution = None;
        self.last_key_sequence = None;
        let keys = Self::pointer_keys(area, mouse)?;
        self.cancel();
        let found = if self.state.active.is_empty() {
            self.mouse_binding(&keys, std::iter::once(Scope::Global))
        } else {
            self.mouse_binding(&keys, self.state.active.iter().copied())
        };
        self.last_resolution = found.map(|(_, evidence)| evidence);
        found.map(|(command, _)| command)
    }

    /// Resolve another window's maps without changing focused maps or pending prefixes.
    pub(super) fn mouse_command_for(
        &self,
        major: &'static MajorMode,
        minors: &[Mode],
        area: PointerArea,
        mouse: MouseEvent,
    ) -> Option<Command> {
        self.mouse_resolution_for(major, minors, area, mouse)
            .map(|(command, _)| command)
    }

    /// Explicit witness for a query against another window; pure queries never
    /// replace the focused window's last admitted resolution.
    pub(super) fn mouse_resolution_for(
        &self,
        major: &'static MajorMode,
        minors: &[Mode],
        area: PointerArea,
        mouse: MouseEvent,
    ) -> Option<(Command, ResolutionEvidence)> {
        let keys = Self::pointer_keys(area, mouse)?;
        self.mouse_binding(
            &keys,
            minors
                .iter()
                .rev()
                .copied()
                .map(Scope::Minor)
                .chain(major.lineage_names().map(Scope::Major))
                .chain(std::iter::once(Scope::Global)),
        )
    }

    fn mouse_binding(
        &self,
        keys: &[KeyChord],
        scopes: impl Iterator<Item = Scope>,
    ) -> Option<(Command, ResolutionEvidence)> {
        for scope in scopes {
            if let Some(command) = self
                .bindings
                .maps
                .get(&scope)
                .and_then(|root| root.at(keys))
                .and_then(|node| node.command)
            {
                return Some((
                    command,
                    ResolutionEvidence {
                        map: ResolvedMap::Scope(scope),
                        sequence_len: keys.len(),
                    },
                ));
            }
            if matches!(scope, Scope::Minor(mode) if mode.shadows_later_maps()) {
                break;
            }
        }
        None
    }

    /// Resolve a fresh key without consuming input or changing prefix state.
    /// Prefix nodes and shadowing use the same lookup as ordinary dispatch.
    pub(super) fn resolve_single(&self, key: KeyEvent) -> Resolution {
        self.resolve_single_with_evidence(key).0
    }

    /// Fresh-key resolution with the same implicit typing fallback as feed,
    /// without consuming a pending prefix or replacing admission evidence.
    pub(super) fn resolve_single_with_evidence(
        &self,
        key: KeyEvent,
    ) -> (Resolution, Option<ResolutionEvidence>) {
        if let Some(command) = self.override_lookup(key.into()) {
            return (
                Resolution::Command(command),
                Some(ResolutionEvidence {
                    map: ResolvedMap::Scope(Scope::Override),
                    sequence_len: 1,
                }),
            );
        }
        let resolved = self.resolve_with_evidence(std::iter::once(key.into()));
        if resolved.0 == Resolution::Unbound {
            if let Some((command, evidence)) = self.typing_fallback(key) {
                return (Resolution::Command(command), Some(evidence));
            }
        }
        resolved
    }

    fn typing_fallback(&self, key: KeyEvent) -> Option<(Command, ResolutionEvidence)> {
        typed_char(key)?;
        for scope in &self.state.active {
            if let Scope::Minor(mode) = scope {
                if let Some(command) = self.typing_command(*mode) {
                    return Some((
                        command,
                        ResolutionEvidence {
                            map: ResolvedMap::Fallback(*mode),
                            sequence_len: 1,
                        },
                    ));
                }
                if mode.shadows_later_maps() {
                    break;
                }
            }
        }
        None
    }

    fn resolve_sequence(&self, keys: &[KeyChord]) -> Resolution {
        self.resolve_iter(keys.iter().copied())
    }

    fn resolve_iter(&self, keys: impl Iterator<Item = KeyChord> + Clone) -> Resolution {
        self.resolve_with_evidence(keys).0
    }

    fn resolve_with_evidence(
        &self,
        keys: impl Iterator<Item = KeyChord> + Clone,
    ) -> (Resolution, Option<ResolutionEvidence>) {
        let sequence_len = keys.clone().count();
        let scopes = if self.state.active.is_empty() {
            &[Scope::Global][..]
        } else {
            &self.state.active
        };
        for scope in scopes {
            if let Some(node) = self
                .bindings
                .maps
                .get(scope)
                .and_then(|root| root.at_iter(keys.clone()))
            {
                if let Some(command) = node.command {
                    return (
                        Resolution::Command(command),
                        Some(ResolutionEvidence {
                            map: ResolvedMap::Scope(*scope),
                            sequence_len,
                        }),
                    );
                }
                if !node.children.is_empty() {
                    return (Resolution::Prefix, None);
                }
            }
            if matches!(scope, Scope::Minor(mode) if mode.shadows_later_maps()) {
                break;
            }
        }
        (Resolution::Unbound, None)
    }

    pub(super) fn feed(&mut self, key: KeyEvent) -> Resolution {
        let resolution = self.feed_chord(key.into());
        if resolution == Resolution::Unbound {
            if let Some((command, evidence)) = self.typing_fallback(key) {
                self.last_resolution = Some(evidence);
                self.last_key_sequence = ResolvedKeySequence::capture(&[key.into()]);
                return Resolution::Command(command);
            }
        }
        resolution
    }

    pub(super) fn feed_paste(&mut self) -> Resolution {
        self.feed_chord(KeyChord {
            key: ChordKey::Paste,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn feed_chord(&mut self, chord: KeyChord) -> Resolution {
        if let Some(command) = self.override_chord(chord) {
            return Resolution::Command(command);
        }
        let was_pending = !self.state.pending.is_empty();
        self.state.pending.push(chord);
        let (resolution, evidence) = self.resolve_with_evidence(self.state.pending.iter().copied());
        if matches!(resolution, Resolution::Command(_)) {
            let sequence = ResolvedKeySequence::capture(&self.state.pending);
            self.cancel();
            self.last_resolution = evidence;
            self.last_key_sequence = sequence;
            return resolution;
        }
        if matches!(resolution, Resolution::Prefix) {
            self.generation = self.generation.wrapping_add(1);
            return resolution;
        }
        self.cancel();
        if was_pending {
            Resolution::Undefined
        } else {
            Resolution::Unbound
        }
    }
}

impl Mode {
    /// Whether the maps below this mode's are out of reach while it is
    /// active: typed text goes into the minibuffer's input, and nothing
    /// behind the confirmation window runs until it is answered.
    fn shadows_later_maps(self) -> bool {
        matches!(self, Self::Minibuffer | Self::Confirm)
    }
}

impl Command {
    /// Whether both are the one command: `f 2` and `f 3` are the same
    /// command with a different digit, so they share a name and a doc.
    pub(super) fn is_same_command(self, other: Self) -> bool {
        self.identity() == other.identity()
    }

    /// The command's user-facing documentation sentence.
    pub(super) fn doc(self) -> &'static str {
        match self {
            Self::KillBuffer => "Kill the current buffer and release its state; show the previous buffer, or quit when none is left.",
            Self::ToggleFundamentalMode => "Toggle between fundamental-mode and the buffer's standard major mode, keeping point and companion state.",
            Self::OrgLinkPreviewMode => "Toggle the companion preview of the hovered link, link at point, or first link on the current visual row. Off by default; scroll it with the wheel or click a source point to enter it.",
            Self::BuryBuffer => "Hide the current buffer and retain its state; show a previous buffer when one exists.",
            Self::Quit => "Quit org-view from any buffer.",
            Self::Start => "Move point to the start of the buffer, leaving a mark.",
            Self::End => "Move point to the end of the buffer, leaving a mark.",
            Self::EditInEditor => "Open the location at point in your editor (OV_EDITOR, FZFX_EDITOR, EDITOR, else emacsclient).",
            Self::Suspend => "Suspend to the shell; fg resumes with a full redraw.",
            Self::ZoxideProjects => "Toggle Git project roots only, preserving the directory query and narrowed scope.",
            Self::ZoxideJump => "Choose a directory from zoxide in an ov menu with right-pane previews. Change the current directory or file listing to that directory; from another buffer, open a directory listing there.",
            Self::OpenProjectFile => "Find a project file, with a live preview of the selection.",
            Self::OpenMarkedBuffer => "Switch among the session's open buffers, from any window.",
            Self::SplitWindowBelow => "Split the window into top and bottom windows, showing the same buffer at the same point; the top one stays selected.",
            Self::SplitWindowRight => "Split the window into two side by side, showing the same buffer at the same point; the left one stays selected.",
            Self::OtherWindow => "Select the next window; on a frame too narrow or short for the full layout, it fills the frame.",
            Self::DeleteWindow => "Delete the selected window and select a remaining window; its buffer stays loaded.",
            Self::DeleteOtherWindows => "Delete every other window, keeping the selected one.",
            Self::BalanceWindows => "Give the windows equal sizes and every window's outline tree its default width, keeping each window's point and the selected window; with one window it says so.",
            Self::EnlargeWindow => "Grow the selected window by one row, taking space from a neighboring window without moving point.",
            Self::ShrinkWindow => "Shrink the selected window by one row, giving space to a neighboring window without moving point.",
            Self::ShrinkWindowHorizontally => "Shrink the selected window by one column, giving space to a neighboring window without moving point.",
            Self::EnlargeWindowHorizontally => "Grow the selected window by one column, taking space from a neighboring window without moving point.",
            Self::ShrinkWindowIfLargerThanBuffer => "Shrink the selected window's height to fit its displayed buffer when it has excess rows; never enlarge it.",
            Self::MouseDragModeLine => "Drag a modeline separating top and bottom windows to resize them, keeping each at least three rows; the selected window stays selected.",
            Self::MouseDragVerticalLine => "Drag the divider between two side-by-side windows to resize them, keeping each at least the window minimum width (10 columns by default, `windows.min-width`); the selected window stays selected.",
            Self::ShowLog => "Show *log*: file opens, messages, warnings and errors.",
            Self::DumpInteractionStats => "Write the current process's interaction statistics as a new JSON file in the state directory. Statistics stay in memory until this explicit dump; existing files are never replaced.",
            Self::ClosePreview => "Close the explicit companion preview while keeping its host buffer and point.",
            Self::InspectAction => "Activate the exact prepared action at point: a button runs its named command; a chart cell opens a lower preview pane listing its frozen contributors, slowest first.",
            Self::StartMemorySampling => "Sample this process's platform memory about every 500 ms while the statistics collector is idle, for the idle memory strip in *interaction-stats*. Idle samples never become interaction records. Off by default.",
            Self::ToggleDamageOverlay => "Cycle repaint damage visualization: off, terminal differ, compositor. Damaged cells tint briefly, then restore once after about 300 ms. Full or large repaints tint only the bottom modeline. Green will mark shifted cells once terminal shifts exist.",
            Self::StopMemorySampling => "Stop idle platform-memory sampling; retained idle samples stay in the strip and the dump.",
            Self::InteractionStats => "Select an existing statistics window or open one, and refresh its frozen snapshot.",
            Self::RefreshInteractionStats => "Refresh interaction statistics on the first invocation; consecutive invocations center the current line, then place it at the top and bottom.",
            Self::FileInfo => "Show the file's path, permissions, modified time, Org ID and Git history.",
            Self::StoreLink => "Copy an Org link to point to the system clipboard, as Emacs's org-store-link: the ID or heading of an Org entry, else the file and point's line.",
            Self::Execute => "Search for a command by name and run it (M-x).",
            Self::OrgAnchorBacklinks => "List links to the anchor at point or on its line in this document; choose a link and use b to return to the anchor.",
            Self::FindDefinition => "Find the definition of the symbol at point through the mode's xref backends.",
            Self::FindReferences => "List the places that use the symbol at point, its definition included, through the mode's xref backends.",
            Self::SearchHeadings => "Search headings or symbols; in the search, clear it and return to where it started.",
            Self::IsearchForward => "Search the focused window's text incrementally; in a search, the next match.",
            Self::IsearchCompleteWord => "Complete the word at the selected text-search match.",
            Self::IsearchReverse => "Search the focused window's text backward; in a search, the previous match.",
            Self::ToggleTree => "Show the heading or symbol tree; focus it when only one pane fits or it is already open.",
            Self::CancelTree => "Restore the contents position from before tree focus, then focus the contents.",
            Self::AcceptTree => "Keep the tree selection's contents position and focus the contents.",
            Self::SelectAndHideTree => "Accept the selected outline node's contents position and hide the tree.",
            Self::HideTree => "Hide the visible outline tree. From tree focus, keep its previewed position; from contents, keep its current position.",
            Self::ShowMarks => {
                "Search the global mark ring, previewing each mark; marks in *log* and *help* are left out."
            }
            Self::ShowFileMarks => "Search the marks set in this buffer, previewing each mark.",
            Self::ToggleDrawers => "Show or hide drawers, Org keyword lines, meta and COMMENT entries.",
            Self::FoldChildren => "Fold descendants, leaving their root open; outside entries or on a childless top entry, fold the current narrowed outline.",
            Self::UnfoldChildren => "Unfold descendants at every depth; outside entries or on a childless top entry, unfold the current narrowed outline.",
            Self::UpdateModeContent => "Update derived content through the current mode without rereading its host file.",
            Self::ReloadBuffer => "Request fresh resource contents while preserving the view; recenter and repaint buffers without a mutable resource.",
            Self::Recenter => "Put the current line at the center, then the top, then the bottom, and repaint the screen.",
            Self::RecenterOrReload => "Reload the buffer when it shows the (stale) notice, keeping the focused line where it is; otherwise put the current line at the center, then the top, then the bottom. Repaints the screen either way.",
            Self::MenuNext => "Select the next result.",
            Self::MenuPrevious => "Select the previous result.",
            Self::MenuNextWrap => "Select the next result, wrapping to the first.",
            Self::MenuPreviousWrap => "Select the previous result, wrapping to the last.",
            Self::MenuAccept => "Accept the selected result.",
            Self::MenuCancel => "Close the menu and go back to where it started.",
            Self::WhichKeyPreviousPage => "Show the previous page of pending prefix choices without cancelling the prefix.",
            Self::WhichKeyNextPage => "Show the next page of pending prefix choices without cancelling the prefix.",
            Self::WhichKeyHelp => "Show help for the pending prefix in its menu without cancelling it.",
            Self::SelectionStart => "Select the first result.",
            Self::SelectionEnd => "Select the last result.",
            Self::InputSelfInsert => "Insert the supplied character or pasted text into the active query.",
            Self::InputStart => "Move to the start of the input.",
            Self::InputEnd => "Move to the end of the input.",
            Self::InputBackwardChar => "Move back a character.",
            Self::InputForwardChar => "Move forward a character.",
            Self::InputBackwardWord => "Move back a word.",
            Self::InputForwardWord => "Move forward a word.",
            Self::InputDeleteWord => "Delete the next word.",
            Self::InputCapitalizeWord => "Capitalize the next word.",
            Self::InputLowercaseWord => "Lowercase the next word.",
            Self::InputUppercaseWord => "Uppercase the next word.",
            Self::InputKillLine => "Delete to the end of the input.",
            Self::InputKillAll => "Clear the input.",
            Self::InputKillBackwardWord => "Delete the previous word.",
            Self::InputDeleteBackward => "Delete the character before the cursor.",
            Self::PreviewScrollUp => "Scroll the preview under the mouse upward without changing the selected target.",
            Self::PreviewScrollDown => "Scroll the preview under the mouse downward without changing the selected target.",
            Self::MouseFollowLink => "Follow the presented document or header link under the mouse; Alt opens it in the editor.",
            Self::OpenLinkOtherWindow => "Open the link under point, or the first link on the current displayed line, in the other window. Ctrl-click uses the presented link under the mouse.",
            Self::PreviewHover => "Highlight the interactive target under the pointer in the displayed preview.",
            Self::PreviewOpenPoint => "Open the displayed preview at the source point under the mouse, including link companions; in standalone multi-select picking, collect that exact location and keep picking.",
            Self::InputDeleteForward => "Delete the character after the cursor.",
            Self::PickerMode => "Toggle multi-selection in the current entry window; leaving the entry view discards it.",
            Self::PickerToggleSelection => "Toggle the focused collectable target and move to the next result.",
            Self::PickerCollectFile => "Add the focused target’s containing file without removing collected locations.",
            Self::PickerClearSelection => "Remove every collected target.",
            Self::PickerReviewSelection => "Show or leave the retained collection, including hidden and unresolved targets.",
            Self::PickerAccept => "Accept the collected files, directories and locations, or the focused allowed target when empty, and return results to the caller after validation. Available in ov pick.",
            Self::PickerCancel => "Cancel ov pick and return to the caller without any selection records.",
            Self::EntrySearch => "Resume the selected preview in the live directory query.",
            Self::EntryNextMatch => "Select the next query match, skipping connecting directory rows.",
            Self::EntryPreviousMatch => "Select the previous query match, skipping connecting directory rows.",
            Self::EntrySelectRow => "Select the clicked directory row and preview it without opening it.",
            Self::EntryParent => "Browse the parent directory in a fresh temporary view.",
            Self::EntryToggleRoot => "Return a directory zoom to the project root, preserving the query and cursor; otherwise switch between the project root and the directory where it was opened.",
            Self::EntryRefresh => "Refresh shared directory facts while preserving window search state.",
            Self::EntryHidden => "Toggle hidden entries in the shared directory discovery policy.",
            Self::EntryIgnore => "Toggle ignore rules in the shared directory discovery policy.",
            Self::EntryContentScope => "Toggle content conditions between one matching line and the whole file; each window retains its choice.",
            Self::EntryContentView => "Toggle content results between a directory tree and a flat list of matching lines; keep the query and selected file.",
            Self::FindFileParentDirectory => "Search from the parent directory.",
            Self::FindFileChildDirectory(_) => "Search one directory down, toward the selected file; M-2 to M-4 go that many levels down, stopping at the selected file's directory. The query and the selected file stay.",
            Self::FindFileAnchorDirectory => "Search again from the selected file's directory.",
            Self::FindFileToggleRoot => "Search from the directory this picker was opened in (or the start directory), or from the project root when already there.",
            Self::FindFilePreviousRoot => "Search again from the directory this picker searched from before, with the query and selected file it was left with; at the oldest, wrap to the newest.",
            Self::FindFileNextRoot => "Step forward through the directories this picker searched from, as the previous-root command steps back; at the newest, wrap to the oldest.",
            Self::FindFileToggleHidden => "List and match hidden files and folders, or hide them again, keeping the query and the selected file. A picker outside a project starts with them hidden.",
            Self::OrgCycle => "Cycle the heading or plain list item at point, as Org does: folded (its first line only), then children (its text and its child headings or sub-items, each folded), then subtree (everything); one without children toggles between folded and open. On a block's #+begin_ line or a drawer's :NAME: line, fold or open that element alone. In other text, move to the heading above.",
            Self::OrgShifttab => "Cycle the whole buffer (or the narrowed subtree), as Org does: overview (top-level headings), then contents (every heading, no text), then everything.",
            Self::NextItem => "Move to the next list item, or else the next heading.",
            Self::PreviousItem => "Move to the previous list item, or else the previous heading.",
            Self::NextSibling => "Move to the next heading at the same level.",
            Self::PreviousSibling => "Move to the previous heading at the same level.",
            Self::UpHeading => "Move to the current heading, then to its parent.",
            Self::OrgEnter => "Follow the link under point, or the first link on the current displayed line when point is outside a link, with the same destination, marks and landing as clicking it. A line without links is unchanged.",
            Self::ToggleFold => "Fold or expand the entry at point.",
            Self::FoldEntry => "Fold the entry at point.",
            Self::UnfoldEntry => "Expand the entry at point.",
            Self::FoldLevel(_) => "Show the headings of levels 1 to the key's digit (1 to 5) with their text, and nothing deeper: a heading of that level shows its own text and hides its child headings (marked ↴); 1 shows the top level only. 0, or the deepest level or past it, shows everything: every heading and body open. In source buffers, symbol nesting supplies the levels and boundary symbols fold their whole contents.",
            Self::FoldMoreLevels => "Show one more headline level than now, with its text; the depth is the deepest level shown, so a deeper heading under a fold does not count. Reaching the deepest heading's level shows everything, every body open.",
            Self::FoldFewerLevels => "Show one headline level less than now, with the text of the levels still shown, down to the top level only (see core/outline-show-more-levels).",
            Self::NarrowToSubtree => "Narrow the window to the subtree at point: the heading or symbol and everything under it. From the tree, narrow to the selected entry.",
            Self::Widen => "Show the whole buffer again after narrowing, whatever narrowed it (core/outline-narrow-to-subtree, a --zoom section or a symbol).",
            Self::NarrowToSubtreeToggle => "Widen when the window is narrowed, and otherwise narrow to the subtree at point (from the tree, the selected entry). Narrowing is the window's zoom: a subtree narrowed here, a --zoom section and a source view's symbol all count as narrowed, and the toggle widens to the whole buffer rather than one level; use core/outline-narrow-to-subtree to narrow to another subtree directly.",
            Self::Help => "Show *help*: every key, with the keys of the buffer it was opened from.",
            Self::PopMark => "Undo the last fold jump, or go back to the last mark.",
            Self::PreviousBuffer => "Step back through the buffers this window showed.",
            Self::NextBuffer => "Step forward through the buffers this window showed.",
            Self::ForwardChar => "Move point forward one displayed cell.",
            Self::BackwardChar => "Move point backward one displayed cell.",
            Self::ForwardWord => "Move point to the end of the next displayed word.",
            Self::BackwardWord => "Move point to the beginning of the previous displayed word.",
            Self::BeginningOfLine => "Move to the row start, or source line start with wrapping off.",
            Self::EndOfLine => "Move to the row end, or source line end with wrapping off.",
            Self::LineDown => "Move point down a line; the window scrolls at its edge.",
            Self::LineUp => "Move point up a line; the window scrolls at its edge.",
            Self::PageDown => "Scroll down a page; point keeps its row on screen.",
            Self::HalfPageDown => "Move point down half a page.",
            Self::HalfPageUp => "Move point up half a page.",
            Self::SetMajorMode(mode) => mode.doc.unwrap_or("Show the buffer in this major mode."),
            Self::LoadTheme => "Choose the base theme, previewing each one live; overlays stay on top, and the choice is kept for the next start.",
            Self::EnableTheme => "Stack a theme from the faces file on top as an overlay, previewing it live; kept for the next start.",
            Self::DisableTheme => "Remove an overlay theme from the stack, previewing the result live; kept for the next start.",
            Self::OrgToggleLevelNumbers => "Show or hide each heading's level in faint subscript digits after its bullet (●₁, ●₂), in every buffer of the session.",
            Self::OutlineToggleIds => "Show or hide each heading's Org ID (the [ID] after its title) in the heading tree, in every buffer of the session. The command-line --tree output always shows them.",
            Self::OrgCycleKeywordMarkers => "Cycle how headings show their TODO keyword, in every buffer of the session: the keyword alone, its marker beside it (☐ TODO, ◧ STARTED, ⧗ WAITING, ☑ DONE, ☒ CANCELLED), or the marker instead of it. A file's own #+TODO: words take the TODO or DONE marker by their side of the |.",
            Self::SetFillColumn => "Ask in the minibuffer for the column this buffer's paragraphs and list items fill to, as Emacs's set-fill-column does, starting from the current column. A number is kept between 20 and 500, and the echo says when it was clamped; anything else changes nothing. Only this buffer changes, in every window that shows it; other buffers keep theirs. Rows still wrap at the window's width.",
            Self::SetFrameRate => "Choose this frame's publication rate from a menu: none (unrestricted), auto (60 frames per second at phone width, else unrestricted), 30, 60 or 120. The current policy is selected and marked. An explicit rate applies at every terminal width and during previews; configuration is unchanged. The echo reports the new rate.",
            Self::ToggleLineWrap => "Toggle soft wrapping for this buffer in every window that shows it, remembering the previous wrapping style. Other buffers keep their setting. With wrapping off, the window scrolls horizontally to keep point visible and marks clipped text at its edges.",
            Self::LineWrapReset => "Clear this buffer's line-wrap override and inherit source.line-wrap-style from config.toml again (indented by default).",
            Self::FillColumnReset => "Give this buffer the fill column of its mode again: 80, or what --fill-column, --org-fill-column or --markdown-fill-column set.",
            Self::ConfirmYes => "Answer yes: do what the confirmation window asks about, such as opening the link in the browser.",
            Self::ConfirmNo => "Answer no and close the confirmation window; with no answer it says no by itself after 5 seconds.",
            Self::SurveyMode => "Toggle core/survey-mode in this Org buffer: answer the checkbox list items with y, n or o, written to the file at once. A file with #+ov_survey: t turns it on when it opens.",
            Self::SurveyYes => "Answer yes to the question at point: tick its checkbox, end its text with → yes, update the heading's cookie, save the file and move to the next unanswered question.",
            Self::SurveyNo => "Answer no to the question at point, written as → no; otherwise as core/survey-yes.",
            Self::SurveyOther => "Answer the question at point with your own text, read in the minibuffer (prefilled with an earlier other answer) and written as → other: TEXT.",
            Self::SurveyClear => "Clear the answer of the question at point: untick its checkbox, remove its marker and save the file.",
            Self::SurveyNextUnanswered => "Move point to the next question without an answer.",
            Self::SurveyPreviousUnanswered => "Move point to the previous question without an answer.",
        }
    }

    /// The commands `M-x` offers besides the major modes, in the order it
    /// lists them. Each has a name from [`Command::identity`].
    pub(super) const EXECUTABLE: &'static [Command] = &[
        Self::PickerMode,
        Self::PickerToggleSelection,
        Self::PickerCollectFile,
        Self::PickerClearSelection,
        Self::PickerReviewSelection,
        Self::PickerAccept,
        Self::PickerCancel,
        Self::EntrySearch,
        Self::EntryNextMatch,
        Self::EntryPreviousMatch,
        Self::EntrySelectRow,
        Self::EntryParent,
        Self::EntryToggleRoot,
        Self::EntryRefresh,
        Self::EntryHidden,
        Self::EntryIgnore,
        Self::EntryContentScope,
        Self::EntryContentView,
        Self::KillBuffer,
        Self::BuryBuffer,
        Self::ToggleFundamentalMode,
        Self::OrgLinkPreviewMode,
        Self::FindDefinition,
        Self::OrgAnchorBacklinks,
        Self::FindReferences,
        Self::ZoxideJump,
        Self::ZoxideProjects,
        Self::OpenProjectFile,
        Self::OpenMarkedBuffer,
        Self::SplitWindowBelow,
        Self::SplitWindowRight,
        Self::OtherWindow,
        Self::DeleteWindow,
        Self::DeleteOtherWindows,
        Self::BalanceWindows,
        Self::EnlargeWindow,
        Self::ShrinkWindow,
        Self::ShrinkWindowHorizontally,
        Self::EnlargeWindowHorizontally,
        Self::ShrinkWindowIfLargerThanBuffer,
        Self::MouseDragModeLine,
        Self::MouseDragVerticalLine,
        Self::ShowLog,
        Self::InteractionStats,
        Self::RefreshInteractionStats,
        Self::InspectAction,
        Self::ClosePreview,
        Self::DumpInteractionStats,
        Self::StartMemorySampling,
        Self::StopMemorySampling,
        Self::ToggleDamageOverlay,
        Self::Help,
        Self::PreviousBuffer,
        Self::NextBuffer,
        Self::Suspend,
        Self::FileInfo,
        Self::StoreLink,
        Self::SearchHeadings,
        Self::IsearchForward,
        Self::ToggleTree,
        Self::CancelTree,
        Self::AcceptTree,
        Self::SelectAndHideTree,
        Self::HideTree,
        Self::ShowMarks,
        Self::ToggleDrawers,
        Self::FoldChildren,
        Self::UnfoldChildren,
        Self::FoldMoreLevels,
        Self::FoldFewerLevels,
        Self::OrgEnter,
        Self::OpenLinkOtherWindow,
        Self::ToggleFold,
        Self::FoldEntry,
        Self::UnfoldEntry,
        Self::OrgCycle,
        Self::OrgShifttab,
        Self::Recenter,
        Self::RecenterOrReload,
        Self::ReloadBuffer,
        Self::UpdateModeContent,
        Self::LoadTheme,
        Self::EnableTheme,
        Self::DisableTheme,
        Self::OrgToggleLevelNumbers,
        Self::OrgCycleKeywordMarkers,
        Self::OutlineToggleIds,
        Self::SetFillColumn,
        Self::FillColumnReset,
        Self::ToggleLineWrap,
        Self::SetFrameRate,
        Self::LineWrapReset,
        Self::SurveyMode,
        Self::IsearchReverse,
        Self::IsearchCompleteWord,
        Self::ForwardChar,
        Self::BackwardChar,
        Self::ForwardWord,
        Self::BackwardWord,
        Self::BeginningOfLine,
        Self::EndOfLine,
        Self::Start,
        Self::End,
        Self::LineDown,
        Self::LineUp,
        Self::PageDown,
        Self::HalfPageDown,
        Self::HalfPageUp,
        Self::NextSibling,
        Self::PreviousSibling,
        Self::UpHeading,
        Self::NarrowToSubtreeToggle,
        Self::NarrowToSubtree,
        Self::Widen,
        Self::PopMark,
    ];

    /// The commands that only their keys run: `M-x` cannot start them
    /// (they need a key sequence, a picker or a prompt), so it does not
    /// list them, but each has a name all the same.
    #[cfg(test)]
    const KEYED: &'static [Command] = &[
        Self::Quit,
        Self::EditInEditor,
        Self::ShowFileMarks,
        Self::Execute,
        Self::NextItem,
        Self::PreviousItem,
        Self::FoldLevel(1),
        Self::MenuNext,
        Self::MenuPrevious,
        Self::MenuNextWrap,
        Self::MenuPreviousWrap,
        Self::MenuAccept,
        Self::MenuCancel,
    ];

    /// The commands only one minor mode's map binds: their names carry
    /// the mode (`find-file-toggle-root`).
    const MODAL: &'static [Command] = &[
        Self::WhichKeyPreviousPage,
        Self::WhichKeyNextPage,
        Self::WhichKeyHelp,
        Self::InputSelfInsert,
        Self::InputStart,
        Self::InputEnd,
        Self::InputBackwardChar,
        Self::InputForwardChar,
        Self::InputBackwardWord,
        Self::InputForwardWord,
        Self::InputDeleteWord,
        Self::InputCapitalizeWord,
        Self::InputLowercaseWord,
        Self::InputUppercaseWord,
        Self::InputKillLine,
        Self::InputKillAll,
        Self::InputKillBackwardWord,
        Self::InputDeleteBackward,
        Self::InputDeleteForward,
        Self::PreviewScrollUp,
        Self::PreviewScrollDown,
        Self::PreviewOpenPoint,
        Self::PreviewHover,
        Self::MouseFollowLink,
        Self::FindFileParentDirectory,
        Self::FindFileChildDirectory(1),
        Self::FindFileAnchorDirectory,
        Self::FindFileToggleRoot,
        Self::FindFileToggleHidden,
        Self::FindFilePreviousRoot,
        Self::FindFileNextRoot,
        Self::ConfirmYes,
        Self::ConfirmNo,
        Self::SurveyYes,
        Self::SurveyNo,
        Self::SurveyOther,
        Self::SurveyClear,
        Self::SurveyNextUnanswered,
        Self::SurveyPreviousUnanswered,
        Self::SelectionStart,
        Self::SelectionEnd,
    ];

    /// Every command, including the major-mode commands exposed by the loader.
    #[cfg(test)]
    pub(super) fn all() -> impl Iterator<Item = Self> {
        Self::EXECUTABLE
            .iter()
            .chain(Self::MODAL)
            .chain(Self::KEYED)
            .copied()
            .chain(crate::mode::commands().map(Self::SetMajorMode))
    }

    /// The commands `M-x` lists: the ones it can run.
    pub(super) fn named() -> impl Iterator<Item = Self> {
        Self::EXECUTABLE.iter().chain(Self::MODAL).copied()
    }

    /// The command's identity, as Emacs names a command (Emacs's own name
    /// where one exists); a major mode is its own name. Every command has
    /// one, so no match arm is missing: the compiler checks it.
    pub(super) fn identity(self) -> CommandName {
        use CommandName as Id;
        match self {
            Self::KillBuffer => Id::global("kill-buffer"),
            Self::BuryBuffer => Id::global("bury-buffer"),
            Self::ToggleFundamentalMode => Id::global("toggle-fundamental-mode"),
            Self::OrgLinkPreviewMode => Id::global("org-link-preview-mode"),
            Self::Quit => Id::global("save-buffers-kill-terminal"),
            Self::Start => Id::global("beginning-of-buffer"),
            Self::End => Id::global("end-of-buffer"),
            Self::EditInEditor => Id::global("open-in-editor"),
            Self::Execute => Id::global("execute-extended-command"),
            Self::ShowFileMarks => Id::global("consult-mark"),
            Self::IsearchCompleteWord => Id::in_mode(Mode::Isearch, "complete-word"),
            Self::IsearchReverse => Id::global("isearch-backward"),
            Self::FindDefinition => Id::global("xref-find-definitions"),
            Self::OrgAnchorBacklinks => Id::global("org-anchor-backlinks"),
            Self::FindReferences => Id::global("xref-find-references"),
            Self::ZoxideJump => Id::global("zoxide-jump"),
            Self::ZoxideProjects => Id::in_mode(Mode::Zoxide, "toggle-projects"),
            Self::OpenProjectFile => Id::global("find-project-file"),
            Self::OpenMarkedBuffer => Id::global("consult-buffers"),
            Self::SplitWindowBelow => Id::global("split-window-below"),
            Self::SplitWindowRight => Id::global("split-window-right"),
            Self::OtherWindow => Id::global("other-window"),
            Self::DeleteWindow => Id::global("delete-window"),
            Self::DeleteOtherWindows => Id::global("delete-other-windows"),
            Self::BalanceWindows => Id::global("balance-windows"),
            Self::EnlargeWindow => Id::global("enlarge-window"),
            Self::ShrinkWindow => Id::global("shrink-window"),
            Self::ShrinkWindowHorizontally => Id::global("shrink-window-horizontally"),
            Self::EnlargeWindowHorizontally => Id::global("enlarge-window-horizontally"),
            Self::ShrinkWindowIfLargerThanBuffer => {
                Id::global("shrink-window-if-larger-than-buffer")
            }
            Self::MouseDragModeLine => Id::global("mouse-drag-mode-line"),
            Self::MouseDragVerticalLine => Id::global("mouse-drag-vertical-line"),
            Self::ShowLog => Id::global("messages"),
            Self::ClosePreview => Id::global("close-preview"),
            Self::InspectAction => Id::global("inspect-action"),
            Self::InteractionStats => Id::global("interaction-stats"),
            Self::RefreshInteractionStats => Id::global("interaction-stats-refresh-or-recenter"),
            Self::DumpInteractionStats => Id::global("interaction-stats-dump"),
            Self::StartMemorySampling => Id::global("interaction-stats-memory-sampling-start"),
            Self::ToggleDamageOverlay => Id::global("toggle-damage-overlay"),
            Self::StopMemorySampling => Id::global("interaction-stats-memory-sampling-stop"),
            Self::Help => Id::global("describe-bindings"),
            Self::PreviousBuffer => Id::global("previous-buffer"),
            Self::NextBuffer => Id::global("next-buffer"),
            Self::Suspend => Id::global("suspend-frame"),
            Self::FileInfo => Id::global("file-info"),
            Self::StoreLink => Id::global("store-link"),
            Self::SearchHeadings => Id::global("consult-outline"),
            Self::IsearchForward => Id::global("isearch-forward"),
            Self::ToggleTree => Id::global("toggle-tree"),
            Self::ShowMarks => Id::global("consult-mark-ring"),
            Self::ToggleDrawers => Id::global("toggle-drawers"),
            Self::FoldChildren => Id::global("fold-children"),
            Self::UnfoldChildren => Id::global("unfold-children"),
            Self::Recenter => Id::global("recenter-top-bottom"),
            Self::RecenterOrReload => Id::global("recenter-or-reload"),
            Self::ReloadBuffer => Id::global("reload-buffer"),
            Self::UpdateModeContent => Id::global("update-mode-content"),
            Self::LoadTheme => Id::global("load-theme"),
            Self::EnableTheme => Id::global("enable-theme"),
            Self::DisableTheme => Id::global("disable-theme"),
            Self::OrgToggleLevelNumbers => Id::global("org-toggle-level-numbers"),
            Self::OrgCycleKeywordMarkers => Id::global("org-cycle-keyword-markers"),
            Self::SetFillColumn => Id::global("set-fill-column"),
            Self::FillColumnReset => Id::global("fill-column-reset"),
            Self::SetFrameRate => Id::global("set-frame-rate"),
            Self::ToggleLineWrap => Id::global("toggle-line-wrap"),
            Self::LineWrapReset => Id::global("line-wrap-reset"),
            Self::OutlineToggleIds => Id::global("outline-toggle-ids"),
            Self::ForwardChar => Id::global("forward-char"),
            Self::BackwardChar => Id::global("backward-char"),
            Self::ForwardWord => Id::global("forward-word"),
            Self::BackwardWord => Id::global("backward-word"),
            Self::BeginningOfLine => Id::global("beginning-of-line"),
            Self::EndOfLine => Id::global("end-of-line"),
            Self::LineDown => Id::global("next-line"),
            Self::LineUp => Id::global("previous-line"),
            Self::PageDown => Id::global("scroll-up-command"),
            Self::HalfPageDown => Id::global("scroll-up-half-command"),
            Self::HalfPageUp => Id::global("scroll-down-half-command"),
            Self::OrgEnter => Id::global("org-enter"),
            Self::OrgCycle => Id::global("org-cycle"),
            Self::OrgShifttab => Id::global("org-shifttab"),
            Self::NextItem => Id::global("next-item-or-heading"),
            Self::PreviousItem => Id::global("previous-item-or-heading"),
            Self::NextSibling => Id::global("outline-forward-same-level"),
            Self::PreviousSibling => Id::global("outline-backward-same-level"),
            Self::UpHeading => Id::global("outline-up-heading"),
            Self::ToggleFold => Id::global("toggle-fold"),
            Self::FoldEntry => Id::global("outline-hide-entry"),
            Self::UnfoldEntry => Id::global("outline-show-entry"),
            Self::FoldLevel(_) => Id::global("outline-show-levels"),
            Self::FoldMoreLevels => Id::global("outline-show-more-levels"),
            Self::FoldFewerLevels => Id::global("outline-show-fewer-levels"),
            Self::NarrowToSubtree => Id::global("outline-narrow-to-subtree"),
            Self::Widen => Id::global("widen"),
            Self::NarrowToSubtreeToggle => Id::global("outline-narrow-to-subtree-toggle"),
            Self::PopMark => Id::global("pop-to-mark-command"),
            Self::MenuNext => Id::global("menu-next"),
            Self::MenuPrevious => Id::global("menu-previous"),
            Self::MenuNextWrap => Id::global("menu-next-wrapping"),
            Self::MenuPreviousWrap => Id::global("menu-previous-wrapping"),
            Self::MenuAccept => Id::global("menu-accept"),
            Self::MenuCancel => Id::global("menu-cancel"),
            Self::WhichKeyPreviousPage => Id::in_mode(Mode::WhichKey, "previous-page"),
            Self::WhichKeyNextPage => Id::in_mode(Mode::WhichKey, "next-page"),
            Self::WhichKeyHelp => Id::in_mode(Mode::WhichKey, "help"),
            Self::SetMajorMode(mode) => Id::of_mode(mode.name),
            Self::CancelTree => Id::in_mode(Mode::Tree, "leave"),
            Self::AcceptTree => Id::in_mode(Mode::Tree, "accept"),
            Self::SelectAndHideTree => Id::in_mode(Mode::Tree, "select-and-hide"),
            Self::HideTree => Id::in_mode(Mode::Tree, "hide"),
            Self::InputSelfInsert => Id::in_mode(Mode::Minibuffer, "self-insert"),
            Self::InputStart => Id::in_mode(Mode::Minibuffer, "start-of-input"),
            Self::InputEnd => Id::in_mode(Mode::Minibuffer, "end-of-input"),
            Self::SelectionStart => Id::in_mode(Mode::Minibuffer, "select-first-result"),
            Self::SelectionEnd => Id::in_mode(Mode::Minibuffer, "select-last-result"),
            Self::InputBackwardChar => Id::in_mode(Mode::Minibuffer, "backward-char"),
            Self::InputForwardChar => Id::in_mode(Mode::Minibuffer, "forward-char"),
            Self::InputBackwardWord => Id::in_mode(Mode::Minibuffer, "backward-word"),
            Self::InputForwardWord => Id::in_mode(Mode::Minibuffer, "forward-word"),
            Self::InputDeleteWord => Id::in_mode(Mode::Minibuffer, "kill-word"),
            Self::InputCapitalizeWord => Id::in_mode(Mode::Minibuffer, "capitalize-word"),
            Self::InputLowercaseWord => Id::in_mode(Mode::Minibuffer, "downcase-word"),
            Self::InputUppercaseWord => Id::in_mode(Mode::Minibuffer, "upcase-word"),
            Self::InputKillLine => Id::in_mode(Mode::Minibuffer, "kill-line"),
            Self::InputKillAll => Id::in_mode(Mode::Minibuffer, "clear"),
            Self::InputKillBackwardWord => Id::in_mode(Mode::Minibuffer, "backward-kill-word"),
            Self::InputDeleteBackward => Id::in_mode(Mode::Minibuffer, "delete-backward-char"),
            Self::PreviewScrollUp => Id::in_mode(Mode::Minibuffer, "preview-scroll-up"),
            Self::PreviewScrollDown => Id::in_mode(Mode::Minibuffer, "preview-scroll-down"),
            Self::MouseFollowLink => Id::global("mouse-follow-link"),
            Self::OpenLinkOtherWindow => Id::global("open-link-other-window"),
            Self::PreviewHover => Id::in_mode(Mode::Minibuffer, "preview-hover"),
            Self::PreviewOpenPoint => Id::in_mode(Mode::Minibuffer, "preview-open-point"),
            Self::InputDeleteForward => Id::in_mode(Mode::Minibuffer, "delete-forward-char"),
            Self::PickerMode => Id::global("picker-mode"),
            Self::PickerToggleSelection => Id::in_mode(Mode::Picker, "toggle-selection"),
            Self::PickerCollectFile => Id::in_mode(Mode::Picker, "collect-file"),
            Self::PickerClearSelection => Id::in_mode(Mode::Picker, "clear-selection"),
            Self::PickerReviewSelection => Id::in_mode(Mode::Picker, "review-selection"),
            Self::PickerAccept => Id::in_mode(Mode::Picker, "accept"),
            Self::PickerCancel => Id::in_mode(Mode::Picker, "cancel"),
            Self::EntrySearch => Id::global("directory-search"),
            Self::EntryNextMatch => Id::global("directory-next-match"),
            Self::EntryPreviousMatch => Id::global("directory-previous-match"),
            Self::EntrySelectRow => Id::global("directory-select-row"),
            Self::EntryParent => Id::global("directory-parent"),
            Self::EntryToggleRoot => Id::in_mode(Mode::EntrySearch, "toggle-root"),
            Self::EntryRefresh => Id::global("directory-refresh"),
            Self::EntryHidden => Id::global("directory-toggle-hidden"),
            Self::EntryIgnore => Id::global("directory-toggle-ignore"),
            Self::EntryContentScope => Id::in_mode(Mode::EntrySearch, "content-scope"),
            Self::EntryContentView => Id::in_mode(Mode::EntrySearch, "content-view"),
            Self::FindFileParentDirectory => Id::in_mode(Mode::FindFile, "parent-directory"),
            Self::FindFileChildDirectory(_) => Id::in_mode(Mode::FindFile, "child-directory"),
            Self::FindFileAnchorDirectory => Id::in_mode(Mode::FindFile, "file-directory"),
            Self::FindFileToggleRoot => Id::in_mode(Mode::FindFile, "toggle-root"),
            Self::FindFileToggleHidden => Id::in_mode(Mode::FindFile, "toggle-hidden"),
            Self::FindFilePreviousRoot => Id::in_mode(Mode::FindFile, "previous-root"),
            Self::FindFileNextRoot => Id::in_mode(Mode::FindFile, "next-root"),
            Self::ConfirmYes => Id::in_mode(Mode::Confirm, "yes"),
            Self::ConfirmNo => Id::in_mode(Mode::Confirm, "no"),
            Self::SurveyMode => Id::global("survey-mode"),
            Self::SurveyYes => Id::in_mode(Mode::Survey, "yes"),
            Self::SurveyNo => Id::in_mode(Mode::Survey, "no"),
            Self::SurveyOther => Id::in_mode(Mode::Survey, "other"),
            Self::SurveyClear => Id::in_mode(Mode::Survey, "clear"),
            Self::SurveyNextUnanswered => Id::in_mode(Mode::Survey, "next-unanswered"),
            Self::SurveyPreviousUnanswered => Id::in_mode(Mode::Survey, "previous-unanswered"),
        }
    }

    /// The commands of `core/survey-mode`, and the command that toggles it.
    pub(super) fn is_survey(self) -> bool {
        matches!(
            self,
            Self::SurveyMode
                | Self::SurveyYes
                | Self::SurveyNo
                | Self::SurveyOther
                | Self::SurveyClear
                | Self::SurveyNextUnanswered
                | Self::SurveyPreviousUnanswered
        )
    }

    /// Focus and visibility actions owned by the shared companion interface.
    pub(super) fn companion_action(self) -> bool {
        matches!(
            self,
            Self::ToggleTree
                | Self::CancelTree
                | Self::AcceptTree
                | Self::SelectAndHideTree
                | Self::HideTree
        )
    }

    /// Commands that arrange, select or resize the frame's windows.
    pub(super) fn is_window_command(self) -> bool {
        matches!(
            self,
            Self::SplitWindowBelow
                | Self::SplitWindowRight
                | Self::OtherWindow
                | Self::DeleteWindow
                | Self::DeleteOtherWindows
                | Self::BalanceWindows
                | Self::EnlargeWindow
                | Self::ShrinkWindow
                | Self::ShrinkWindowHorizontally
                | Self::EnlargeWindowHorizontally
                | Self::ShrinkWindowIfLargerThanBuffer
                | Self::MouseDragModeLine
                | Self::MouseDragVerticalLine
        )
    }

    pub(super) fn folds_contents(self) -> bool {
        matches!(
            self,
            Self::FoldChildren
                | Self::UnfoldChildren
                | Self::FoldLevel(_)
                | Self::FoldMoreLevels
                | Self::FoldFewerLevels
        )
    }

    /// Commands that change the session's heading display (see
    /// `render::HeadingDisplay`): every buffer restyles when it is shown.
    pub(super) fn changes_heading_display(self) -> bool {
        matches!(
            self,
            Self::OrgToggleLevelNumbers | Self::OrgCycleKeywordMarkers | Self::OutlineToggleIds
        )
    }

    /// Commands that set the buffer's own fill column (see
    /// `fill_column::dispatch`).
    pub(super) fn changes_fill_column(self) -> bool {
        matches!(self, Self::SetFillColumn | Self::FillColumnReset)
    }

    pub(super) fn changes_line_wrap(self) -> bool {
        matches!(self, Self::ToggleLineWrap | Self::LineWrapReset)
    }

    /// Commands that change what the window shows of its buffer: its folds,
    /// its drawers or its narrowing. While a large document is still being
    /// rendered in the background, such a command waits for that render
    /// rather than act on the view it replaces (see `run_visibility_command`
    /// in `src/tui.rs`).
    pub(super) fn changes_visibility(self) -> bool {
        matches!(
            self,
            Self::ForwardChar
                | Self::BackwardChar
                | Self::ForwardWord
                | Self::BackwardWord
                | Self::BeginningOfLine
                | Self::EndOfLine
                | Self::ToggleDrawers
                | Self::FoldChildren
                | Self::UnfoldChildren
                | Self::ToggleFold
                | Self::FoldEntry
                | Self::UnfoldEntry
                | Self::OrgCycle
                | Self::OrgShifttab
                | Self::FoldLevel(_)
                | Self::FoldMoreLevels
                | Self::FoldFewerLevels
                | Self::NarrowToSubtree
                | Self::Widen
                | Self::NarrowToSubtreeToggle
                | Self::PopMark
        )
    }
}

/// Identity of the live interpretation and window which invoked M-x.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct CommandOwner {
    pub window: super::window::WindowRef,
    pub runtime: Option<super::buffer_store::RuntimeId>,
}

/// Immutable eligibility facts of the owner invoking a command. The palette's
/// own minibuffer is deliberately absent: it cannot grant its origin a capability.
pub(super) struct CommandContext {
    pub mode: &'static MajorMode,
    pub owner: Option<CommandOwner>,
    pub entries_live: bool,
    pub picker_active: bool,
    pub pick_invocation: bool,
    pub zoxide_active: bool,
    pub tree_focused: bool,
    pub tree_visible: bool,
    pub narrowed: bool,
    pub survey_active: bool,
    pub survey_readable: bool,
    pub survey_writable: bool,
    pub update_supported: bool,
    pub reload_supported: bool,
    pub link_supported: bool,
    pub anchor_supported: bool,
    pub link_preview_supported: bool,
    pub explicit_preview: bool,
    pub editor_supported: bool,
    pub info_supported: bool,
    pub multiple_windows: bool,
    pub can_split: bool,
    pub window_input: bool,
    pub native_search: Option<Mode>,
}

impl CommandContext {
    pub(super) fn for_mode(mode: &'static MajorMode) -> Self {
        Self {
            mode,
            owner: None,
            entries_live: false,
            picker_active: false,
            pick_invocation: false,
            zoxide_active: false,
            tree_focused: false,
            tree_visible: false,
            narrowed: false,
            survey_active: false,
            survey_readable: mode.survey().is_some() && !mode.is_special(),
            survey_writable: mode.survey().is_some() && !mode.is_special(),
            update_supported: false,
            reload_supported: !mode.is_special(),
            link_supported: !mode.is_special(),
            anchor_supported: false,
            link_preview_supported: false,
            explicit_preview: false,
            editor_supported: !mode.is_special(),
            info_supported: !mode.is_special(),
            multiple_windows: false,
            can_split: false,
            window_input: true,
            native_search: None,
        }
    }
}

impl Command {
    /// Standalone pickers retain their entry owner until acceptance or cancellation.
    /// Raw key/pointer dispatch and named-command eligibility share this policy;
    /// this question does not require the key payload or an overlay origin.
    pub(super) fn standalone_pick_allowed(self) -> bool {
        matches!(
            self,
            Self::Quit
                | Self::Suspend
                | Self::Execute
                | Self::ZoxideJump
                | Self::ZoxideProjects
                | Self::KillBuffer
                | Self::BuryBuffer
                | Self::LoadTheme
                | Self::EnableTheme
                | Self::DisableTheme
                | Self::Start
                | Self::End
                | Self::LineDown
                | Self::LineUp
                | Self::PageDown
                | Self::HalfPageDown
                | Self::HalfPageUp
                | Self::MenuNext
                | Self::MenuPrevious
                | Self::MenuNextWrap
                | Self::MenuPreviousWrap
                | Self::MenuAccept
                | Self::MenuCancel
                | Self::SelectionStart
                | Self::SelectionEnd
                | Self::InputSelfInsert
                | Self::InputStart
                | Self::InputEnd
                | Self::InputBackwardChar
                | Self::InputForwardChar
                | Self::InputBackwardWord
                | Self::InputForwardWord
                | Self::InputDeleteWord
                | Self::InputCapitalizeWord
                | Self::InputLowercaseWord
                | Self::InputUppercaseWord
                | Self::InputKillLine
                | Self::InputKillAll
                | Self::InputKillBackwardWord
                | Self::InputDeleteBackward
                | Self::InputDeleteForward
                | Self::PreviewScrollUp
                | Self::PreviewScrollDown
                | Self::PickerToggleSelection
                | Self::PickerCollectFile
                | Self::PickerClearSelection
                | Self::PickerReviewSelection
                | Self::PickerAccept
                | Self::PickerCancel
                | Self::EntrySearch
                | Self::EntryNextMatch
                | Self::EntryPreviousMatch
                | Self::EntrySelectRow
                | Self::EntryParent
                | Self::EntryToggleRoot
                | Self::EntryRefresh
                | Self::EntryHidden
                | Self::EntryIgnore
                | Self::EntryContentScope
                | Self::EntryContentView
                | Self::ConfirmYes
                | Self::ConfirmNo
        )
    }

    /// Whether this named operation is supported by its invocation owner.
    /// Exhaustive command metadata keeps new commands from inheriting a blanket
    /// global permission. This asks pure facts, independently of key bindings.
    pub(super) fn available(self, context: &CommandContext) -> bool {
        if context.pick_invocation && !self.standalone_pick_allowed() {
            return false;
        }
        let mode = context.mode;
        let entries = context.entries_live && mode.entries().is_some();
        let search = context.native_search.is_some();
        let ordinary = context.window_input && !entries;
        let document = ordinary && mode.document().is_some();
        let outline = ordinary && (mode.document().is_some() || mode.symbols().is_some());
        match self {
            Self::SetMajorMode(target) => {
                context.window_input && (target.entries().is_some() || !mode.is_special())
            }
            Self::KillBuffer
            | Self::BuryBuffer
            | Self::OpenProjectFile
            | Self::OpenMarkedBuffer
            | Self::ShowLog
            | Self::InteractionStats
            | Self::DumpInteractionStats
            | Self::StartMemorySampling
            | Self::StopMemorySampling
            | Self::ToggleDamageOverlay
            | Self::Help
            | Self::Suspend
            | Self::LoadTheme
            | Self::EnableTheme
            | Self::DisableTheme
            | Self::SetFrameRate
            | Self::Quit => true,
            Self::RefreshInteractionStats => {
                mode.generator()
                    .and_then(|generator| generator.refresh_command())
                    == Some(self)
            }
            Self::Execute => context.window_input || search,
            Self::ZoxideJump => context.window_input,
            Self::ZoxideProjects => context.zoxide_active,
            Self::PickerMode => context.window_input && context.entries_live,
            Self::PickerAccept | Self::PickerCancel => context.pick_invocation,
            Self::PickerToggleSelection
            | Self::PickerCollectFile
            | Self::PickerClearSelection
            | Self::PickerReviewSelection => {
                context.window_input && context.entries_live && context.picker_active
            }
            Self::EntrySearch
            | Self::EntryNextMatch
            | Self::EntryPreviousMatch
            | Self::EntryParent
            | Self::EntryToggleRoot
            | Self::EntryRefresh
            | Self::EntryHidden
            | Self::EntryIgnore
            | Self::EntryContentScope
            | Self::EntryContentView => context.window_input && entries,
            Self::IsearchCompleteWord => context.native_search == Some(Mode::Isearch),
            Self::IsearchForward | Self::IsearchReverse => context.window_input || search,
            Self::SearchHeadings => {
                context.window_input && (entries || outline)
                    || context.native_search == Some(Mode::HeadingSearch)
            }
            Self::OrgAnchorBacklinks => ordinary && context.anchor_supported,
            Self::FindDefinition | Self::FindReferences => {
                ordinary
                    && mode.document().is_none()
                    && crate::xref::available(
                        mode,
                        if self == Self::FindDefinition {
                            crate::xref::Search::Definitions
                        } else {
                            crate::xref::Search::References
                        },
                    )
            }
            Self::ToggleTree
            | Self::NextSibling
            | Self::PreviousSibling
            | Self::UpHeading
            | Self::ToggleFold
            | Self::FoldEntry
            | Self::UnfoldEntry
            | Self::FoldLevel(_)
            | Self::FoldMoreLevels
            | Self::FoldFewerLevels
            | Self::FoldChildren
            | Self::UnfoldChildren
            | Self::NarrowToSubtree
            | Self::NarrowToSubtreeToggle => outline,
            Self::CancelTree | Self::AcceptTree => outline && context.tree_focused,
            Self::SelectAndHideTree | Self::HideTree => outline && context.tree_visible,
            Self::OrgCycle | Self::OrgShifttab | Self::NextItem | Self::PreviousItem => {
                document && mode.elements().is_some()
            }
            Self::ToggleDrawers | Self::OrgCycleKeywordMarkers | Self::OutlineToggleIds => {
                document && mode.org_source()
            }
            Self::OrgToggleLevelNumbers => document,
            Self::SetFillColumn | Self::FillColumnReset => document,
            Self::ToggleLineWrap | Self::LineWrapReset => {
                ordinary && mode.document().is_none() && mode.row_projection().configurable_wrap()
            }
            Self::Widen => ordinary && context.narrowed,
            Self::SurveyMode => document && (context.survey_readable || context.survey_active),
            Self::SurveyYes | Self::SurveyNo | Self::SurveyOther | Self::SurveyClear => {
                document && context.survey_active && context.survey_writable
            }
            Self::SurveyNextUnanswered | Self::SurveyPreviousUnanswered => {
                document && context.survey_active && context.survey_readable
            }
            Self::UpdateModeContent => ordinary && context.update_supported,
            Self::ToggleFundamentalMode => ordinary && !mode.is_special(),
            Self::ClosePreview => ordinary && context.explicit_preview,
            Self::InspectAction => ordinary && mode.actions().is_some(),
            Self::OrgLinkPreviewMode => ordinary && context.link_preview_supported,
            Self::ReloadBuffer => ordinary && !mode.is_special() && context.reload_supported,
            Self::EditInEditor => ordinary && !mode.is_special() && context.editor_supported,
            Self::StoreLink => ordinary && !mode.is_special() && context.link_supported,
            Self::FileInfo => ordinary && !mode.is_special() && context.info_supported,
            Self::OrgEnter
            | Self::OpenLinkOtherWindow
            | Self::ShowMarks
            | Self::ShowFileMarks
            | Self::PopMark
            | Self::ForwardChar
            | Self::BackwardChar
            | Self::ForwardWord
            | Self::BackwardWord
            | Self::BeginningOfLine
            | Self::EndOfLine => ordinary,
            Self::Start | Self::End => context.window_input,
            Self::SelectionStart
            | Self::SelectionEnd
            | Self::MenuNext
            | Self::MenuPrevious
            | Self::MenuNextWrap
            | Self::MenuPreviousWrap
            | Self::MenuAccept => context.window_input && entries || search,
            Self::Recenter => ordinary || search,
            Self::RecenterOrReload => ordinary,
            Self::PageDown | Self::HalfPageDown | Self::HalfPageUp => {
                context.window_input || search
            }
            Self::LineDown | Self::LineUp | Self::PreviousBuffer | Self::NextBuffer => {
                context.window_input
            }
            Self::SplitWindowBelow | Self::SplitWindowRight => {
                context.window_input && context.can_split
            }
            Self::OtherWindow
            | Self::DeleteWindow
            | Self::DeleteOtherWindows
            | Self::BalanceWindows
            | Self::EnlargeWindow
            | Self::ShrinkWindow
            | Self::ShrinkWindowHorizontally
            | Self::EnlargeWindowHorizontally
            | Self::ShrinkWindowIfLargerThanBuffer => {
                context.window_input && context.multiple_windows
            }
            Self::MenuCancel
            | Self::InputStart
            | Self::InputEnd
            | Self::InputBackwardChar
            | Self::InputForwardChar
            | Self::InputBackwardWord
            | Self::InputForwardWord
            | Self::InputDeleteWord
            | Self::InputCapitalizeWord
            | Self::InputLowercaseWord
            | Self::InputUppercaseWord
            | Self::InputKillLine
            | Self::InputKillAll
            | Self::InputKillBackwardWord
            | Self::InputDeleteBackward
            | Self::InputDeleteForward => search,
            // These require a pointer event, a key payload or a live overlay.
            // M-x cannot restore an overlay it replaces, nor invent that input.
            Self::MouseFollowLink
            | Self::MouseDragVerticalLine
            | Self::MouseDragModeLine
            | Self::WhichKeyPreviousPage
            | Self::WhichKeyNextPage
            | Self::WhichKeyHelp
            | Self::EntrySelectRow
            | Self::InputSelfInsert
            | Self::PreviewScrollUp
            | Self::PreviewScrollDown
            | Self::PreviewOpenPoint
            | Self::PreviewHover
            | Self::FindFileParentDirectory
            | Self::FindFileChildDirectory(_)
            | Self::FindFileAnchorDirectory
            | Self::FindFileToggleRoot
            | Self::FindFileToggleHidden
            | Self::FindFilePreviousRoot
            | Self::FindFileNextRoot
            | Self::ConfirmYes
            | Self::ConfirmNo => false,
        }
    }
}

/// A key as Emacs writes it, such as `C-n` or `M-x`.
pub(super) fn key_label(key: KeyEvent) -> String {
    KeyChord::from(key).label()
}

fn modifier_label(modifiers: KeyModifiers) -> String {
    let mut out = String::new();
    if modifiers.contains(KeyModifiers::CONTROL) {
        out.push_str("C-");
    }
    if modifiers.contains(KeyModifiers::ALT) {
        out.push_str("M-");
    }
    if modifiers.contains(KeyModifiers::SHIFT) {
        out.push_str("S-");
    }
    if modifiers.contains(KeyModifiers::SUPER) {
        out.push_str("s-");
    }
    if modifiers.contains(KeyModifiers::HYPER) {
        out.push_str("H-");
    }
    out
}

/// Decoded pointer gesture in the same modifier notation as binding descriptions.
pub(super) fn mouse_label(mouse: MouseEvent) -> String {
    let mut out = modifier_label(chord_modifiers(mouse.modifiers));
    let button = |button| match button {
        MouseButton::Left => 1,
        MouseButton::Middle => 2,
        MouseButton::Right => 3,
    };
    let gesture = match mouse.kind {
        MouseEventKind::Down(value) => format!("<down-mouse-{}>", button(value)),
        MouseEventKind::Up(value) => format!("<mouse-{}>", button(value)),
        MouseEventKind::Drag(value) => format!("<drag-mouse-{}>", button(value)),
        MouseEventKind::Moved => "<mouse-motion>".into(),
        MouseEventKind::ScrollUp => "<wheel-up>".into(),
        MouseEventKind::ScrollDown => "<wheel-down>".into(),
        MouseEventKind::ScrollLeft => "<wheel-left>".into(),
        MouseEventKind::ScrollRight => "<wheel-right>".into(),
    };
    out.push_str(&gesture);
    out
}

impl KeyChord {
    fn label(self) -> String {
        let mut out = modifier_label(self.modifiers);
        let code = match self.key {
            ChordKey::Key(code) => code,
            ChordKey::Area(PointerArea::PreviewHost) => {
                out.push_str("<preview-host>");
                return out;
            }
            ChordKey::Area(PointerArea::PreparedAction) => {
                out.push_str("<prepared-action>");
                return out;
            }
            ChordKey::Area(PointerArea::DocumentAnchor) => {
                out.push_str("<document-anchor>");
                return out;
            }
            ChordKey::Area(PointerArea::DocumentLink) => {
                out.push_str("<document-link>");
                return out;
            }
            ChordKey::Area(PointerArea::OutlineTree) => {
                out.push_str("<outline-tree>");
                return out;
            }
            ChordKey::Area(PointerArea::VerticalLine) => {
                out.push_str("<vertical-line>");
                return out;
            }
            ChordKey::Area(PointerArea::ModeLine) => {
                out.push_str("<mode-line>");
                return out;
            }
            ChordKey::Area(PointerArea::PreviewContent) => {
                out.push_str("<picker-preview>");
                return out;
            }
            ChordKey::Area(PointerArea::DirectoryRow) => {
                out.push_str("<directory-row>");
                return out;
            }
            ChordKey::Area(PointerArea::ModelineFilename) => {
                out.push_str("<modeline-filename>");
                return out;
            }
            ChordKey::MouseMotion => {
                out.push_str("<mouse-motion>");
                return out;
            }
            ChordKey::WheelUp => {
                out.push_str("<wheel-up>");
                return out;
            }
            ChordKey::WheelDown => {
                out.push_str("<wheel-down>");
                return out;
            }
            ChordKey::Paste => {
                out.push_str("<paste>");
                return out;
            }
            ChordKey::DownMouse(button) => {
                out.push_str(&format!("<down-mouse-{button}>"));
                return out;
            }
        };
        let name = match code {
            KeyCode::Char(' ') => "SPC",
            KeyCode::Char(ch) => {
                out.push(ch);
                return out;
            }
            KeyCode::Enter => "RET",
            KeyCode::Esc => "ESC",
            KeyCode::Tab => "TAB",
            KeyCode::Backspace => "DEL",
            KeyCode::BackTab => "<backtab>",
            KeyCode::Up => "<up>",
            KeyCode::Down => "<down>",
            KeyCode::Left => "<left>",
            KeyCode::Right => "<right>",
            KeyCode::Home => "<home>",
            KeyCode::End => "<end>",
            KeyCode::PageUp => "<prior>",
            KeyCode::PageDown => "<next>",
            KeyCode::F(number) => {
                out.push_str(&format!("<f{number}>"));
                return out;
            }
            KeyCode::Insert => "<insert>",
            KeyCode::Delete => "<delete>",
            KeyCode::Null => "C-@",
            KeyCode::CapsLock => "<caps-lock>",
            KeyCode::ScrollLock => "<scroll-lock>",
            KeyCode::NumLock => "<num-lock>",
            KeyCode::PrintScreen => "<print>",
            KeyCode::Pause => "<pause>",
            KeyCode::Menu => "<menu>",
            KeyCode::KeypadBegin => "<kp-begin>",
            KeyCode::Media(_) => "<media>",
            KeyCode::Modifier(_) => "<modifier>",
        };
        out.push_str(name);
        out
    }
}

/// The order key sequences are listed in: shorter sequences first, then
/// shorter keys (`k` before `<down>`), then by label.
pub(super) fn key_order(left: &str, right: &str) -> std::cmp::Ordering {
    let rank = |keys: &str| (keys.split(' ').count(), keys.len());
    rank(left).cmp(&rank(right)).then_with(|| left.cmp(right))
}

#[cfg(test)]
impl KeyChord {
    /// The key event that presses this chord; tests feed bindings back.
    fn key_event(self) -> KeyEvent {
        let ChordKey::Key(code) = self.key else {
            panic!("{self:?} is not a key");
        };
        KeyEvent::new(code, self.modifiers)
    }
}

#[cfg(test)]
fn plain(ch: char) -> KeyChord {
    KeyChord {
        key: ChordKey::Key(KeyCode::Char(ch)),
        modifiers: KeyModifiers::NONE,
    }
}

/// Emacs-style key sequence notation, such as `C-x C-s` or `M-<left>`.
pub(super) fn kbd(spec: &str) -> Result<Vec<KeyChord>, String> {
    let keys: Vec<_> = spec
        .split_whitespace()
        .map(parse_chord)
        .collect::<Result<_, _>>()?;
    if keys.is_empty() {
        return Err("empty key sequence".into());
    }
    Ok(keys)
}

fn parse_chord(token: &str) -> Result<KeyChord, String> {
    let mut rest = token;
    let mut modifiers = KeyModifiers::NONE;
    while let Some((prefix, tail)) = rest.split_once('-') {
        let modifier = match prefix {
            "C" | "Ctrl" => KeyModifiers::CONTROL,
            "M" | "Meta" | "A" | "Alt" => KeyModifiers::ALT,
            "S" | "Shift" => KeyModifiers::SHIFT,
            "s" | "Super" => KeyModifiers::SUPER,
            "H" | "Hyper" => KeyModifiers::HYPER,
            _ => break,
        };
        modifiers |= modifier;
        rest = tail;
    }
    let name = rest
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(rest);
    let lower = name.to_ascii_lowercase();
    if lower == "preview-host" {
        return Ok(KeyChord {
            key: ChordKey::Area(PointerArea::PreviewHost),
            modifiers,
        });
    }
    if lower == "prepared-action" {
        return Ok(KeyChord {
            key: ChordKey::Area(PointerArea::PreparedAction),
            modifiers,
        });
    }
    if lower == "document-anchor" {
        return Ok(KeyChord {
            key: ChordKey::Area(PointerArea::DocumentAnchor),
            modifiers,
        });
    }
    if lower == "document-link" {
        return Ok(KeyChord {
            key: ChordKey::Area(PointerArea::DocumentLink),
            modifiers,
        });
    }
    if lower == "outline-tree" {
        return Ok(KeyChord {
            key: ChordKey::Area(PointerArea::OutlineTree),
            modifiers,
        });
    }
    if lower == "vertical-line" {
        return Ok(KeyChord {
            key: ChordKey::Area(PointerArea::VerticalLine),
            modifiers,
        });
    }
    if lower == "mode-line" {
        return Ok(KeyChord {
            key: ChordKey::Area(PointerArea::ModeLine),
            modifiers,
        });
    }
    if lower == "picker-preview" {
        return Ok(KeyChord {
            key: ChordKey::Area(PointerArea::PreviewContent),
            modifiers,
        });
    }
    if lower == "directory-row" {
        return Ok(KeyChord {
            key: ChordKey::Area(PointerArea::DirectoryRow),
            modifiers,
        });
    }
    if lower == "modeline-filename" {
        return Ok(KeyChord {
            key: ChordKey::Area(PointerArea::ModelineFilename),
            modifiers,
        });
    }
    if lower == "mouse-motion" {
        return Ok(KeyChord {
            key: ChordKey::MouseMotion,
            modifiers,
        });
    }
    if matches!(lower.as_str(), "wheel-up" | "wheel-down") {
        return Ok(KeyChord {
            key: if lower == "wheel-up" {
                ChordKey::WheelUp
            } else {
                ChordKey::WheelDown
            },
            modifiers,
        });
    }
    if lower == "paste" {
        return Ok(KeyChord {
            key: ChordKey::Paste,
            modifiers,
        });
    }
    if let Some(button) = lower
        .strip_prefix("down-mouse-")
        .and_then(|button| button.parse::<u8>().ok())
        .filter(|button| (1..=3).contains(button))
    {
        return Ok(KeyChord {
            key: ChordKey::DownMouse(button),
            modifiers,
        });
    }
    let code = match lower.as_str() {
        "spc" | "space" => KeyCode::Char(' '),
        "ret" | "return" | "enter" => KeyCode::Enter,
        "tab" => KeyCode::Tab,
        "backtab" | "iso-lefttab" => KeyCode::BackTab,
        "esc" | "escape" => KeyCode::Esc,
        "del" | "backspace" => KeyCode::Backspace,
        "delete" => KeyCode::Delete,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "prior" | "pageup" => KeyCode::PageUp,
        "next" | "pagedown" => KeyCode::PageDown,
        _ => {
            if let Some(number) = name.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
                KeyCode::F(number)
            } else {
                let mut chars = name.chars();
                match (chars.next(), chars.next()) {
                    (Some(ch), None) => KeyCode::Char(ch),
                    _ => return Err(format!("unknown key {token:?}")),
                }
            }
        }
    };
    Ok(KeyChord {
        key: ChordKey::Key(code),
        modifiers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mode::{FUNDAMENTAL_MODE, LOG_MODE, MARKDOWN_MODE, ORG_MODE, RUST_MODE};

    #[test]
    fn resolved_keyboard_sequence_preserves_prefix_and_explicit_truncation() {
        let mut map = Keymap::default();
        map.bind_kbd("C-x C-f", Command::Start).unwrap();
        map.bind_kbd("a b c d e f g h i j", Command::End).unwrap();
        let control = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL);
        assert_eq!(map.feed(control('x')), Resolution::Prefix);
        assert_eq!(map.last_key_sequence(), None);
        assert_eq!(map.feed(control('f')), Resolution::Command(Command::Start));
        let sequence = map.last_key_sequence().unwrap();
        assert_eq!((sequence.len, sequence.total), (2, 2));
        assert_eq!(sequence.keys[..sequence.len], [control('x'), control('f')]);
        let description = sequence.keys[..sequence.len]
            .iter()
            .map(|key| KeyChord::from(*key).label())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(description, "C-x C-f");
        for ch in "abcdefghij".chars() {
            map.feed(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let sequence = map.last_key_sequence().unwrap();
        assert_eq!((sequence.len, sequence.total), (8, 10));
        assert_eq!(
            sequence.keys.map(|key| key.code),
            ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h'].map(KeyCode::Char)
        );
        map.cancel();
        assert_eq!(map.last_key_sequence(), None);
        map.feed(control('x'));
        assert_eq!(map.last_key_sequence(), None);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE)),
            Resolution::Undefined
        );
        assert_eq!(map.last_key_sequence(), None);
    }

    #[test]
    fn resolved_keyboard_sequence_does_not_invent_paste_or_pointer_keys() {
        let mut map = Keymap::document_defaults();
        map.set_modes(&ORG_MODE, &[Mode::EntrySearch], &[]);
        let key = KeyEvent::new(KeyCode::Char('~'), KeyModifiers::NONE);
        map.feed(key);
        let sequence = map.last_key_sequence().unwrap();
        assert_eq!(
            (sequence.len, sequence.total, sequence.keys[0]),
            (1, 1, key)
        );
        map.override_command(KeyEvent::new(KeyCode::Char('-'), KeyModifiers::ALT));
        assert_eq!(map.last_key_sequence().unwrap().total, 1);
        assert_eq!(
            map.feed_paste(),
            Resolution::Command(Command::InputSelfInsert)
        );
        assert_eq!(map.last_key_sequence(), None);
        map.mouse_command(
            PointerArea::PreparedAction,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 1,
                row: 1,
                modifiers: KeyModifiers::NONE,
            },
        );
        assert_eq!(map.last_key_sequence(), None);
    }

    #[test]
    fn resolution_evidence_records_winning_map_and_complete_prefix() {
        let mut map = Keymap::default();
        let key = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
        map.bind_kbd("j", Command::LineDown).unwrap();
        map.bind_kbd_in(Scope::Major(ORG_MODE.name), "j", Command::LineUp)
            .unwrap();
        map.bind_kbd_in(Scope::Minor(Mode::Isearch), "j", Command::IsearchForward)
            .unwrap();
        map.bind_kbd_in(Scope::Major(ORG_MODE.name), "g j", Command::End)
            .unwrap();
        map.set_modes(&ORG_MODE, &[Mode::Isearch], &[]);
        assert_eq!(
            map.feed(key('j')),
            Resolution::Command(Command::IsearchForward)
        );
        assert_eq!(
            map.last_resolution(),
            Some(ResolutionEvidence {
                map: ResolvedMap::Scope(Scope::Minor(Mode::Isearch)),
                sequence_len: 1
            })
        );
        // A pure help/eligibility query cannot replace the admitted evidence.
        map.resolve_single(key('g'));
        assert_eq!(
            map.last_resolution().unwrap().map,
            ResolvedMap::Scope(Scope::Minor(Mode::Isearch))
        );
        map.set_modes(&ORG_MODE, &[], &[]);
        assert_eq!(map.last_resolution(), None);
        assert_eq!(map.feed(key('j')), Resolution::Command(Command::LineUp));
        assert_eq!(
            map.last_resolution().unwrap().map,
            ResolvedMap::Scope(Scope::Major(ORG_MODE.name))
        );
        assert_eq!(map.feed(key('g')), Resolution::Prefix);
        assert_eq!(map.last_resolution(), None);
        assert_eq!(map.feed(key('j')), Resolution::Command(Command::End));
        assert_eq!(
            map.last_resolution(),
            Some(ResolutionEvidence {
                map: ResolvedMap::Scope(Scope::Major(ORG_MODE.name)),
                sequence_len: 2
            })
        );
        map.cancel();
        assert_eq!(map.last_resolution(), None);
        map.set_modes(&FUNDAMENTAL_MODE, &[], &[]);
        assert_eq!(map.feed(key('j')), Resolution::Command(Command::LineDown));
        assert_eq!(
            map.last_resolution().unwrap().map,
            ResolvedMap::Scope(Scope::Global)
        );
        assert_eq!(map.feed(key('z')), Resolution::Unbound);
        assert_eq!(map.last_resolution(), None);
        map.set_modes(&ORG_MODE, &[Mode::Confirm], &[]);
        assert_eq!(map.feed(key('j')), Resolution::Unbound);
        assert_eq!(map.last_resolution(), None);
    }

    #[test]
    fn fallback_override_and_failed_prefix_evidence_never_reuse_a_map() {
        let mut map = Keymap::default();
        map.set_typing_command(Mode::EntrySearch, Some(Command::InputSelfInsert));
        let key = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
        map.bind_kbd("g j", Command::End).unwrap();
        map.bind_kbd_in(Scope::Override, "M--", Command::Quit)
            .unwrap();
        map.set_modes(&ORG_MODE, &[Mode::EntrySearch], &[]);
        assert_eq!(
            map.feed(key('a')),
            Resolution::Command(Command::InputSelfInsert)
        );
        assert_eq!(
            map.resolve_single_with_evidence(key('b')),
            (
                Resolution::Command(Command::InputSelfInsert),
                Some(ResolutionEvidence {
                    map: ResolvedMap::Fallback(Mode::EntrySearch),
                    sequence_len: 1
                })
            )
        );
        assert_eq!(
            map.last_resolution().unwrap().map,
            ResolvedMap::Fallback(Mode::EntrySearch)
        );
        assert_eq!(map.feed(key('g')), Resolution::Prefix);
        assert_eq!(map.last_resolution(), None);
        assert_eq!(map.feed(key('z')), Resolution::Undefined);
        assert_eq!(map.last_resolution(), None);
        assert_eq!(map.feed(key('g')), Resolution::Prefix);
        assert_eq!(
            map.override_command(KeyEvent::new(KeyCode::Char('-'), KeyModifiers::ALT)),
            Some(Command::Quit)
        );
        assert_eq!(
            map.last_resolution(),
            Some(ResolutionEvidence {
                map: ResolvedMap::Scope(Scope::Override),
                sequence_len: 1
            })
        );
        assert_eq!(map.override_command(key('x')), None);
        assert_eq!(map.last_resolution(), None);
    }

    #[test]
    fn warmed_resolution_evidence_and_explicit_pointer_queries_allocate_nothing() {
        let mut map = Keymap::document_defaults();
        map.bind_kbd_in(
            Scope::Major(ORG_MODE.name),
            "<prepared-action> <down-mouse-1>",
            Command::Start,
        )
        .unwrap();
        map.set_modes(&FUNDAMENTAL_MODE, &[], &[]);
        let key = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
        map.feed(key('g'));
        map.feed(key('s'));
        let mouse = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        };
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert_eq!(map.feed(key('g')), Resolution::Prefix);
                assert_eq!(map.feed(key('s')), Resolution::Command(Command::Start));
                assert_eq!(map.last_resolution().unwrap().sequence_len, 2);
                assert_eq!(map.last_key_sequence().unwrap().total, 2);
                let (_, evidence) = map
                    .mouse_resolution_for(&ORG_MODE, &[], PointerArea::PreparedAction, mouse)
                    .unwrap();
                assert_eq!(
                    evidence.map,
                    ResolvedMap::Scope(Scope::Major(ORG_MODE.name))
                );
                assert_eq!(map.last_resolution().unwrap().sequence_len, 2);
                assert_eq!(
                    map.mouse_command(PointerArea::PreparedAction, mouse),
                    Some(Command::InspectAction)
                );
                assert_eq!(
                    map.last_resolution().unwrap().map,
                    ResolvedMap::Scope(Scope::Global)
                );
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn explicit_companion_close_map_yields_to_search_and_keeps_hot_modes_static() {
        let mut map = Keymap::document_defaults();
        let quit = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL);
        let modes =
            super::super::with_buffer_minor_modes(Default::default(), false, false, false, true);
        assert_eq!(modes.as_ref(), &[Mode::CompanionPreview]);
        map.set_modes(&ORG_MODE, modes.as_ref(), &[]);
        assert_eq!(map.feed(quit), Resolution::Command(Command::ClosePreview));
        let modes = super::super::with_buffer_minor_modes(
            super::super::MinorModes::from([Mode::Isearch].as_slice()),
            false,
            false,
            false,
            true,
        );
        assert_eq!(modes.as_ref(), &[Mode::Isearch]);
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                std::hint::black_box(super::super::with_buffer_minor_modes(
                    Default::default(),
                    true,
                    false,
                    true,
                    true,
                ));
            }
        });
        assert_eq!(allocations, 0);
    }
    #[test]
    fn prepared_action_uses_one_named_mode_and_pointer_command() {
        let mut map = Keymap::document_defaults();
        for mode in [
            &crate::mode::INTERACTION_STATS_MODE,
            &crate::mode::INSPECTION_MODE,
        ] {
            map.set_modes(mode, &[], &[]);
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                Resolution::Command(Command::InspectAction)
            );
            assert!(Command::InspectAction.available(&CommandContext::for_mode(mode)));
        }
        assert!(!Command::InspectAction.available(&CommandContext::for_mode(&ORG_MODE)));
        let mouse = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 3,
            row: 4,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(
            map.mouse_command(PointerArea::PreparedAction, mouse),
            Some(Command::InspectAction)
        );
    }
    #[test]
    fn d_toggles_drawers_in_org_mode_only() {
        let d = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE);
        let mut map = Keymap::document_defaults();
        map.set_modes(&ORG_MODE, &[], &[]);
        assert_eq!(map.feed(d), Resolution::Command(Command::ToggleDrawers));
        map.set_modes(&crate::mode::MARKDOWN_MODE, &[], &[]);
        assert_eq!(map.feed(d), Resolution::Unbound);
        // The statistics mode binds no `d` itself, so it inherits Org's.
        map.set_modes(&crate::mode::INTERACTION_STATS_MODE, &[], &[]);
        assert_eq!(map.feed(d), Resolution::Command(Command::ToggleDrawers));
        assert!(map
            .where_is(
                Scope::Major(crate::mode::INTERACTION_STATS_MODE.name),
                Command::DumpInteractionStats,
            )
            .is_empty());
        assert!(Command::all().any(|listed| listed == Command::DumpInteractionStats));
    }

    #[test]
    fn interaction_statistics_uses_global_recenter_and_snapshot_binding() {
        let mut map = Keymap::document_defaults();
        let refresh = KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL);
        map.set_modes(&crate::mode::INTERACTION_STATS_MODE, &[], &[]);
        assert_eq!(
            map.feed(refresh),
            Resolution::Command(Command::RecenterOrReload)
        );
        assert!(map
            .where_is(
                Scope::Major(crate::mode::INTERACTION_STATS_MODE.name),
                Command::RefreshInteractionStats,
            )
            .is_empty());
        map.set_modes(&ORG_MODE, &[], &[]);
        assert_eq!(
            map.feed(refresh),
            Resolution::Command(Command::RecenterOrReload)
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE)),
            Resolution::Prefix
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE)),
            Resolution::Command(Command::InteractionStats)
        );
        assert_eq!(
            Command::InteractionStats
                .identity()
                .render(NameDisplay::Qualified),
            "core/interaction-stats"
        );
        assert!(Command::EXECUTABLE.contains(&Command::InteractionStats));
        assert!(Command::EXECUTABLE.contains(&Command::RefreshInteractionStats));
        assert_eq!(
            Command::RefreshInteractionStats
                .identity()
                .render(NameDisplay::Qualified),
            "core/interaction-stats-refresh-or-recenter"
        );
        assert!(
            Command::RefreshInteractionStats.available(&CommandContext::for_mode(
                &crate::mode::INTERACTION_STATS_MODE
            ))
        );
        assert!(!Command::RefreshInteractionStats.available(&CommandContext::for_mode(&ORG_MODE)));
        for mode in [
            &ORG_MODE,
            &RUST_MODE,
            &LOG_MODE,
            &crate::mode::INTERACTION_STATS_MODE,
        ] {
            assert!(Command::InteractionStats.available(&CommandContext::for_mode(mode)));
        }
    }

    /// The statistics buttons name these commands as data; the names must
    /// resolve, and the mode's keys and `M-x` reach the same commands.
    #[test]
    fn memory_sampling_commands_are_named_bound_and_match_their_buttons() {
        let mut map = Keymap::document_defaults();
        map.set_modes(&crate::mode::INTERACTION_STATS_MODE, &[], &[]);
        for (command, name, key) in [
            (
                Command::StartMemorySampling,
                super::super::interaction_statistics::START_MEMORY_SAMPLING,
                'm',
            ),
            (
                Command::StopMemorySampling,
                super::super::interaction_statistics::STOP_MEMORY_SAMPLING,
                'M',
            ),
        ] {
            assert_eq!(command.identity().render(NameDisplay::Qualified), name);
            assert!(Command::named().any(|named| named == command));
            assert!(command.available(&CommandContext::for_mode(
                &crate::mode::INTERACTION_STATS_MODE
            )));
            assert!(!command.doc().is_empty());
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE)),
                Resolution::Command(command)
            );
        }
    }

    #[test]
    fn interaction_dump_is_an_explicit_global_named_command() {
        let command = Command::DumpInteractionStats;
        assert_eq!(
            command.identity().render(NameDisplay::Qualified),
            "core/interaction-stats-dump"
        );
        assert!(Command::EXECUTABLE.contains(&command));
        let map = Keymap::document_defaults();
        assert!(map.where_is(Scope::Global, command).is_empty());
        for mode in [
            &ORG_MODE,
            &RUST_MODE,
            &LOG_MODE,
            &crate::mode::INTERACTION_STATS_MODE,
        ] {
            assert!(command.available(&CommandContext::for_mode(mode)));
        }
    }

    #[test]
    fn document_link_pointer_command_obeys_scope_and_binding_removal() {
        let mut map = Keymap::document_defaults();
        map.set_modes(&crate::mode::ORG_MODE, &[], &[]);
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 2,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(
            map.mouse_command(PointerArea::DocumentLink, click),
            Some(Command::MouseFollowLink)
        );
        assert_eq!(
            map.mouse_command(
                PointerArea::DocumentLink,
                MouseEvent {
                    modifiers: KeyModifiers::ALT,
                    ..click
                }
            ),
            Some(Command::MouseFollowLink)
        );
        for modifiers in [
            KeyModifiers::SHIFT,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT | KeyModifiers::ALT,
            KeyModifiers::META,
            KeyModifiers::SUPER | KeyModifiers::HYPER,
        ] {
            assert_eq!(
                map.mouse_command(PointerArea::DocumentLink, MouseEvent { modifiers, ..click }),
                Some(Command::MouseFollowLink)
            );
        }
        assert_eq!(
            map.mouse_command(
                PointerArea::DocumentLink,
                MouseEvent {
                    modifiers: KeyModifiers::CONTROL,
                    ..click
                }
            ),
            Some(Command::OpenLinkOtherWindow)
        );
        map.bind_kbd_in(
            Scope::Major(crate::mode::ORG_MODE.name),
            "<document-link> <down-mouse-1>",
            Command::Help,
        )
        .unwrap();
        assert_eq!(
            map.mouse_command(PointerArea::DocumentLink, click),
            Some(Command::Help)
        );
        let root = std::sync::Arc::get_mut(&mut map.bindings)
            .unwrap()
            .maps
            .get_mut(&Scope::Global)
            .unwrap();
        root.children
            .remove(&parse_chord("<document-link>").unwrap());
        map.set_modes(&crate::mode::MARKDOWN_MODE, &[], &[]);
        assert_eq!(map.mouse_command(PointerArea::DocumentLink, click), None);
        map.set_modes(&crate::mode::ORG_MODE, &[Mode::Minibuffer], &[]);
        assert_eq!(map.mouse_command(PointerArea::DocumentLink, click), None);
    }

    #[test]
    fn anchor_pointer_binding_and_named_eligibility_share_the_command() {
        let mut map = Keymap::document_defaults();
        map.set_modes(&ORG_MODE, &[], &[]);
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 2,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(
            map.mouse_command(PointerArea::DocumentAnchor, click),
            Some(Command::OrgAnchorBacklinks)
        );
        assert_eq!(
            map.mouse_command(
                PointerArea::DocumentAnchor,
                MouseEvent {
                    modifiers: KeyModifiers::CONTROL,
                    ..click
                }
            ),
            Some(Command::OpenLinkOtherWindow)
        );
        let context = CommandContext::for_mode(&ORG_MODE);
        assert!(!Command::OrgAnchorBacklinks.available(&context));
        assert!(Command::OrgAnchorBacklinks.available(&CommandContext {
            anchor_supported: true,
            ..context
        }));
        map.bind_kbd_in(
            Scope::Major(ORG_MODE.name),
            "<document-anchor> <down-mouse-1>",
            Command::Help,
        )
        .unwrap();
        assert_eq!(
            map.mouse_command(PointerArea::DocumentAnchor, click),
            Some(Command::Help)
        );
        let chord = parse_chord("<document-anchor>").unwrap();
        assert_eq!(parse_chord(&chord.label()).unwrap(), chord);
    }

    #[test]
    fn a_press_on_the_vertical_line_runs_the_divider_drag() {
        use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
        let press = |button, modifiers| MouseEvent {
            kind: MouseEventKind::Down(button),
            column: 0,
            row: 0,
            modifiers,
        };
        let mut map = Keymap::document_defaults();
        map.set_modes(&ORG_MODE, &[Mode::Tree], &[]);
        assert_eq!(
            map.where_is(Scope::Global, Command::MouseDragVerticalLine),
            ["<vertical-line> <down-mouse-1>"]
        );
        assert_eq!(
            kbd("<vertical-line> <down-mouse-1>").unwrap()[1].label(),
            "<down-mouse-1>"
        );
        // A pending prefix ends with the press.
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)),
            Resolution::Prefix
        );
        assert_eq!(
            map.mouse_command(
                PointerArea::VerticalLine,
                press(MouseButton::Left, KeyModifiers::NONE)
            ),
            Some(Command::MouseDragVerticalLine)
        );
        assert!(map.which_key_choices().is_none());
        for (button, modifiers) in [
            (MouseButton::Right, KeyModifiers::NONE),
            (MouseButton::Left, KeyModifiers::CONTROL),
        ] {
            assert_eq!(
                map.mouse_command(PointerArea::VerticalLine, press(button, modifiers)),
                None
            );
        }
        let release = MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            ..press(MouseButton::Left, KeyModifiers::NONE)
        };
        assert_eq!(map.mouse_command(PointerArea::VerticalLine, release), None);
        // A minibuffer's map shadows the global one.
        map.set_modes(&ORG_MODE, &[Mode::Minibuffer], &[]);
        assert_eq!(
            map.mouse_command(
                PointerArea::VerticalLine,
                press(MouseButton::Left, KeyModifiers::NONE)
            ),
            None
        );
    }

    #[test]
    fn windows_share_bindings_but_not_prefixes() {
        use crate::tui::window::WindowId;
        let (left, right) = (WindowId::at(0), WindowId::at(1));
        let mut map = Keymap::document_defaults();
        let x = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
        map.set_modes(&crate::mode::ORG_MODE, &[Mode::Tree], &[]);
        assert_eq!(map.feed(x), Resolution::Prefix);
        map.select_window(left, right);
        assert!(
            map.which_key_choices().is_none(),
            "the entered window starts fresh"
        );
        assert!(map.state.active.is_empty());
        map.set_modes(&crate::mode::ORG_MODE, &[], &[]);
        assert_eq!(map.feed(x), Resolution::Prefix);
        map.select_window(right, left);
        assert!(
            map.which_key_choices().is_none(),
            "returning never revives a prefix"
        );
        assert_eq!(map.state.active.first(), Some(&Scope::Minor(Mode::Tree)));
        map.select_window(left, right);
        assert_eq!(
            map.state.active.first(),
            Some(&Scope::Major(crate::mode::ORG_MODE.name))
        );
        map.forget_window(left);
        assert!(map.parked.is_empty());
    }

    #[test]
    fn shifted_csi_u_text_keeps_printed_characters() {
        for (base, printed) in [('-', '_'), ('a', 'A'), ('1', '!'), ('=', '+')] {
            assert_eq!(
                typed_char(KeyEvent::new(KeyCode::Char(base), KeyModifiers::SHIFT)),
                Some(printed)
            );
        }
        assert_eq!(
            typed_char(KeyEvent::new(KeyCode::Char('_'), KeyModifiers::NONE)),
            Some('_')
        );
        assert_eq!(
            typed_char(KeyEvent::new(KeyCode::Char('-'), KeyModifiers::CONTROL)),
            None
        );
    }

    #[test]
    fn directory_row_presses_resolve_through_the_mode_map() {
        let press = |button, modifiers| MouseEvent {
            kind: MouseEventKind::Down(button),
            column: 4,
            row: 5,
            modifiers,
        };
        for minors in [&[][..], &[Mode::Minibuffer, Mode::EntrySearch][..]] {
            let mut map = Keymap::document_defaults();
            map.set_modes(&crate::mode::DIRECTORY_MODE, minors, &[]);
            assert_eq!(
                map.mouse_command(
                    PointerArea::DirectoryRow,
                    press(MouseButton::Left, KeyModifiers::NONE)
                ),
                Some(Command::EntrySelectRow),
            );
            for (button, modifiers) in [
                (MouseButton::Right, KeyModifiers::NONE),
                (MouseButton::Middle, KeyModifiers::NONE),
                (MouseButton::Left, KeyModifiers::CONTROL),
            ] {
                assert_eq!(
                    map.mouse_command(PointerArea::DirectoryRow, press(button, modifiers)),
                    None
                );
            }
        }
        let mut normal = Keymap::document_defaults();
        normal.set_modes(&ORG_MODE, &[], &[]);
        assert_eq!(
            normal.mouse_command(
                PointerArea::DirectoryRow,
                press(MouseButton::Left, KeyModifiers::NONE)
            ),
            None
        );
        assert_eq!(
            kbd("<directory-row> <down-mouse-1>").unwrap()[0].label(),
            "<directory-row>"
        );
    }

    #[test]
    fn preview_pointer_bindings_are_scoped_and_rebindable() {
        let mut map = Keymap::document_defaults();
        for (kind, command) in [
            (MouseEventKind::Moved, Command::PreviewHover),
            (MouseEventKind::ScrollUp, Command::PreviewScrollUp),
            (MouseEventKind::ScrollDown, Command::PreviewScrollDown),
            (
                MouseEventKind::Down(MouseButton::Left),
                Command::PreviewOpenPoint,
            ),
        ] {
            let event = MouseEvent {
                kind,
                column: 3,
                row: 4,
                modifiers: KeyModifiers::NONE,
            };
            assert_eq!(
                map.mouse_command_for(&ORG_MODE, &[], PointerArea::PreviewContent, event),
                None
            );
            assert_eq!(
                map.mouse_command_for(
                    &ORG_MODE,
                    &[Mode::Minibuffer],
                    PointerArea::PreviewContent,
                    event
                ),
                Some(command)
            );
        }
        let binding = "<picker-preview> <down-mouse-1>";
        assert_eq!(kbd(binding).unwrap()[0].label(), "<picker-preview>");
        map.bind_kbd_in(Scope::Minor(Mode::Minibuffer), binding, Command::InputStart)
            .unwrap();
        assert_eq!(
            map.mouse_command_for(
                &ORG_MODE,
                &[Mode::Minibuffer],
                PointerArea::PreviewContent,
                MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: 3,
                    row: 4,
                    modifiers: KeyModifiers::NONE
                }
            ),
            Some(Command::InputStart)
        );
    }

    #[test]
    fn x_d_opens_the_named_directory_mode_command() {
        let mut map = Keymap::document_defaults();
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
            Resolution::Prefix
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE)),
            Resolution::Command(Command::SetMajorMode(&crate::mode::DIRECTORY_MODE))
        );
    }

    #[test]
    fn directory_search_types_global_letters_but_preserves_window_prefixes() {
        let mut map = Keymap::document_defaults();
        map.set_modes(
            &crate::mode::DIRECTORY_MODE,
            &[Mode::Minibuffer, Mode::EntrySearch],
            &[],
        );
        for character in ['q', 'x', 'g', '?', '/', '界'] {
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE)),
                Resolution::Command(Command::InputSelfInsert),
                "{character} belongs to the search query"
            );
        }
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT)),
            Resolution::Command(Command::Execute)
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL)),
            Resolution::Command(Command::Help)
        );
        for (suffix, command) in [
            ('2', Command::SplitWindowBelow),
            ('3', Command::SplitWindowRight),
            ('o', Command::OtherWindow),
            ('0', Command::DeleteWindow),
            ('1', Command::DeleteOtherWindows),
            ('b', Command::OpenMarkedBuffer),
        ] {
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)),
                Resolution::Prefix
            );
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Char(suffix), KeyModifiers::NONE)),
                Resolution::Command(command)
            );
        }
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)),
            Resolution::Prefix
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE)),
            Resolution::Undefined,
            "undefined prefixes must not insert their suffix"
        );
        map.set_modes(&crate::mode::DIRECTORY_MODE, &[], &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE)),
            Resolution::Command(Command::Help)
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)),
            Resolution::Command(Command::EntryNextMatch)
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)),
            Resolution::Unbound,
            "directory mode does not inherit Org folding keys"
        );
    }

    #[test]
    fn directory_search_resolves_terminal_paste_through_self_insert() {
        let mut map = Keymap::document_defaults();
        map.set_modes(
            &crate::mode::DIRECTORY_MODE,
            &[Mode::Minibuffer, Mode::EntrySearch],
            &[],
        );
        assert_eq!(
            map.feed_paste(),
            Resolution::Command(Command::InputSelfInsert)
        );

        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL,)),
            Resolution::Prefix
        );
        assert_eq!(map.feed_paste(), Resolution::Undefined);

        map.set_modes(&crate::mode::ORG_MODE, &[], &[]);
        assert_eq!(map.feed_paste(), Resolution::Unbound);

        map.bind_kbd_in(Scope::Override, "<paste>", Command::Quit)
            .unwrap();
        assert_eq!(map.feed_paste(), Resolution::Command(Command::Quit));
        let mut rebound = Keymap::document_defaults();
        rebound.set_modes(
            &crate::mode::DIRECTORY_MODE,
            &[Mode::Minibuffer, Mode::EntrySearch],
            &[],
        );
        rebound
            .bind_kbd_in(
                Scope::Minor(Mode::EntrySearch),
                "<paste>",
                Command::EntryRefresh,
            )
            .unwrap();
        assert_eq!(
            rebound.feed_paste(),
            Resolution::Command(Command::EntryRefresh)
        );
    }

    #[test]
    fn find_file_and_native_isearch_resolve_terminal_paste_through_self_insert() {
        let mut map = Keymap::document_defaults();
        map.set_modes(
            &crate::mode::ORG_MODE,
            &[Mode::Minibuffer, Mode::FindFile],
            &[],
        );
        assert_eq!(
            map.feed_paste(),
            Resolution::Command(Command::InputSelfInsert)
        );
        map.set_modes(
            &crate::mode::ORG_MODE,
            &[Mode::Minibuffer, Mode::BufferSearch],
            &[],
        );
        assert_eq!(
            map.feed_paste(),
            Resolution::Command(Command::InputSelfInsert)
        );
        map.set_modes(
            &crate::mode::ORG_MODE,
            &[Mode::Minibuffer, Mode::Isearch],
            &[],
        );
        assert_eq!(
            map.feed_paste(),
            Resolution::Command(Command::InputSelfInsert)
        );
    }

    #[test]
    fn directory_wheel_resolves_named_row_commands_and_keeps_modifiers() {
        for minors in [&[][..], &[Mode::Minibuffer, Mode::EntrySearch][..]] {
            let mut map = Keymap::document_defaults();
            map.set_modes(&crate::mode::DIRECTORY_MODE, minors, &[]);
            for (kind, command, label) in [
                (
                    MouseEventKind::ScrollUp,
                    Command::MenuPrevious,
                    "<wheel-up>",
                ),
                (
                    MouseEventKind::ScrollDown,
                    Command::MenuNext,
                    "<wheel-down>",
                ),
            ] {
                let event = MouseEvent {
                    kind,
                    column: 4,
                    row: 5,
                    modifiers: KeyModifiers::NONE,
                };
                assert_eq!(
                    map.mouse_command(PointerArea::DirectoryRow, event),
                    Some(command)
                );
                assert_eq!(kbd(label).unwrap()[0].label(), label);
                assert_eq!(
                    map.mouse_command(
                        PointerArea::DirectoryRow,
                        MouseEvent {
                            modifiers: KeyModifiers::CONTROL,
                            ..event
                        }
                    ),
                    None
                );
            }
        }
        let mut normal = Keymap::document_defaults();
        normal.set_modes(&ORG_MODE, &[], &[]);
        assert_eq!(
            normal.mouse_command(
                PointerArea::DirectoryRow,
                MouseEvent {
                    kind: MouseEventKind::ScrollDown,
                    column: 4,
                    row: 5,
                    modifiers: KeyModifiers::NONE,
                }
            ),
            None
        );
    }

    #[test]
    fn another_windows_wheel_map_does_not_replace_active_maps_or_allocate() {
        let mut map = Keymap::document_defaults();
        map.set_modes(&ORG_MODE, &[], &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)),
            Resolution::Prefix
        );
        let event = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 4,
            row: 5,
            modifiers: KeyModifiers::NONE,
        };
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert_eq!(
                    map.mouse_command_for(
                        &crate::mode::DIRECTORY_MODE,
                        &[Mode::Minibuffer, Mode::EntrySearch],
                        PointerArea::DirectoryRow,
                        event
                    ),
                    Some(Command::MenuNext)
                );
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL)),
            Resolution::Command(crate::mode::OPEN_DIRECTORY)
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)),
            Resolution::Command(Command::IsearchForward)
        );
    }

    #[test]
    fn directory_cancel_returns_without_a_second_search_state() {
        let mut map = Keymap::document_defaults();
        for minor in [&[][..], &[Mode::Minibuffer, Mode::EntrySearch][..]] {
            map.set_modes(&crate::mode::DIRECTORY_MODE, minor, &[]);
            for key in [
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL),
            ] {
                assert_eq!(map.feed(key), Resolution::Command(Command::BuryBuffer));
            }
            for character in ['s', 'r'] {
                assert_eq!(
                    map.feed(KeyEvent::new(
                        KeyCode::Char(character),
                        KeyModifiers::CONTROL
                    )),
                    Resolution::Command(if character == 's' {
                        Command::EntryNextMatch
                    } else {
                        Command::EntryPreviousMatch
                    })
                );
            }
        }
    }

    #[test]
    fn bindings_can_replace_defaults_and_resolve_prefixes() {
        let mut map = Keymap::document_defaults();
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE)),
            Resolution::Prefix
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE)),
            Resolution::Command(Command::End)
        );
        map.bind(&[plain('g'), plain('e')], Command::Start);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE)),
            Resolution::Prefix
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE)),
            Resolution::Command(Command::Start)
        );
    }

    #[test]
    fn direct_and_prefixed_file_commands_match() {
        let mut map = Keymap::document_defaults();
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('-'), KeyModifiers::ALT)),
            Resolution::Command(Command::Quit)
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::ALT)),
            Resolution::Unbound
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)),
            Resolution::Prefix
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL)),
            Resolution::Command(crate::mode::OPEN_DIRECTORY)
        );
    }

    #[test]
    fn control_z_suspends_the_session() {
        let mut map = Keymap::document_defaults();
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL)),
            Resolution::Command(Command::Suspend)
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE)),
            Resolution::Unbound
        );
    }

    #[test]
    fn undefined_sequence_does_not_fire_its_second_key() {
        let mut map = Keymap::document_defaults();
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
            Resolution::Prefix
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE)),
            Resolution::Undefined
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
            Resolution::Command(Command::KillBuffer)
        );
    }

    #[test]
    fn emacs_key_notation_covers_modifiers_and_named_keys() {
        assert_eq!(kbd("C-x M-<left> S-RET s-H-a").unwrap().len(), 4);
        assert_eq!(
            kbd("C-M-f").unwrap()[0].modifiers,
            KeyModifiers::CONTROL | KeyModifiers::ALT
        );
        assert_eq!(kbd("g s").unwrap(), vec![plain('g'), plain('s')]);
        assert!(kbd("C-").is_err());
    }

    #[test]
    fn brackets_step_buffers_and_j_k_keep_item_moves() {
        let mut map = Keymap::document_defaults();
        for major in [&ORG_MODE, &MARKDOWN_MODE, &RUST_MODE] {
            map.set_modes(major, &[], &[]);
            for (ch, command) in [('[', Command::PreviousBuffer), (']', Command::NextBuffer)] {
                assert_eq!(
                    map.feed(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)),
                    Resolution::Command(command),
                    "{ch} in {major:?}"
                );
            }
        }
        for major in [&ORG_MODE, &MARKDOWN_MODE] {
            let scope = Scope::Major(major.name);
            assert_eq!(map.where_is(scope, Command::NextItem), vec!["k"]);
            assert_eq!(map.where_is(scope, Command::PreviousItem), vec!["j"]);
        }
    }

    #[test]
    fn major_and_minor_maps_override_global_bindings() {
        let mut map = Keymap::document_defaults();
        map.bind_kbd_in(Scope::Major(RUST_MODE.name), "q", Command::Start)
            .unwrap();
        map.bind_kbd_in(Scope::Minor(Mode::Tree), "q", Command::End)
            .unwrap();
        map.set_modes(&ORG_MODE, &[], &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
            Resolution::Command(Command::KillBuffer)
        );
        map.set_modes(&RUST_MODE, &[], &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
            Resolution::Command(Command::Start)
        );
        map.set_modes(&RUST_MODE, &[Mode::Tree], &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
            Resolution::Command(Command::End)
        );
        map.set_modes(&RUST_MODE, &[Mode::Minibuffer, Mode::Isearch], &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
            Resolution::Command(Command::InputSelfInsert)
        );
    }

    #[test]
    fn contextual_map_overrides_mode_and_text_input_hides_global_keys() {
        let mut map = Keymap::document_defaults();
        map.bind_kbd_in(Scope::Context(Context::Link), "q", Command::Start)
            .unwrap();
        map.set_modes(&ORG_MODE, &[Mode::Tree], &[Context::Link]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
            Resolution::Command(Command::Start)
        );
        map.set_modes(&ORG_MODE, &[Mode::Minibuffer], &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
            Resolution::Unbound
        );
    }

    #[test]
    fn override_scope_wins_over_text_input_and_pending_prefixes() {
        let mut map = Keymap::document_defaults();
        map.bind_kbd_in(Scope::Minor(Mode::Minibuffer), "M--", Command::Start)
            .unwrap();
        map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::Isearch], &[]);
        let meta_minus = KeyEvent::new(KeyCode::Char('-'), KeyModifiers::ALT);
        assert_eq!(map.feed(meta_minus), Resolution::Command(Command::Quit));
        map.set_modes(&ORG_MODE, &[], &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
            Resolution::Prefix
        );
        assert_eq!(map.feed(meta_minus), Resolution::Command(Command::Quit));
        assert!(map.which_key_choices().is_none());
        assert_eq!(
            map.where_is(Scope::Override, Command::Quit),
            vec!["M--".to_owned()]
        );
    }

    #[test]
    fn find_file_toggle_root_wins_over_the_global_xref_key() {
        let mut map = Keymap::document_defaults();
        let key = KeyEvent::new(KeyCode::Char('.'), KeyModifiers::ALT);
        map.set_modes(&ORG_MODE, &[], &[]);
        assert_eq!(map.feed(key), Resolution::Command(Command::FindDefinition));
        let references = KeyEvent::new(KeyCode::Char('k'), KeyModifiers::ALT);
        assert_eq!(
            map.feed(references),
            Resolution::Command(Command::FindReferences)
        );
        map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::FindFile], &[]);
        assert_eq!(
            map.feed(key),
            Resolution::Command(Command::FindFileToggleRoot)
        );
    }

    #[test]
    fn directory_toggle_root_is_mode_only_named_and_shadows_global_xref() {
        let key = KeyEvent::new(KeyCode::Char('.'), KeyModifiers::ALT);
        let mut map = Keymap::document_defaults();
        map.set_modes(
            &crate::mode::DIRECTORY_MODE,
            &[Mode::Minibuffer, Mode::EntrySearch],
            &[],
        );
        assert_eq!(map.feed(key), Resolution::Command(Command::EntryToggleRoot));
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)),
            Resolution::Prefix
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL)),
            Resolution::Command(Command::EntryToggleRoot)
        );
        assert!(Command::named().any(|command| command == Command::EntryToggleRoot));
        assert_eq!(
            Command::EntryToggleRoot.identity().mode,
            Some(Mode::EntrySearch)
        );
    }

    #[test]
    fn default_file_navigation_and_modeline_use_the_named_directory_command() {
        let mut map = Keymap::document_defaults();
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 4,
            row: 5,
            modifiers: KeyModifiers::NONE,
        };
        for mode in [
            &crate::mode::ORG_MODE,
            &crate::mode::MARKDOWN_MODE,
            &crate::mode::RUST_MODE,
            &crate::mode::FUNDAMENTAL_MODE,
        ] {
            map.set_modes(mode, &[], &[]);
            for binding in ["x f", "C-x C-f"] {
                map.cancel();
                let chords = kbd(binding).unwrap();
                assert_eq!(map.feed_chord(chords[0]), Resolution::Prefix);
                assert_eq!(
                    map.feed_chord(chords[1]),
                    Resolution::Command(crate::mode::OPEN_DIRECTORY)
                );
            }
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                assert_eq!(
                    map.mouse_command_for(mode, &[], PointerArea::ModelineFilename, click),
                    Some(crate::mode::OPEN_DIRECTORY)
                );
            });
            assert_eq!(allocations, 0);
        }
        map.bind_kbd_in(
            Scope::Global,
            "<modeline-filename> <down-mouse-1>",
            Command::FileInfo,
        )
        .unwrap();
        assert_eq!(
            map.mouse_command_for(&ORG_MODE, &[], PointerArea::ModelineFilename, click),
            Some(Command::FileInfo)
        );
    }

    #[test]
    fn every_minor_mode_has_a_kebab_case_mode_name() {
        let map = Keymap::document_defaults();
        for mode in map.minor_modes() {
            let name = mode.name();
            assert_eq!(name.namespace, Namespace::CORE);
            assert!(name.local.ends_with("-mode"), "{name:?}");
            assert!(
                name.local
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b == b'-'),
                "{name:?}"
            );
            assert_eq!(format!("{}-mode", mode.stem()), name.local);
        }
        assert_eq!(
            Mode::FindFile.name().render(NameDisplay::Qualified),
            "core/find-file-mode"
        );
    }

    #[test]
    fn zoxide_projects_command_is_scoped_to_its_menu() {
        let mut context = CommandContext::for_mode(&ORG_MODE);
        assert!(!Command::ZoxideProjects.available(&context));
        context.zoxide_active = true;
        context.window_input = false;
        assert!(Command::ZoxideProjects.available(&context));
        context.pick_invocation = true;
        assert!(Command::ZoxideProjects.available(&context));
        let mut map = Keymap::document_defaults();
        map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::Zoxide], &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT)),
            Resolution::Command(Command::ZoxideProjects)
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL)),
            Resolution::Command(Command::EntryParent)
        );
    }

    /// A command exclusive to one minor map is named after that mode. A
    /// mode-owned command may also be bound elsewhere, but its owner must
    /// declare and bind it.
    #[test]
    fn commands_bound_only_in_one_minor_mode_are_named_after_it() {
        let map = Keymap::document_defaults();
        let mut elsewhere = Vec::new();
        let mut scopes = vec![Scope::Override, Scope::Global];
        scopes.extend(
            crate::mode::MODES
                .iter()
                .map(|mode| Scope::Major(mode.name)),
        );
        for scope in scopes {
            elsewhere.extend(map.bindings(scope).into_iter().map(|(_, command)| command));
        }
        for mode in map.minor_modes() {
            for (keys, command) in map.bindings(Scope::Minor(mode)) {
                let owners: Vec<_> = map
                    .minor_modes()
                    .into_iter()
                    .filter(|other| {
                        map.typing_command(*other) == Some(command)
                            || map
                                .bindings(Scope::Minor(*other))
                                .iter()
                                .any(|(_, bound)| *bound == command)
                    })
                    .collect();
                // ToggleFold is a generic contents command whose only default
                // binding is in the tree; M-x can invoke it in contents too.
                let only_here = owners == [mode]
                    && !elsewhere.contains(&command)
                    && command != Command::ToggleFold;
                let id = command.identity();
                if only_here {
                    assert_eq!(id.mode, Some(mode), "{command:?}");
                    assert!(
                        id.render(NameDisplay::DropCore)
                            .starts_with(&format!("{}-", mode.stem())),
                        "{command:?}"
                    );
                    assert!(mode
                        .commands()
                        .any(|listed| listed.is_same_command(command)));
                } else if let Some(owner) = id.mode {
                    assert!(owner
                        .commands()
                        .any(|listed| listed.is_same_command(command)));
                    assert!(
                        map.bindings(Scope::Minor(owner))
                            .iter()
                            .any(|(_, bound)| *bound == command)
                            // Shared payload commands can be declared as map
                            // fallback without inventing a key in their owner.
                            || map.minor_modes().iter().any(|mode|
                                map.typing_command(*mode) == Some(command)),
                        "{keys}: {command:?}"
                    );
                }
            }
        }
        assert_eq!(
            Command::FindFileToggleRoot
                .identity()
                .render(NameDisplay::Qualified),
            "core/find-file-toggle-root"
        );
        assert_eq!(
            Command::FindFileParentDirectory
                .identity()
                .render(NameDisplay::Qualified),
            "core/find-file-parent-directory"
        );
    }

    /// Every command has a name and no two share one; every command the
    /// default keymap binds, in any scope, is on the list of all commands.
    #[test]
    fn every_bound_command_has_a_unique_name() {
        let names: Vec<(String, Command)> = Command::all()
            .map(|command| (command.identity().render(NameDisplay::Qualified), command))
            .collect();
        for (name, command) in &names {
            assert!(!name.is_empty(), "{command:?}");
            assert_eq!(
                names.iter().filter(|(other, _)| other == name).count(),
                1,
                "{name} names two commands"
            );
        }
        let map = Keymap::document_defaults();
        let mut scopes = vec![Scope::Override, Scope::Global];
        scopes.extend(
            crate::mode::MODES
                .iter()
                .map(|mode| Scope::Major(mode.name)),
        );
        scopes.extend(map.minor_modes().into_iter().map(Scope::Minor));
        let mut bound = 0;
        for scope in scopes {
            for (keys, command) in map.bindings(scope) {
                bound += 1;
                assert!(
                    Command::all().any(|listed| listed.is_same_command(command)),
                    "{keys} runs {command:?}, which the list of all commands lacks"
                );
            }
        }
        assert!(bound > 0);
    }

    const EXT_SUB: Namespace = Namespace::new(&["ext", "sub"]);
    const CORE_TEST: Namespace = Namespace::new(&["core", "test"]);

    #[test]
    fn a_namespace_is_a_path_and_display_drops_only_the_leading_core() {
        let name = |namespace, mode, short| CommandName {
            namespace,
            mode,
            short,
        };
        let core = name(Namespace::CORE, None, "next-line");
        assert_eq!(core.render(NameDisplay::Qualified), "core/next-line");
        assert_eq!(core.render(NameDisplay::DropCore), "next-line");
        let in_mode = name(Namespace::CORE, Some(Mode::FindFile), "toggle-root");
        assert_eq!(
            in_mode.render(NameDisplay::Qualified),
            "core/find-file-toggle-root"
        );
        assert_eq!(
            in_mode.render(NameDisplay::DropCore),
            "find-file-toggle-root"
        );
        // A nested namespace under core keeps its other segments.
        let nested = name(CORE_TEST, Some(Mode::Tree), "leave");
        assert_eq!(
            nested.render(NameDisplay::Qualified),
            "core/test/tree-leave"
        );
        assert_eq!(nested.render(NameDisplay::DropCore), "test/tree-leave");
        // An extension keeps its root in both displays, and a segment
        // named core below the root is not the built-in prefix.
        for namespace in [
            Namespace::new(&["ext"]),
            EXT_SUB,
            Namespace::new(&["ext", "core"]),
        ] {
            let shown = name(namespace, None, "next-line");
            assert_eq!(
                shown.render(NameDisplay::DropCore),
                shown.render(NameDisplay::Qualified)
            );
        }
        assert_eq!(
            name(EXT_SUB, Some(Mode::Xref), "find").render(NameDisplay::DropCore),
            "ext/sub/xref-find"
        );
        // A mode's name renders through the same function.
        assert_eq!(
            Name::new(EXT_SUB, "odd-mode").render(NameDisplay::Qualified),
            "ext/sub/odd-mode"
        );
        assert_eq!(
            Name::core("org-mode").render(NameDisplay::DropCore),
            "org-mode"
        );
    }

    #[test]
    fn a_qualified_name_splits_at_its_last_slash() {
        assert_eq!(
            split_qualified("core/find-file-toggle-root"),
            Some((vec!["core"], "find-file-toggle-root"))
        );
        assert_eq!(
            split_qualified("ext/sub/xref-find"),
            Some((vec!["ext", "sub"], "xref-find"))
        );
        for bad in ["next-line", "core/", "/next-line", "core//x", ""] {
            assert_eq!(split_qualified(bad), None, "{bad}");
        }
        // Parsing agrees with rendering for every command.
        for command in Command::all() {
            let text = command.identity().render(NameDisplay::Qualified);
            let (path, local) = split_qualified(&text).unwrap();
            assert_eq!(path, ["core"], "{text}");
            assert!(!local.contains('/'), "{text}");
        }
    }

    #[test]
    fn built_ins_are_all_in_core_and_commands_list_by_namespace() {
        assert!(Namespace::CORE
            .commands()
            .any(|command| command == Command::FindFileToggleRoot));
        assert_eq!(EXT_SUB.commands().count(), 0);
        for command in Command::all() {
            assert_eq!(command.identity().namespace, Namespace::CORE);
        }
    }

    /// Key bindings name their commands fully qualified. The tables refer
    /// to a command by its `Command` variant, a typed reference whose
    /// identity is the qualified name; this proves that every binding, in
    /// every scope, renders as `core/...`, so a table cannot bind an
    /// unqualified or foreign name by accident.
    #[test]
    fn every_binding_names_its_command_fully_qualified() {
        let map = Keymap::document_defaults();
        let mut scopes = vec![Scope::Override, Scope::Global];
        scopes.extend(
            crate::mode::MODES
                .iter()
                .map(|mode| Scope::Major(mode.name)),
        );
        scopes.extend(map.minor_modes().into_iter().map(Scope::Minor));
        let mut bindings = 0;
        for scope in scopes {
            for (keys, command) in map.bindings(scope) {
                bindings += 1;
                let name = command.identity().render(NameDisplay::Qualified);
                let (path, local) = split_qualified(&name)
                    .unwrap_or_else(|| panic!("{keys}: {command:?} renders as {name}"));
                assert_eq!(path, ["core"], "{keys}: {name}");
                assert!(!local.is_empty(), "{keys}: {name}");
                // Every map is keyed by qualified names too.
                if let Scope::Major(mode) = scope {
                    assert!(mode.render(NameDisplay::Qualified).starts_with("core/"));
                }
            }
        }
        assert!(bindings > 0);
    }

    #[test]
    fn find_file_map_overrides_shared_minibuffer_bindings() {
        let mut map = Keymap::document_defaults();
        map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::FindFile], &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL)),
            Resolution::Command(Command::FindFileParentDirectory)
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT)),
            Resolution::Command(Command::InputBackwardWord)
        );
        map.bind_kbd_in(
            Scope::Minor(Mode::FindFile),
            "M-b",
            Command::FindFileAnchorDirectory,
        )
        .unwrap();
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT)),
            Resolution::Command(Command::FindFileAnchorDirectory)
        );
    }

    /// `M-o` and `M-1` to `M-4` run the one child-directory command with
    /// their count.
    #[test]
    fn find_file_digit_keys_count_child_directory_levels() {
        let mut map = Keymap::document_defaults();
        map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::FindFile], &[]);
        for (key, levels) in [('o', 1), ('1', 1), ('2', 2), ('3', 3), ('4', 4)] {
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Char(key), KeyModifiers::ALT)),
                Resolution::Command(Command::FindFileChildDirectory(levels)),
                "M-{key}"
            );
        }
        assert!(
            Command::FindFileChildDirectory(1).is_same_command(Command::FindFileChildDirectory(4))
        );
    }

    #[test]
    fn each_search_menu_inherits_the_same_editing_map_and_forward_delete() {
        let mut map = Keymap::document_defaults();
        for mode in [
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
        ] {
            map.set_modes(&ORG_MODE, &[Mode::Minibuffer, mode], &[]);
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)),
                Resolution::Command(Command::InputStart)
            );
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL)),
                Resolution::Command(Command::InputEnd)
            );
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE)),
                Resolution::Command(Command::SelectionStart)
            );
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::End, KeyModifiers::NONE)),
                Resolution::Command(Command::SelectionEnd)
            );
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT)),
                Resolution::Command(Command::InputDeleteWord)
            );
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL)),
                Resolution::Command(Command::InputDeleteForward)
            );
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
                Resolution::Command(Command::MenuNext)
            );
        }
        map.set_modes(&ORG_MODE, &[], &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL)),
            Resolution::Unbound
        );
    }

    #[test]
    fn file_picker_can_override_shared_result_endpoints() {
        let mut map = Keymap::document_defaults();
        map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::FindFile], &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE)),
            Resolution::Command(Command::SelectionStart)
        );
        map.bind_kbd_in(
            Scope::Minor(Mode::FindFile),
            "<home>",
            Command::FindFileToggleRoot,
        )
        .unwrap();
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE)),
            Resolution::Command(Command::FindFileToggleRoot)
        );
    }

    #[test]
    fn control_arrows_share_minibuffer_word_motion_and_respect_map_precedence() {
        let mut map = Keymap::document_defaults();
        let left = KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL);
        let right = KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL);
        let plain_left = KeyEvent::new(KeyCode::Left, KeyModifiers::NONE);
        let plain_right = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);

        for (major, minor) in [
            (&ORG_MODE, Mode::Isearch),
            (&RUST_MODE, Mode::Isearch),
            (&ORG_MODE, Mode::HeadingSearch),
            (&ORG_MODE, Mode::TreeSearch),
            (&ORG_MODE, Mode::MarkSearch),
            (&ORG_MODE, Mode::FindFile),
            (&ORG_MODE, Mode::BufferSearch),
            (&ORG_MODE, Mode::CommandPalette),
            (&ORG_MODE, Mode::Xref),
            (&ORG_MODE, Mode::ChoiceList),
        ] {
            map.set_modes(major, &[Mode::Minibuffer, minor], &[]);
            assert_eq!(
                map.feed(left),
                Resolution::Command(Command::InputBackwardWord)
            );
            assert_eq!(
                map.feed(right),
                Resolution::Command(Command::InputForwardWord)
            );
            assert_eq!(
                map.feed(plain_left),
                Resolution::Command(Command::InputBackwardChar)
            );
            assert_eq!(
                map.feed(plain_right),
                Resolution::Command(Command::InputForwardChar)
            );
        }

        map.bind_kbd_in(
            Scope::Minor(Mode::FindFile),
            "C-<left>",
            Command::FindFileParentDirectory,
        )
        .unwrap();
        map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::FindFile], &[]);
        assert_eq!(
            map.feed(left),
            Resolution::Command(Command::FindFileParentDirectory)
        );

        map.bind_kbd_in(Scope::Override, "C-<right>", Command::Start)
            .unwrap();
        assert_eq!(map.feed(right), Resolution::Command(Command::Start));
    }

    #[test]
    fn horizontal_source_keys_preserve_minibuffer_precedence() {
        let mut map = Keymap::document_defaults();
        let keys = [
            (
                KeyCode::Left,
                KeyModifiers::NONE,
                Command::BackwardChar,
                Command::InputBackwardChar,
            ),
            (
                KeyCode::Right,
                KeyModifiers::NONE,
                Command::ForwardChar,
                Command::InputForwardChar,
            ),
            (
                KeyCode::Left,
                KeyModifiers::CONTROL,
                Command::BackwardWord,
                Command::InputBackwardWord,
            ),
            (
                KeyCode::Right,
                KeyModifiers::CONTROL,
                Command::ForwardWord,
                Command::InputForwardWord,
            ),
            (
                KeyCode::Char('a'),
                KeyModifiers::CONTROL,
                Command::BeginningOfLine,
                Command::InputStart,
            ),
            (
                KeyCode::Char('e'),
                KeyModifiers::CONTROL,
                Command::EndOfLine,
                Command::InputEnd,
            ),
        ];
        for major in [
            &ORG_MODE,
            &MARKDOWN_MODE,
            &RUST_MODE,
            &FUNDAMENTAL_MODE,
            &LOG_MODE,
        ] {
            map.set_modes(major, &[], &[]);
            for (code, modifiers, command, _) in keys {
                assert_eq!(
                    map.feed(KeyEvent::new(code, modifiers)),
                    Resolution::Command(command)
                );
                assert!(Command::EXECUTABLE.contains(&command));
                assert!(command.changes_visibility());
            }
            for minor in [Mode::Isearch, Mode::FindFile, Mode::CommandPalette] {
                map.set_modes(major, &[Mode::Minibuffer, minor], &[]);
                for (code, modifiers, _, command) in keys {
                    assert_eq!(
                        map.feed(KeyEvent::new(code, modifiers)),
                        Resolution::Command(command)
                    );
                }
            }
        }
    }

    #[test]
    fn paging_keys_keep_named_commands_without_emacs_alias_defaults() {
        let mut map = Keymap::document_defaults();
        let aliases = [
            KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL),
            KeyEvent::new(KeyCode::Char('v'), KeyModifiers::ALT),
        ];
        for major in [&ORG_MODE, &MARKDOWN_MODE, &RUST_MODE, &FUNDAMENTAL_MODE] {
            for minors in [
                vec![],
                vec![Mode::Minibuffer, Mode::FindFile],
                vec![Mode::Minibuffer, Mode::CommandPalette],
                vec![Mode::Minibuffer, Mode::Isearch],
            ] {
                map.set_modes(major, &minors, &[]);
                for key in aliases {
                    assert_eq!(map.feed(key), Resolution::Unbound);
                }
                for (code, command) in [
                    (KeyCode::PageDown, Command::HalfPageDown),
                    (KeyCode::PageUp, Command::HalfPageUp),
                ] {
                    assert_eq!(
                        map.feed(KeyEvent::new(code, KeyModifiers::NONE)),
                        Resolution::Command(command)
                    );
                }
            }
        }
    }

    #[test]
    fn alt_arrows_fold_children_in_document_modes_only() {
        let mut map = Keymap::document_defaults();
        for mode in [&ORG_MODE, &MARKDOWN_MODE, &RUST_MODE] {
            map.set_modes(mode, &[], &[]);
            // Kitty reports Alt as Meta when it is mapped that way.
            for modifiers in [KeyModifiers::ALT, KeyModifiers::META] {
                assert_eq!(
                    map.feed(KeyEvent::new(KeyCode::Right, modifiers)),
                    Resolution::Command(Command::FoldChildren)
                );
                assert_eq!(
                    map.feed(KeyEvent::new(KeyCode::Left, modifiers)),
                    Resolution::Command(Command::UnfoldChildren)
                );
            }
            // A plain arrow is a window key, never the children command.
            assert_ne!(
                map.feed(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE)),
                Resolution::Command(Command::FoldChildren)
            );
        }
        map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::Isearch], &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT)),
            Resolution::Unbound
        );
    }

    #[test]
    fn resize_defaults_resolve_through_the_global_map_and_can_be_rebound() {
        for (binding, command, name) in [
            ("C-x ^", Command::EnlargeWindow, "core/enlarge-window"),
            (
                "C-x {",
                Command::ShrinkWindowHorizontally,
                "core/shrink-window-horizontally",
            ),
            (
                "C-x }",
                Command::EnlargeWindowHorizontally,
                "core/enlarge-window-horizontally",
            ),
            (
                "C-x -",
                Command::ShrinkWindowIfLargerThanBuffer,
                "core/shrink-window-if-larger-than-buffer",
            ),
        ] {
            let mut map = Keymap::document_defaults();
            assert_eq!(map.where_is(Scope::Global, command), [binding]);
            assert_eq!(command.identity().render(NameDisplay::Qualified), name);
            for (major, minors) in [
                (&ORG_MODE, &[][..]),
                (&MARKDOWN_MODE, &[][..]),
                (&RUST_MODE, &[][..]),
                (&LOG_MODE, &[][..]),
                (&crate::mode::DIRECTORY_MODE, &[Mode::EntrySearch][..]),
                (&ORG_MODE, &[Mode::Tree][..]),
            ] {
                map.set_modes(major, minors, &[]);
                let keys = kbd(binding).unwrap();
                assert_eq!(map.feed(keys[0].key_event()), Resolution::Prefix);
                assert_eq!(map.feed(keys[1].key_event()), Resolution::Command(command));
            }
            map.bind_kbd_in(Scope::Global, binding, Command::BalanceWindows)
                .unwrap();
            map.set_modes(&crate::mode::DIRECTORY_MODE, &[Mode::EntrySearch], &[]);
            let keys = kbd(binding).unwrap();
            assert_eq!(map.feed(keys[0].key_event()), Resolution::Prefix);
            assert_eq!(
                map.feed(keys[1].key_event()),
                Resolution::Command(Command::BalanceWindows)
            );
        }
        let map = Keymap::document_defaults();
        assert!(map
            .where_is(Scope::Global, Command::ShrinkWindow)
            .is_empty());
        assert_eq!(
            Command::ShrinkWindow
                .identity()
                .render(NameDisplay::Qualified),
            "core/shrink-window"
        );
    }

    #[test]
    fn resize_command_availability_requires_multiple_windows_and_window_input() {
        for command in [
            Command::EnlargeWindow,
            Command::ShrinkWindow,
            Command::ShrinkWindowHorizontally,
            Command::EnlargeWindowHorizontally,
            Command::ShrinkWindowIfLargerThanBuffer,
        ] {
            let mut context = CommandContext::for_mode(&ORG_MODE);
            assert!(!command.available(&context));
            context.multiple_windows = true;
            assert!(command.available(&context));
            context.window_input = false;
            assert!(!command.available(&context));
        }
    }

    #[test]
    fn modeline_drag_uses_a_rebindable_global_pointer_binding() {
        let mut map = Keymap::document_defaults();
        let press = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(
            map.where_is(Scope::Global, Command::MouseDragModeLine),
            ["<mode-line> <down-mouse-1>"]
        );
        assert_eq!(parse_chord("<mode-line>").unwrap().label(), "<mode-line>");
        map.set_modes(&ORG_MODE, &[], &[]);
        assert_eq!(
            map.mouse_command(PointerArea::ModeLine, press),
            Some(Command::MouseDragModeLine)
        );
        assert_eq!(
            map.mouse_command(
                PointerArea::ModeLine,
                MouseEvent {
                    modifiers: KeyModifiers::CONTROL,
                    ..press
                }
            ),
            None
        );
        map.bind_kbd_in(
            Scope::Global,
            "<mode-line> <down-mouse-1>",
            Command::MouseDragVerticalLine,
        )
        .unwrap();
        assert_eq!(
            map.mouse_command(PointerArea::ModeLine, press),
            Some(Command::MouseDragVerticalLine)
        );
        map.set_modes(&ORG_MODE, &[Mode::Minibuffer], &[]);
        assert_eq!(map.mouse_command(PointerArea::ModeLine, press), None);
        assert!(!Command::MouseDragModeLine.available(&CommandContext::for_mode(&ORG_MODE)));
    }

    #[test]
    fn balance_windows_is_bound_on_both_window_prefixes() {
        for binding in ["x +", "C-x +"] {
            let mut map = Keymap::document_defaults();
            map.set_modes(&ORG_MODE, &[], &[]);
            let keys = kbd(binding).unwrap();
            for key in &keys[..keys.len() - 1] {
                assert_eq!(map.feed(key.key_event()), Resolution::Prefix);
            }
            assert_eq!(
                map.feed(keys.last().unwrap().key_event()),
                Resolution::Command(Command::BalanceWindows),
                "{binding}"
            );
        }
        assert_eq!(
            Command::BalanceWindows
                .identity()
                .render(NameDisplay::Qualified),
            "core/balance-windows"
        );
    }

    #[test]
    fn buffer_picker_aliases_share_one_command() {
        for binding in ["x b", "C-x b", "<f7> m"] {
            let mut map = Keymap::document_defaults();
            map.set_modes(&ORG_MODE, &[], &[]);
            let keys = kbd(binding).unwrap();
            for key in &keys[..keys.len() - 1] {
                assert_eq!(map.feed(key.key_event()), Resolution::Prefix);
            }
            let last = keys.last().unwrap();
            assert_eq!(
                map.feed(last.key_event()),
                Resolution::Command(Command::OpenMarkedBuffer)
            );
        }
    }

    #[test]
    fn tree_mode_owns_fold_keys_without_a_contents_mode_binding() {
        for (binding, command) in [
            ("M-<right>", Command::FoldChildren),
            ("M-<left>", Command::UnfoldChildren),
            ("f 0", Command::FoldLevel(0)),
            ("f 5", Command::FoldLevel(5)),
            ("f <right>", Command::FoldMoreLevels),
            ("f <down>", Command::FoldFewerLevels),
        ] {
            let mut map = Keymap::document_defaults();
            map.set_modes(&crate::mode::FUNDAMENTAL_MODE, &[Mode::Tree], &[]);
            let keys = kbd(binding).unwrap();
            for key in &keys[..keys.len() - 1] {
                assert_eq!(map.feed(key.key_event()), Resolution::Prefix);
            }
            let key = keys.last().unwrap();
            assert_eq!(map.feed(key.key_event()), Resolution::Command(command));
        }
    }

    #[test]
    fn tree_focus_owns_toggle_and_isearch_bindings() {
        let mut map = Keymap::document_defaults();
        for (binding, command) in [
            ("t", Command::AcceptTree),
            ("q", Command::HideTree),
            ("-", Command::HideTree),
            ("C-s", Command::IsearchForward),
            ("C-r", Command::IsearchReverse),
            ("/", Command::IsearchForward),
        ] {
            // A contents-mode customization cannot take the tree's keys.
            map.bind_kbd_in(Scope::Major(ORG_MODE.name), binding, Command::KillBuffer)
                .unwrap();
            map.set_modes(&ORG_MODE, &[Mode::Tree], &[]);
            let chord = kbd(binding).unwrap()[0];
            assert_eq!(map.feed(chord.key_event()), Resolution::Command(command));
            map.set_modes(&ORG_MODE, &[], &[]);
            assert_eq!(
                map.feed(chord.key_event()),
                Resolution::Command(Command::KillBuffer)
            );
        }
    }

    #[test]
    fn outline_tree_control_click_is_a_named_tree_command() {
        let map = Keymap::document_defaults();
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::CONTROL,
        };
        assert_eq!(
            map.mouse_command_for(&ORG_MODE, &[Mode::Tree], PointerArea::OutlineTree, click,),
            Some(Command::SelectAndHideTree)
        );
        assert_eq!(
            Command::SelectAndHideTree
                .identity()
                .render(NameDisplay::Qualified),
            "core/tree-select-and-hide"
        );
        for modifiers in [KeyModifiers::NONE, KeyModifiers::SHIFT, KeyModifiers::ALT] {
            assert_eq!(
                map.mouse_command_for(
                    &ORG_MODE,
                    &[Mode::Tree],
                    PointerArea::OutlineTree,
                    MouseEvent { modifiers, ..click },
                ),
                None
            );
        }
        assert_eq!(
            map.mouse_command_for(&ORG_MODE, &[], PointerArea::OutlineTree, click),
            None
        );
    }

    #[test]
    fn shifted_t_hides_from_contents_and_input_maps_keep_it_typed() {
        let mut map = Keymap::document_defaults();
        for minors in [&[][..], &[Mode::Tree][..]] {
            map.set_modes(&ORG_MODE, minors, &[]);
            for key in [
                KeyEvent::new(KeyCode::Char('T'), KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Char('t'), KeyModifiers::SHIFT),
            ] {
                assert_eq!(map.feed(key), Resolution::Command(Command::HideTree));
            }
        }

        for mode in [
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
        ] {
            map.set_modes(&crate::mode::DIRECTORY_MODE, &[Mode::Minibuffer, mode], &[]);
            for key in [
                KeyEvent::new(KeyCode::Char('T'), KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Char('t'), KeyModifiers::SHIFT),
            ] {
                assert_eq!(
                    map.feed(key),
                    Resolution::Command(Command::InputSelfInsert),
                    "{mode:?}"
                );
            }
        }
    }

    #[test]
    fn escape_and_c_g_close_the_log_only() {
        for key in [
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL),
        ] {
            let mut map = Keymap::document_defaults();
            map.set_modes(&LOG_MODE, &[], &[]);
            assert_eq!(map.feed(key), Resolution::Command(Command::KillBuffer));
            // The tree leaves on them, as it does in any other buffer.
            map.set_modes(&LOG_MODE, &[Mode::Tree], &[]);
            assert_eq!(map.feed(key), Resolution::Command(Command::CancelTree));
            map.set_modes(&ORG_MODE, &[], &[]);
            assert_ne!(map.feed(key), Resolution::Command(Command::KillBuffer));
        }
    }

    #[test]
    fn m_ret_and_g_never_reach_the_window_handlers() {
        // Why run_core no longer has an Alt-Enter link branch and the
        // windows no longer handle a bare g: the keymap takes both first.
        let mut map = Keymap::document_defaults();
        let m_ret = KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT);
        let g = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE);
        for (major, minors) in [
            (&ORG_MODE, &[][..]),
            (&MARKDOWN_MODE, &[][..]),
            (&ORG_MODE, &[Mode::Tree][..]),
            (&RUST_MODE, &[][..]),
        ] {
            map.set_modes(major, minors, &[]);
            assert_eq!(map.feed(m_ret), Resolution::Command(Command::EditInEditor));
            assert_eq!(map.feed(g), Resolution::Prefix);
            map.cancel();
        }
    }

    #[test]
    fn g_m_is_the_file_mark_picker_and_r_the_global_one() {
        let mut map = Keymap::document_defaults();
        let plain = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
        for (major, minors) in [
            (&RUST_MODE, &[][..]),
            (&ORG_MODE, &[][..]),
            (&MARKDOWN_MODE, &[][..]),
            (&ORG_MODE, &[Mode::Tree][..]),
        ] {
            map.set_modes(major, minors, &[]);
            for (second, command) in [
                ('m', Command::ShowFileMarks),
                ('s', Command::Start),
                ('e', Command::End),
            ] {
                assert_eq!(map.feed(plain('g')), Resolution::Prefix);
                assert_eq!(map.feed(plain(second)), Resolution::Command(command));
            }
            if minors.is_empty() {
                assert_eq!(
                    map.feed(plain('r')),
                    Resolution::Command(Command::ShowMarks)
                );
            }
        }
    }

    #[test]
    fn frame_rate_command_is_global_and_unbound() {
        let command = Command::SetFrameRate;
        assert_eq!(
            command.identity().render(NameDisplay::Qualified),
            "core/set-frame-rate"
        );
        assert!(Command::named().any(|candidate| candidate == command));
        let map = Keymap::document_defaults();
        assert!(map.where_is(Scope::Global, command).is_empty());
        for mode in [&ORG_MODE, &MARKDOWN_MODE, &RUST_MODE, &FUNDAMENTAL_MODE] {
            assert!(command.available(&CommandContext::for_mode(mode)));
        }
    }

    #[test]
    fn link_preview_mode_is_bound_only_in_the_org_major_mode_map() {
        let command = Command::OrgLinkPreviewMode;
        assert_eq!(
            command.identity().render(NameDisplay::Qualified),
            "core/org-link-preview-mode"
        );
        assert!(Command::named().any(|candidate| candidate == command));
        let map = Keymap::document_defaults();
        assert!(map.where_is(Scope::Global, command).is_empty());
        assert_eq!(
            map.where_is(Scope::Major(ORG_MODE.name), command),
            vec!["x p".to_owned()]
        );
        for mode in [&MARKDOWN_MODE, &RUST_MODE, &FUNDAMENTAL_MODE] {
            assert!(map.where_is(Scope::Major(mode.name), command).is_empty());
        }
        for mode in crate::mode::MODES {
            let mut context = CommandContext::for_mode(mode);
            assert!(!command.available(&context));
            context.link_preview_supported = true;
            assert!(command.available(&context), "{mode:?}");
            context.window_input = false;
            assert!(!command.available(&context));
            context.window_input = true;
            context.pick_invocation = true;
            assert!(!command.available(&context));
        }
    }

    #[test]
    fn org_enter_is_named_and_leaves_tree_and_fold_bindings_available() {
        let mut map = Keymap::document_defaults();
        for mode in [&ORG_MODE, &MARKDOWN_MODE] {
            map.set_modes(mode, &[], &[]);
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                Resolution::Command(Command::OrgEnter)
            );
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE)),
                Resolution::Command(Command::BackwardChar)
            );
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE)),
                Resolution::Command(Command::ForwardChar)
            );
            map.set_modes(mode, &[Mode::Tree], &[]);
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                Resolution::Command(Command::AcceptTree)
            );
        }
        assert_eq!(
            Command::OrgEnter.identity().render(NameDisplay::Qualified),
            "core/org-enter"
        );
        assert!(Command::EXECUTABLE.contains(&Command::OrgEnter));
        assert!(!Command::OrgEnter.changes_visibility());
    }

    #[test]
    fn other_window_link_is_one_named_command_in_document_and_source_modes() {
        let mut map = Keymap::document_defaults();
        for mode in [&ORG_MODE, &MARKDOWN_MODE, &RUST_MODE] {
            map.set_modes(mode, &[], &[]);
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL)),
                Resolution::Command(Command::OpenLinkOtherWindow)
            );
        }
        assert_eq!(
            Command::OpenLinkOtherWindow
                .identity()
                .render(NameDisplay::Qualified),
            "core/open-link-other-window"
        );
    }

    #[test]
    fn every_document_window_key_resolves_to_a_named_command() {
        let mut map = Keymap::document_defaults();
        let press = |code, modifiers| KeyEvent::new(code, modifiers);
        let none = KeyModifiers::NONE;
        let keys = [
            press(KeyCode::Enter, none),
            press(KeyCode::Left, none),
            press(KeyCode::Right, none),
            press(KeyCode::Up, none),
            press(KeyCode::Down, none),
            press(KeyCode::PageUp, none),
            press(KeyCode::PageDown, none),
            press(KeyCode::Char(' '), none),
            press(KeyCode::Char('s'), KeyModifiers::CONTROL),
            press(KeyCode::Char('r'), KeyModifiers::CONTROL),
            press(KeyCode::Char('l'), KeyModifiers::CONTROL),
        ]
        .into_iter()
        .chain(
            "kjlnhputbr/"
                .chars()
                .map(|ch| press(KeyCode::Char(ch), none)),
        );
        let drawers = press(KeyCode::Char('d'), none);
        for mode in [&ORG_MODE, &MARKDOWN_MODE] {
            map.set_modes(mode, &[], &[]);
            // `d` is Org mode's own key; Markdown mode binds none.
            for key in keys.clone().chain((mode == &ORG_MODE).then_some(drawers)) {
                let Resolution::Command(_) = map.feed(key) else {
                    panic!("{key:?} is not bound in {mode:?}");
                };
            }
        }
        assert_eq!(
            map.where_is(Scope::Major(FUNDAMENTAL_MODE.name), Command::NextSibling),
            ["l", "n"]
        );
        assert_eq!(
            map.where_is(Scope::Major(FUNDAMENTAL_MODE.name), Command::LineDown),
            ["k", "<down>"]
        );
        // The tree's minor map is not text input, so the major map still
        // names its keys.
        map.set_modes(&ORG_MODE, &[Mode::Tree], &[]);
        assert_eq!(
            map.feed(press(KeyCode::Char('z'), none)),
            Resolution::Command(Command::NarrowToSubtreeToggle)
        );
    }

    /// `z` toggles narrowing and `w` widens in every buffer and both
    /// trees, as commands the loop runs rather than keys a view reads.
    #[test]
    fn z_toggles_narrowing_in_every_buffer_and_tree() {
        let mut map = Keymap::document_defaults();
        let press = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
        for mode in crate::mode::MODES {
            for minors in [&[][..], &[Mode::Tree][..]] {
                map.set_modes(mode, minors, &[]);
                assert_eq!(
                    map.feed(press('z')),
                    Resolution::Command(Command::NarrowToSubtreeToggle),
                    "{mode:?} {minors:?}"
                );
                assert_eq!(
                    map.feed(press('w')),
                    Resolution::Command(Command::Widen),
                    "{mode:?} {minors:?}"
                );
            }
        }
        for command in [
            Command::NarrowToSubtreeToggle,
            Command::NarrowToSubtree,
            Command::Widen,
        ] {
            assert!(Command::EXECUTABLE.contains(&command), "{command:?}");
        }
        assert_eq!(
            Command::NarrowToSubtreeToggle
                .identity()
                .render(NameDisplay::Qualified),
            "core/outline-narrow-to-subtree-toggle"
        );
    }

    /// `?` is a global key: it opens `*help*` from every buffer, whatever
    /// its mode, and whatever Shift the terminal reports with it.
    #[test]
    fn question_mark_opens_help_from_every_buffer() {
        let mut map = Keymap::document_defaults();
        assert_eq!(map.where_is(Scope::Global, Command::Help), ["?"]);
        for mode in crate::mode::MODES {
            assert!(map
                .where_is(Scope::Major(mode.name), Command::Help)
                .is_empty());
            map.set_modes(mode, &[], &[]);
            for modifiers in [KeyModifiers::NONE, KeyModifiers::SHIFT] {
                assert_eq!(
                    map.feed(KeyEvent::new(KeyCode::Char('?'), modifiers)),
                    Resolution::Command(Command::Help),
                    "{mode:?}"
                );
            }
            // Shift and `/` from a terminal that reports the base key.
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::SHIFT)),
                Resolution::Command(Command::Help),
                "{mode:?}"
            );
        }

        // A search's text takes `?` as a character.
        map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::Isearch], &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE)),
            Resolution::Command(Command::InputSelfInsert)
        );
    }

    /// Every label a map lists is Emacs key notation that reads back as
    /// the same key.
    #[test]
    fn menu_control_aliases_are_bindings_that_can_be_removed() {
        for mode in [
            Mode::CommandPalette,
            Mode::FindFile,
            Mode::BufferSearch,
            Mode::MarkSearch,
            Mode::ChoiceList,
            Mode::Xref,
        ] {
            let mut map = Keymap::document_defaults();
            map.set_modes(&ORG_MODE, &[Mode::Minibuffer, mode], &[]);
            for modifiers in [
                KeyModifiers::NONE,
                KeyModifiers::SHIFT,
                KeyModifiers::ALT,
                KeyModifiers::CONTROL | KeyModifiers::ALT,
            ] {
                for (code, command) in [
                    (KeyCode::Esc, Command::MenuCancel),
                    (KeyCode::Enter, Command::MenuAccept),
                    (KeyCode::Backspace, Command::InputDeleteBackward),
                ] {
                    assert_eq!(
                        map.feed(KeyEvent::new(code, modifiers)),
                        Resolution::Command(command),
                        "{mode:?} {code:?} {modifiers:?}"
                    );
                }
            }
            let bindings = Arc::get_mut(&mut map.bindings).unwrap();
            for scope in [
                Scope::Minor(mode),
                Scope::Minor(Mode::Minibuffer),
                Scope::Global,
            ] {
                if let Some(root) = bindings.maps.get_mut(&scope) {
                    for code in [KeyCode::Esc, KeyCode::Enter, KeyCode::Backspace] {
                        root.children
                            .remove(&KeyChord::from(KeyEvent::new(code, KeyModifiers::NONE)));
                    }
                }
            }
            for code in [KeyCode::Esc, KeyCode::Enter, KeyCode::Backspace] {
                assert_eq!(
                    map.feed(KeyEvent::new(code, KeyModifiers::NONE)),
                    Resolution::Unbound,
                    "{mode:?} {code:?}"
                );
            }
        }
    }

    #[test]
    fn binding_labels_read_back_as_the_same_keys() {
        let map = Keymap::document_defaults();
        let mut scopes = vec![Scope::Override, Scope::Global];
        scopes.extend(
            crate::mode::MODES
                .iter()
                .map(|mode| Scope::Major(mode.name)),
        );
        scopes.extend(map.minor_modes().into_iter().map(Scope::Minor));
        for scope in scopes {
            for (keys, command) in map.bindings(scope) {
                let chords = kbd(&keys).unwrap_or_else(|error| panic!("{keys}: {error}"));
                let label: Vec<_> = chords.into_iter().map(KeyChord::label).collect();
                assert_eq!(label.join(" "), keys, "{command:?}");
            }
        }
        assert_eq!(kbd("SPC").unwrap()[0].label(), "SPC");
        assert_eq!(kbd("<prior>").unwrap()[0].label(), "<prior>");
        assert_eq!(kbd("<f7>").unwrap()[0].label(), "<f7>");
    }

    #[test]
    fn f_is_a_prefix_for_fold_depth_in_outline_modes() {
        let feed = |map: &mut Keymap, code| map.feed(KeyEvent::new(code, KeyModifiers::NONE));
        let mut map = Keymap::document_defaults();
        map.set_modes(&ORG_MODE, &[], &[]);
        for digit in 0..=5u8 {
            assert_eq!(
                feed(&mut map, KeyCode::Char('f')),
                Resolution::Prefix,
                "f {digit}"
            );
            assert_eq!(
                feed(&mut map, KeyCode::Char(char::from(b'0' + digit))),
                Resolution::Command(Command::FoldLevel(digit))
            );
        }
        for (code, command) in [
            (KeyCode::Right, Command::FoldMoreLevels),
            (KeyCode::Up, Command::FoldMoreLevels),
            (KeyCode::Left, Command::FoldFewerLevels),
            (KeyCode::Down, Command::FoldFewerLevels),
        ] {
            assert_eq!(feed(&mut map, KeyCode::Char('f')), Resolution::Prefix);
            assert_eq!(feed(&mut map, code), Resolution::Command(command));
        }
        // Digits stop at 5: the arrows cover deeper levels.
        for digit in ['6', '7', '8', '9'] {
            feed(&mut map, KeyCode::Char('f'));
            assert!(
                !matches!(feed(&mut map, KeyCode::Char(digit)), Resolution::Command(_)),
                "f {digit}"
            );
        }
        // The prefix exposes each bound continuation through the resolver.
        feed(&mut map, KeyCode::Char('f'));
        let choices = map.which_key_choices().unwrap();
        assert!(choices
            .entries
            .iter()
            .any(|choice| choice.key == "0" && choice.command == Some(Command::FoldLevel(0))));
        assert!(choices.entries.iter().any(
            |choice| choice.key == "<right>" && choice.command == Some(Command::FoldMoreLevels)
        ));
        assert!(choices.entries.iter().any(
            |choice| choice.key == "<left>" && choice.command == Some(Command::FoldFewerLevels)
        ));
        // Every digit shares one name and one doc.
        assert!(Command::FoldLevel(2).is_same_command(Command::FoldLevel(5)));
        assert!(!Command::FoldLevel(2).is_same_command(Command::FoldMoreLevels));
    }

    #[test]
    fn tab_is_org_cycle_and_shift_tab_org_shifttab_in_outline_modes() {
        let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
        let backtabs = [
            KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT),
        ];
        let mut map = Keymap::document_defaults();
        for mode in [&ORG_MODE, &MARKDOWN_MODE] {
            map.set_modes(mode, &[], &[]);
            assert_eq!(map.feed(tab), Resolution::Command(Command::OrgCycle));
            for backtab in backtabs {
                assert_eq!(map.feed(backtab), Resolution::Command(Command::OrgShifttab));
            }
        }
        assert_eq!(
            Command::OrgCycle.identity(),
            CommandName::global("org-cycle")
        );
        assert_eq!(
            Command::OrgShifttab.identity(),
            CommandName::global("org-shifttab")
        );
        // A text search keeps TAB for its word completion.
        map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::Isearch], &[]);
        assert_eq!(
            map.feed(tab),
            Resolution::Command(Command::IsearchCompleteWord)
        );
        // Source modes leave TAB to the source view.
        map.set_modes(&RUST_MODE, &[], &[]);
        assert_eq!(map.feed(tab), Resolution::Unbound);
    }

    #[test]
    fn native_keys_and_search_completion_are_resolved_commands() {
        let mut map = Keymap::document_defaults();
        let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
        for mode in [&ORG_MODE, &MARKDOWN_MODE] {
            map.set_modes(mode, &[], &[]);
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::ALT)),
                Resolution::Command(Command::KillBuffer)
            );
            map.set_modes(mode, &[Mode::Minibuffer, Mode::HeadingSearch], &[]);
            assert_eq!(map.feed(tab), Resolution::Command(Command::MenuNext));
            map.set_modes(mode, &[Mode::Minibuffer, Mode::Isearch], &[]);
            assert_eq!(
                map.feed(tab),
                Resolution::Command(Command::IsearchCompleteWord)
            );
            for ch in ['g', 's'] {
                assert_eq!(
                    map.feed(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)),
                    Resolution::Command(Command::InputSelfInsert)
                );
                assert!(map.which_key_choices().is_none());
            }
        }
        map.set_modes(&ORG_MODE, &[Mode::Tree], &[]);
        map.bind_kbd_in(Scope::Minor(Mode::Tree), "a", Command::IsearchForward)
            .unwrap();
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)),
            Resolution::Command(Command::IsearchForward)
        );
        map.bind_kbd_in(Scope::Override, "<next>", Command::HalfPageUp)
            .unwrap();
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE)),
            Resolution::Command(Command::HalfPageUp)
        );
        assert!(!Command::IsearchCompleteWord.available(&CommandContext::for_mode(&ORG_MODE)));
        let mut context = CommandContext::for_mode(&ORG_MODE);
        context.native_search = Some(Mode::Isearch);
        assert!(Command::IsearchCompleteWord.available(&context));
    }

    #[test]
    fn key_labels_use_emacs_names() {
        let label = |code| KeyChord::from(KeyEvent::new(code, KeyModifiers::NONE)).label();
        assert_eq!(label(KeyCode::F(7)), "<f7>");
        assert_eq!(label(KeyCode::Insert), "<insert>");
        assert_eq!(label(KeyCode::Delete), "<delete>");
        assert_eq!(label(KeyCode::Menu), "<menu>");
        assert_eq!(label(KeyCode::Pause), "<pause>");
    }

    #[test]
    fn which_key_lists_only_effective_continuations_and_keeps_prefix() {
        let mut map = Keymap::document_defaults();
        map.bind_kbd_in(Scope::Minor(Mode::Tree), "x z", Command::Quit)
            .unwrap();
        map.set_modes(&ORG_MODE, &[Mode::Tree], &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
            Resolution::Prefix
        );
        let choices = map.which_key_choices().unwrap();
        assert_eq!(choices.prefix, "x");
        assert!(choices
            .entries
            .iter()
            .any(|choice| choice.key == "z" && choice.command == Some(Command::Quit)));
        assert!(
            choices
                .entries
                .iter()
                .any(|choice| choice.key == "f"
                    && choice.command == Some(crate::mode::OPEN_DIRECTORY))
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE)),
            Resolution::Command(crate::mode::OPEN_DIRECTORY)
        );
    }

    #[test]
    fn which_key_controls_defer_to_pending_binding_and_override() {
        let mut map = Keymap::document_defaults();
        map.set_modes(&ORG_MODE, &[], &[]);
        let x = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
        let next = KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE);
        assert_eq!(map.feed(x), Resolution::Prefix);
        assert_eq!(map.which_key_control(next), Some(Command::WhichKeyNextPage));
        assert!(map.which_key_choices().is_some());
        map.bind_kbd_in(Scope::Global, "x <next>", Command::ShowLog)
            .unwrap();
        assert_eq!(map.which_key_control(next), None);
        map.bind_kbd_in(Scope::Override, "<next>", Command::Quit)
            .unwrap();
        assert!(!map
            .which_key_choices()
            .unwrap()
            .entries
            .iter()
            .any(|choice| choice.key == "<next>"));
    }
    #[test]
    fn control_l_recenters_tree_and_keeps_local_menu_bindings() {
        let mut map = Keymap::document_defaults();
        let key = KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL);
        for mode in [None, Some(Mode::Tree)] {
            map.set_modes(&ORG_MODE, &mode.into_iter().collect::<Vec<_>>(), &[]);
            assert_eq!(
                map.feed(key),
                Resolution::Command(if mode == Some(Mode::Tree) {
                    Command::Recenter
                } else {
                    Command::RecenterOrReload
                })
            );
        }
        for mode in [
            Mode::Isearch,
            Mode::HeadingSearch,
            Mode::TreeSearch,
            Mode::MarkSearch,
            Mode::BufferSearch,
            Mode::CommandPalette,
            Mode::Xref,
            Mode::ChoiceList,
        ] {
            map.set_modes(&ORG_MODE, &[Mode::Minibuffer, mode], &[]);
            assert_eq!(map.feed(key), Resolution::Command(Command::Recenter));
        }
        for (mode, command) in [
            (Mode::EntrySearch, Command::EntryParent),
            (Mode::FindFile, Command::FindFileParentDirectory),
        ] {
            map.set_modes(&ORG_MODE, &[Mode::Minibuffer, mode], &[]);
            assert_eq!(map.feed(key), Resolution::Command(command));
        }
    }
    #[test]
    fn picker_commands_require_live_selection_owner_capabilities() {
        let commands: Vec<_> = Mode::Picker
            .commands()
            .filter(|command| !matches!(command, Command::PickerAccept | Command::PickerCancel))
            .collect();
        assert_eq!(commands.len(), 4);
        for mode in [&ORG_MODE, &crate::mode::DIRECTORY_MODE] {
            let mut context = CommandContext::for_mode(mode);
            for command in &commands {
                assert!(!command.available(&context));
            }
            context.picker_active = true;
            for command in &commands {
                assert!(!command.available(&context));
            }
            context.entries_live = true;
            for command in &commands {
                assert!(command.available(&context));
            }
            context.window_input = false;
            for command in &commands {
                assert!(!command.available(&context));
            }
        }
        for (command, name) in [
            (
                Command::PickerToggleSelection,
                "core/picker-toggle-selection",
            ),
            (Command::PickerCollectFile, "core/picker-collect-file"),
            (Command::PickerClearSelection, "core/picker-clear-selection"),
            (
                Command::PickerReviewSelection,
                "core/picker-review-selection",
            ),
        ] {
            assert_eq!(command.identity().render(NameDisplay::Qualified), name);
        }
        assert_eq!(
            Mode::Picker.name().render(NameDisplay::Qualified),
            "core/picker-mode"
        );
    }

    #[test]
    fn standalone_picker_admission_keeps_the_entry_owner_and_named_outcomes() {
        let mut context = CommandContext::for_mode(&crate::mode::DIRECTORY_MODE);
        context.entries_live = true;
        context.picker_active = true;
        assert!(Command::OpenProjectFile.available(&context));
        assert!(Command::Help.available(&context));
        assert!(!Command::PickerAccept.available(&context));
        assert!(!Command::PickerCancel.available(&context));
        context.pick_invocation = true;
        for command in [
            Command::OpenProjectFile,
            Command::OpenMarkedBuffer,
            Command::ShowLog,
            Command::Help,
            Command::PickerMode,
            Command::SetMajorMode(&crate::mode::ORG_MODE),
            Command::PreviousBuffer,
            Command::NextBuffer,
            Command::SplitWindowBelow,
            Command::SplitWindowRight,
            Command::OtherWindow,
            Command::PreviewOpenPoint,
            Command::EditInEditor,
        ] {
            assert!(!command.standalone_pick_allowed(), "{command:?}");
            assert!(!command.available(&context), "{command:?}");
        }
        for command in [
            Command::PickerAccept,
            Command::PickerCancel,
            Command::PickerToggleSelection,
            Command::PickerCollectFile,
            Command::PickerReviewSelection,
            Command::MenuAccept,
            Command::Execute,
            Command::ZoxideJump,
            Command::EntryParent,
            Command::Suspend,
            Command::Quit,
        ] {
            assert!(command.standalone_pick_allowed(), "{command:?}");
            assert!(command.available(&context), "{command:?}");
        }
        for command in [
            Command::InputDeleteBackward,
            Command::InputSelfInsert,
            Command::EntrySelectRow,
            Command::PreviewScrollDown,
            Command::MenuCancel,
        ] {
            assert!(command.standalone_pick_allowed(), "{command:?}");
            assert!(
                !command.available(&context),
                "payload command must stay out of M-x"
            );
        }
        for (command, name) in [
            (Command::PickerAccept, "core/picker-accept"),
            (Command::PickerCancel, "core/picker-cancel"),
        ] {
            assert_eq!(command.identity().render(NameDisplay::Qualified), name);
            assert!(Command::EXECUTABLE.contains(&command));
        }
    }

    #[test]
    fn picker_map_layers_collection_over_directory_query_editing() {
        let mut map = Keymap::document_defaults();
        let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
        map.set_modes(
            &crate::mode::DIRECTORY_MODE,
            &[Mode::Minibuffer, Mode::EntrySearch],
            &[],
        );
        assert_ne!(
            map.feed(tab),
            Resolution::Command(Command::PickerToggleSelection)
        );
        map.set_modes(
            &crate::mode::DIRECTORY_MODE,
            &[Mode::Minibuffer, Mode::EntrySearch, Mode::Picker],
            &[],
        );
        assert_eq!(
            map.feed(tab),
            Resolution::Command(Command::PickerToggleSelection)
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)),
            Resolution::Command(Command::PickerCollectFile)
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)),
            Resolution::Command(Command::InputStart)
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE)),
            Resolution::Command(Command::InputSelfInsert)
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            Resolution::Command(Command::MenuNext)
        );
    }
    #[test]
    fn picker_mode_activation_uses_entry_window_capability() {
        assert_eq!(
            Command::PickerMode
                .identity()
                .render(NameDisplay::Qualified),
            "core/picker-mode"
        );
        assert!(Command::named().any(|command| command == Command::PickerMode));

        for mode in [&ORG_MODE, &crate::mode::DIRECTORY_MODE] {
            let mut context = CommandContext::for_mode(mode);
            assert!(!Command::PickerMode.available(&context));
            context.entries_live = true;
            assert!(Command::PickerMode.available(&context));
            context.picker_active = true;
            assert!(Command::PickerMode.available(&context));
            context.window_input = false;
            assert!(!Command::PickerMode.available(&context));
        }
    }
    #[test]
    fn zoxide_jump_is_named_and_bound_in_each_invoking_interface() {
        let mut map = Keymap::document_defaults();
        let key = KeyEvent::new(KeyCode::Char('z'), KeyModifiers::ALT);
        for minors in [
            &[][..],
            &[Mode::Minibuffer, Mode::EntrySearch][..],
            &[Mode::Minibuffer, Mode::FindFile][..],
            &[Mode::Minibuffer, Mode::Zoxide][..],
        ] {
            map.set_modes(&ORG_MODE, minors, &[]);
            assert_eq!(map.feed(key), Resolution::Command(Command::ZoxideJump));
        }
        assert_eq!(
            Command::ZoxideJump
                .identity()
                .render(NameDisplay::Qualified),
            "core/zoxide-jump"
        );
        assert_eq!(
            Mode::Zoxide.name().render(NameDisplay::Qualified),
            "core/zoxide-mode"
        );
        assert!(Command::named().any(|command| command == Command::ZoxideJump));

        for mode in [&ORG_MODE, &crate::mode::DIRECTORY_MODE] {
            let mut context = CommandContext::for_mode(mode);
            assert!(Command::ZoxideJump.available(&context));
            context.window_input = false;
            assert!(!Command::ZoxideJump.available(&context));
            context.window_input = true;
            context.pick_invocation = true;
            assert!(Command::ZoxideJump.available(&context));
        }
    }

    #[test]
    fn printable_fallback_is_optional_map_data_with_ordinary_precedence() {
        let mut map = Keymap::default();
        let lower = Mode::Custom(1);
        let upper = Mode::Custom(2);
        let key = KeyEvent::new(KeyCode::Char('界'), KeyModifiers::NONE);
        map.set_modes(&ORG_MODE, &[lower, upper], &[]);
        assert_eq!(map.feed(key), Resolution::Unbound);
        map.set_typing_command(lower, Some(Command::InputSelfInsert));
        assert_eq!(map.feed(key), Resolution::Command(Command::InputSelfInsert));
        map.set_typing_command(upper, Some(Command::InputEnd));
        assert_eq!(
            map.resolve_single_with_evidence(key),
            (
                Resolution::Command(Command::InputEnd),
                Some(ResolutionEvidence {
                    map: ResolvedMap::Fallback(upper),
                    sequence_len: 1
                })
            )
        );
        assert_eq!(map.feed(key), Resolution::Command(Command::InputEnd));
        map.set_typing_command(upper, None);
        assert_eq!(map.feed(key), Resolution::Command(Command::InputSelfInsert));
        map.set_modes(&ORG_MODE, &[upper], &[]);
        assert_eq!(map.feed(key), Resolution::Unbound);
        map.set_modes(&ORG_MODE, &[lower, Mode::Confirm], &[]);
        assert_eq!(map.feed(key), Resolution::Unbound);
        map.set_modes(&ORG_MODE, &[lower], &[]);
        for modifiers in [
            KeyModifiers::CONTROL,
            KeyModifiers::ALT,
            KeyModifiers::SUPER,
        ] {
            assert_eq!(
                map.feed(KeyEvent::new(key.code, modifiers)),
                Resolution::Unbound
            );
        }
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE)),
            Resolution::Unbound
        );
        map.bind_kbd_in(Scope::Minor(lower), "界", Command::MenuNext)
            .unwrap();
        assert_eq!(map.feed(key), Resolution::Command(Command::MenuNext));
        assert_eq!(
            map.last_resolution().unwrap().map,
            ResolvedMap::Scope(Scope::Minor(lower))
        );
        map.bind_kbd_in(Scope::Minor(lower), "a b", Command::MenuPrevious)
            .unwrap();
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)),
            Resolution::Prefix
        );
        assert_eq!(map.feed(key), Resolution::Undefined);
        assert_eq!(map.last_resolution(), None);
    }

    #[test]
    fn warm_printable_fallback_and_shared_query_edits_allocate_nothing() {
        let mut map = Keymap::document_defaults();
        let key = KeyEvent::new(KeyCode::Char('界'), KeyModifiers::NONE);
        let mut query = String::with_capacity(64);
        let mut cursor = 0;
        for mode in [
            Mode::EntrySearch,
            Mode::Isearch,
            Mode::TreeSearch,
            Mode::Zoxide,
            Mode::FindFile,
            Mode::BufferSearch,
            Mode::MarkSearch,
            Mode::CommandPalette,
            Mode::Xref,
            Mode::ChoiceList,
        ] {
            map.set_modes(&ORG_MODE, &[Mode::Minibuffer, mode], &[]);
            map.feed(key);
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..100 {
                    let Resolution::Command(command) = map.feed(key) else {
                        panic!("typing command");
                    };
                    assert_eq!(command, Command::InputSelfInsert);
                    assert_eq!(
                        super::super::search_ui::edit_search_query(
                            &mut query,
                            &mut cursor,
                            Some(command),
                            Some(key)
                        ),
                        super::super::search_ui::QueryEdit::Changed
                    );
                    assert_eq!(
                        super::super::search_ui::edit_search_query(
                            &mut query,
                            &mut cursor,
                            Some(Command::InputDeleteBackward),
                            None
                        ),
                        super::super::search_ui::QueryEdit::Changed
                    );
                }
            });
            assert_eq!(allocations, 0, "{mode:?}");
            assert!(query.is_empty());
            assert_eq!(cursor, 0);
        }
    }

    #[test]
    fn overlay_typing_uses_shared_fallback_with_binding_and_owner_precedence() {
        let key = KeyEvent::new(KeyCode::Char('界'), KeyModifiers::NONE);
        for mode in [
            Mode::FindFile,
            Mode::BufferSearch,
            Mode::MarkSearch,
            Mode::CommandPalette,
            Mode::Xref,
            Mode::ChoiceList,
        ] {
            let mut map = Keymap::document_defaults();
            map.set_modes(&ORG_MODE, &[Mode::Minibuffer, mode], &[]);
            let expected = (
                Resolution::Command(Command::InputSelfInsert),
                Some(ResolutionEvidence {
                    map: ResolvedMap::Fallback(mode),
                    sequence_len: 1,
                }),
            );
            assert_eq!(map.resolve_single_with_evidence(key), expected, "{mode:?}");
            assert_eq!(map.feed(key), expected.0, "{mode:?}");
            assert_eq!(map.last_resolution(), expected.1);
            assert_eq!(
                map.feed(KeyEvent::new(key.code, KeyModifiers::SHIFT)),
                expected.0
            );
            assert_eq!(
                map.feed(KeyEvent::new(key.code, KeyModifiers::ALT)),
                Resolution::Unbound
            );
            map.set_modes(&ORG_MODE, &[Mode::Minibuffer], &[]);
            assert_eq!(map.feed(key), Resolution::Unbound, "inactive {mode:?}");
            map.set_modes(&ORG_MODE, &[Mode::Minibuffer, mode], &[]);
            map.bind_kbd_in(Scope::Minor(mode), "界", Command::MenuNext)
                .unwrap();
            assert_eq!(map.feed(key), Resolution::Command(Command::MenuNext));
            assert_eq!(
                map.last_resolution().unwrap().map,
                ResolvedMap::Scope(Scope::Minor(mode))
            );
            map.bind_kbd_in(Scope::Minor(mode), "z z", Command::MenuPrevious)
                .unwrap();
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE)),
                Resolution::Prefix
            );
            assert_eq!(map.feed(key), Resolution::Undefined);
        }
    }

    #[test]
    fn entry_and_native_search_share_the_minibuffer_self_insert_identity() {
        let mut map = Keymap::document_defaults();
        for mode in [
            Mode::EntrySearch,
            Mode::Zoxide,
            Mode::Isearch,
            Mode::HeadingSearch,
            Mode::TreeSearch,
        ] {
            map.set_modes(&ORG_MODE, &[Mode::Minibuffer, mode], &[]);
            let key = KeyEvent::new(KeyCode::Char('界'), KeyModifiers::NONE);
            assert_eq!(
                map.feed(key),
                Resolution::Command(Command::InputSelfInsert),
                "{mode:?}"
            );
            assert_eq!(
                map.last_resolution.unwrap().map,
                ResolvedMap::Fallback(mode)
            );
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)),
                Resolution::Command(Command::InputStart)
            );
        }
        for mode in [Mode::EntrySearch, Mode::Zoxide] {
            map.set_modes(&ORG_MODE, &[Mode::Minibuffer, mode], &[]);
            assert_eq!(
                map.feed_paste(),
                Resolution::Command(Command::InputSelfInsert)
            );
        }
    }

    #[test]
    fn zoxide_menu_reuses_query_and_selection_commands() {
        let mut map = Keymap::document_defaults();
        map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::Zoxide], &[]);
        for (key, command) in [
            (
                KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
                Command::MenuNext,
            ),
            (
                KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
                Command::MenuPrevious,
            ),
            (
                KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
                Command::EntryNextMatch,
            ),
            (
                KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
                Command::EntryPreviousMatch,
            ),
            (
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                Command::MenuAccept,
            ),
            (
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                Command::MenuCancel,
            ),
            (
                KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL),
                Command::MenuCancel,
            ),
            (
                KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
                Command::InputStart,
            ),
            (
                KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
                Command::InputSelfInsert,
            ),
        ] {
            assert_eq!(map.feed(key), Resolution::Command(command));
        }
        assert_eq!(
            map.feed_paste(),
            Resolution::Command(Command::InputSelfInsert)
        );
    }
    #[test]
    fn pointer_labels_share_binding_modifiers_and_cover_all_gestures() {
        for (kind, expected) in [
            (MouseEventKind::Down(MouseButton::Left), "<down-mouse-1>"),
            (MouseEventKind::Up(MouseButton::Middle), "<mouse-2>"),
            (MouseEventKind::Drag(MouseButton::Right), "<drag-mouse-3>"),
            (MouseEventKind::Moved, "<mouse-motion>"),
            (MouseEventKind::ScrollUp, "<wheel-up>"),
            (MouseEventKind::ScrollDown, "<wheel-down>"),
            (MouseEventKind::ScrollLeft, "<wheel-left>"),
            (MouseEventKind::ScrollRight, "<wheel-right>"),
        ] {
            let mouse = MouseEvent {
                kind,
                column: 0,
                row: 0,
                modifiers: KeyModifiers::CONTROL | KeyModifiers::META | KeyModifiers::SHIFT,
            };
            assert_eq!(mouse_label(mouse), format!("C-M-S-{expected}"));
        }
    }
}
