//! Named commands and multi-key bindings for document and menu modes.
//! A menu's local minor map precedes the shared minibuffer map, so its
//! bindings can override editing defaults without copying the whole map.

use crate::command_name::{Name, NameDisplay, Namespace};
use crate::document::OrgCapabilities as _;
use crate::mode::ModeCapabilities as _;
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use pere_core::mode::{MajorMode, MinorMode};
use std::{collections::HashMap, sync::Arc};

use super::input_orchestration::{
    ActiveFor, MinorModeFacts, MinorModes, ScrollBurst, active_minor_modes,
};
use super::window::WindowId;

mod minor;
pub(crate) mod registry;

pub(in crate::tui) use minor::BUILTIN as BUILTIN_MINOR_MODES;
pub(in crate::tui) use minor::{BufferModeDefaults, BufferModeToggles};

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
    Some(shifted_char(ch))
}

/// The character Shift types on a US keyboard from `ch`'s key; a character
/// with no such mapping (one that already is the shifted form) stays.
fn shifted_char(ch: char) -> char {
    match ch {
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
    }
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
    UpMouse(u8),
    DragMouse(u8),
    MouseMotion,
    WheelUp,
    WheelDown,
}

impl ChordKey {
    /// Whether the pointer presses this chord: a screen area, a button,
    /// motion (hover) or the wheel.
    fn is_pointer(self) -> bool {
        match self {
            Self::Key(_) | Self::Paste => false,
            Self::Area(_)
            | Self::DownMouse(_)
            | Self::UpMouse(_)
            | Self::DragMouse(_)
            | Self::MouseMotion
            | Self::WheelUp
            | Self::WheelDown => true,
        }
    }
}

/// Which bindings a listing shows: `*help*` lists every binding, `M-x`
/// and prose only the ones typed on the keyboard.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum BindingInputs {
    All,
    /// Leave out sequences with a mouse, wheel or hover event.
    Keyboard,
}

/// A screen area that is not a window's text, as a mouse prefix key.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum PointerArea {
    Body,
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
    DirectoryRoot,
    DirectoryLinkSegment,
    DirectoryPreview,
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
        // Alt or Control with a shifted punctuation key: kitty-protocol
        // terminals report the key's character plus Shift, as the base key
        // or as the shifted character itself. A printable character is the
        // key itself, so `M-{` binds `M-{` from every terminal.
        if let KeyCode::Char(ch) = key.code
            && key.modifiers.contains(KeyModifiers::SHIFT)
            && !ch.is_alphabetic()
        {
            return Self {
                key: ChordKey::Key(KeyCode::Char(shifted_char(ch))),
                modifiers: chord_modifiers(key.modifiers - KeyModifiers::SHIFT),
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
    /// End the session (`core/exit`).
    Quit,
    /// End the session without emitting a result (`core/exit-quietly`).
    QuitQuietly,
    /// End the session asking its caller to change to the session's
    /// directory (`core/session-exit-cd`).
    SessionExitCd,
    Start,
    End,
    EditInEditor,
    /// Copy an Org link to point to the system clipboard.
    StoreLink,
    Suspend,
    ZoxideJump,
    ZoxideProjects,
    ZoxideOpenListing,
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
    ModelineOpenPath,
    ModelineHoverPath,
    /// Resize side-by-side windows by dragging the divider between them.
    MouseDragVerticalLine,
    MouseSetPoint,
    MouseDragRegion,
    MouseExtendRegion,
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
    SelectionDwim,
    ShowSelections,
    SelectionsVisit,
    SelectionsRemove,
    SelectionsCopy,
    SelectionsCopyAll,
    SelectionsMoveUp,
    SelectionsMoveDown,
    PickerCollectFile,
    PickerClearSelection,
    PickerReviewSelection,
    PickerAccept,
    PickerCancel,
    PickerBrowse,
    EntrySearch,
    EntryNextMatch,
    EntryPreviousMatch,
    EntrySelectRow,
    EntrySelectOrAcceptRow,
    EntryRootClick,
    EntryRootHover,
    EntryLinkClick,
    EntryLinkHover,
    EntryPreviewClick,
    EntryPreviewHover,
    EntryParent,
    EntryFollowLink,
    EntryToggleRoot,
    EntryHistoryBack,
    EntryHistoryForward,
    EntryRefresh,
    EntryHidden,
    EntryIgnore,
    EntryContentScope,
    EntryContentView,
    EntryCycleKinds,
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
    KillRingSave,
    CopyRegionVisible,
    SetMark,
    ExchangePointAndMark,
    MarkWholeBuffer,
    DeactivateMark,
    PopGlobalMark,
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
    ForwardParagraph,
    BackwardParagraph,
    PageDown,
    HalfPageDown,
    HalfPageUp,
    /// Show the buffer on screen again in this major mode (`M-x org-mode`).
    SetMajorMode(&'static MajorMode),
    /// Switch a minor mode on or off in the selected window (`M-x
    /// ext/demo-mode`); named as the mode, as `SetMajorMode` is.
    ToggleMinorMode(&'static MinorMode),
    /// A session-lifetime command record registered before input begins.
    Registered(&'static registry::CommandDescriptor),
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

/// A resolved invocation retained across a command wait.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ResolvedCommand {
    pub command: Command,
    pub shift_translated: bool,
}

impl From<Command> for ResolvedCommand {
    fn from(command: Command) -> Self {
        Self {
            command,
            shift_translated: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ResolutionEvidence {
    pub map: ResolvedMap,
    /// Chord count, including the prefix, saturated to the trace's range.
    pub sequence_len: u32,
    pub shift_translated: bool,
}

impl ResolutionEvidence {
    #[inline]
    fn new(map: ResolvedMap, sequence_len: usize, shift_translated: bool) -> Self {
        Self {
            map,
            // Trace lengths already saturate at u32::MAX; u32 leaves room for
            // the translation flag without widening this hot copied record.
            sequence_len: u32::try_from(sequence_len).unwrap_or(u32::MAX),
            shift_translated,
        }
    }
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

/// A minor mode: a handle the viewer's code names for each built-in
/// record ([`Mode::record`]), or a record a package or an extension
/// registers. A built-in record is always named by its handle, so one mode
/// has one value.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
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
    /// Prepared card metadata activates this buffer-local mode.
    Card,
    CompanionPreview,
    Region,
    /// A minor mode without a built-in handle: a package's or an
    /// extension's.
    Record(&'static MinorMode),
}

impl Mode {
    /// The mode's name, in the namespace of the mode: every built-in one
    /// is in `core` (`core/find-file-mode`).
    pub(crate) fn name(self) -> Name {
        self.record().name
    }

    /// The mode's name without its namespace and `-mode`: the part of its
    /// commands' names that says where they belong (`find-file` in
    /// `core/find-file-toggle-root`).
    pub(super) fn stem(self) -> &'static str {
        self.record().stem()
    }

    /// The mode of `record`: its built-in handle, if it has one, so one
    /// mode has one value.
    pub(crate) fn of(record: &'static MinorMode) -> Self {
        BUILTIN_MINOR_MODES
            .iter()
            .copied()
            .find(|mode| mode.record() == record)
            .unwrap_or(Self::Record(record))
    }
}

#[cfg(any(feature = "ext", test))]
pub(crate) use crate::command_name::split_qualified;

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

    /// Whether `name` is this command's qualified name, compared without
    /// rendering either.
    pub(crate) fn is_named(self, name: Name) -> bool {
        self.namespace == name.namespace
            && match self.mode {
                None => self.short == name.local,
                Some(mode) => {
                    name.local
                        .strip_prefix(mode.stem())
                        .and_then(|rest| rest.strip_prefix('-'))
                        == Some(self.short)
                }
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
}

/// The binding trees of every scope: built once, then shared, immutable, by
/// every window's [`Keymap`].
#[derive(Default)]
pub(crate) struct KeyBindings {
    maps: HashMap<Scope, KeyNode>,
    #[cfg(test)]
    retirement_probe: std::sync::Mutex<Option<registry::RetirementProbe>>,
}

impl Clone for KeyBindings {
    fn clone(&self) -> Self {
        Self {
            maps: self.maps.clone(),
            #[cfg(test)]
            retirement_probe: Default::default(),
        }
    }
}

/// One window's active scope stack and pending prefix. Each window owns its
/// own, so a prefix begun in one window never completes in another.
#[derive(Default)]
pub(crate) struct KeyState {
    active: Vec<Scope>,
    /// How many of `active` a lookup searches: up to and including the
    /// first exclusive minor map, decided when the stack is rebuilt.
    searched: usize,
    /// The modes `active` was last built from, so an unchanged key skips
    /// comparing the whole stack.
    requested: Option<(&'static MajorMode, MinorModes)>,
    pending: Vec<KeyChord>,
    /// The minor modes the user switched on in this window.
    enabled: EnabledModes,
}

/// The minor modes a user switched on in one window, held inline so the
/// per-key mode setup reads them without allocating.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct EnabledModes([Option<Mode>; EnabledModes::CAPACITY]);

impl EnabledModes {
    /// The most minor modes one window can have switched on.
    pub(crate) const CAPACITY: usize = 4;

    /// The switched-on modes, in the order they were switched on.
    pub(crate) fn iter(&self) -> impl Iterator<Item = Mode> + '_ {
        self.0.iter().flatten().copied()
    }

    /// Whether `mode` is in the set.
    pub(crate) fn contains(&self, mode: Mode) -> bool {
        self.0.contains(&Some(mode))
    }

    /// Add `mode` to a set with a free slot; a full set stays as it is.
    pub(crate) fn insert(&mut self, mode: Mode) {
        if !self.contains(mode)
            && let Some(slot) = self.0.iter_mut().find(|slot| slot.is_none())
        {
            *slot = Some(mode);
        }
    }

    /// Switch `mode` off if it is on, else on; whether it is on now. A
    /// window with every slot taken refuses another mode.
    fn toggle(&mut self, mode: Mode) -> Result<bool, String> {
        if let Some(slot) = self.0.iter_mut().find(|slot| **slot == Some(mode)) {
            *slot = None;
            return Ok(false);
        }
        let slot = self
            .0
            .iter_mut()
            .find(|slot| slot.is_none())
            .ok_or_else(|| {
                format!(
                    "At most {} minor modes can be on in one window",
                    Self::CAPACITY
                )
            })?;
        *slot = Some(mode);
        Ok(true)
    }
}

/// A frame's key input: shared bindings, the focused window's key state,
/// and the parked states of its other windows.
#[cfg_attr(test, derive(Default))]
pub(crate) struct Keymap {
    bindings: Arc<KeyBindings>,
    bindings_generation: crate::mode::Generation,
    registry: Arc<registry::Registry>,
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
    pub(in crate::tui) fn input_version(&self) -> crate::mode::InputVersion {
        self.bindings_generation.capture()
    }
    pub(in crate::tui) fn bindings_revision(&self) -> u64 {
        self.bindings_generation.get()
    }
    /// The same immutable snapshot the session lends to named consumers.
    pub(in crate::tui) fn registry(&self) -> &Arc<registry::Registry> {
        &self.registry
    }

    #[allow(dead_code)] // C1115 claims manifest namespaces before session construction.
    pub(in crate::tui) fn claim_namespace(
        &mut self,
        root: &str,
    ) -> Result<registry::ExtensionNamespace, String> {
        Arc::get_mut(&mut self.registry)
            .ok_or_else(|| "registration is complete before sharing the session".to_owned())?
            .claim_namespace(root)
    }

    /// Publish a complete batch and its bindings together, before sharing.
    #[allow(dead_code)] // C1115 is the first production registrar.
    pub(in crate::tui) fn register_commands(
        &mut self,
        owner: &registry::ExtensionNamespace,
        specs: &[registry::CommandSpec<'_>],
    ) -> Result<Vec<Command>, String> {
        if Arc::strong_count(&self.bindings) != 1 {
            return Err("bindings are already shared".into());
        }
        let registered = Arc::get_mut(&mut self.registry)
            .ok_or_else(|| "registration is complete before sharing the session".to_owned())?
            .register_commands(owner, specs)?;
        for (command, keys) in &registered {
            if !keys.is_empty() {
                self.bind(keys, *command);
            }
        }
        Ok(registered.into_iter().map(|(command, _)| command).collect())
    }

    /// Register an extension's minor mode with its commands, and bind its
    /// keys in its own map, before the bindings are shared.
    #[allow(dead_code)] // C1115 registers extension minor modes before sharing bindings.
    pub(in crate::tui) fn register_minor_mode(
        &mut self,
        owner: &registry::ExtensionNamespace,
        spec: registry::MinorModeSpec<'_>,
    ) -> Result<(Mode, Vec<Command>), String> {
        if Arc::strong_count(&self.bindings) != 1 {
            return Err("bindings are already shared".into());
        }
        let (record, commands, keys) = Arc::get_mut(&mut self.registry)
            .ok_or("registration is complete before sharing the session")?
            .register_minor_mode(owner, spec)?;
        let mode = Mode::of(record);
        for (keys, command) in keys {
            self.bind_in(Scope::Minor(mode), &keys, command);
        }
        Ok((mode, commands))
    }

    #[allow(dead_code)] // C1115 registers extension modes before sharing bindings.
    pub(in crate::tui) fn register_mode(
        &mut self,
        owner: &registry::ExtensionNamespace,
        spec: registry::ModeSpec<'_>,
    ) -> Result<&'static MajorMode, String> {
        if Arc::strong_count(&self.bindings) != 1 {
            return Err("bindings are already shared".into());
        }
        let (mode, keys) = Arc::get_mut(&mut self.registry)
            .ok_or("registration is complete before sharing the session")?
            .register_mode(owner, spec)?;
        for (keys, command) in keys {
            self.bind_in(Scope::Major(mode.name), &keys, command);
        }
        Ok(mode)
    }

    /// The minor modes the user switched on in the focused window.
    pub(super) fn enabled_minor_modes(&self) -> EnabledModes {
        self.state.enabled
    }

    /// Switch minor mode `mode` on or off in the focused window only; whether
    /// it is on now. The next key's mode setup rebuilds the active maps.
    pub(super) fn toggle_minor_mode(&mut self, mode: Mode) -> Result<bool, String> {
        let on = self.state.enabled.toggle(mode)?;
        self.cancel();
        self.generation = self.generation.wrapping_add(1);
        Ok(on)
    }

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
            .map_or_default(|index| self.parked.swap_remove(index).1);
        let old = std::mem::replace(&mut self.state, state);
        self.parked.push((left, old));
        self.generation = self.generation.wrapping_add(1);
    }

    /// A deleted window's parked state goes with it.
    pub(super) fn forget_window(&mut self, window: WindowId) {
        self.parked.retain(|(parked, _)| *parked != window);
    }
}

#[derive(Clone, Default)]
struct KeyNode {
    /// Printable fallback belongs to a mode map, never a concrete key.
    typing_command: Option<Command>,
    command: Option<Command>,
    /// The binding runs the frame's accelerating page burst; the same
    /// command from `M-x` or another binding runs once, by name.
    scroll_burst: bool,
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
    /// The viewer's key bindings over a registry of `catalog`, the
    /// application's catalog.
    pub(crate) fn document_defaults(catalog: Arc<pere_core::mode::Catalog>) -> Self {
        let mut map = Self {
            bindings: Default::default(),
            bindings_generation: Default::default(),
            registry: Arc::new(registry::Registry::new(catalog)),
            state: KeyState::default(),
            parked: Vec::new(),
            generation: 0,
            last_resolution: None,
            last_key_sequence: None,
        };
        // Room for a frame's parked windows, so focus changes never allocate.
        map.parked.reserve(4);
        // Every search and picker types into the minibuffer's input.
        let edits_in_minibuffer = || {
            BUILTIN_MINOR_MODES
                .iter()
                .copied()
                .filter(|mode| mode.edits_in_minibuffer())
        };
        for mode in edits_in_minibuffer() {
            map.set_typing_command(mode, Some(Command::InputSelfInsert));
        }
        for (key, command) in [
            ("C-SPC", Command::SetMark),
            ("v", Command::SetMark),
            ("M-w", Command::KillRingSave),
            ("C-x C-x", Command::ExchangePointAndMark),
            ("x x", Command::ExchangePointAndMark),
            ("C-x h", Command::MarkWholeBuffer),
            ("x h", Command::MarkWholeBuffer),
            ("C-u C-SPC", Command::PopMark),
            ("C-x C-SPC", Command::PopGlobalMark),
            ("x SPC", Command::PopGlobalMark),
        ] {
            map.bind_kbd(key, command).unwrap();
        }
        for key in ["w", "y"] {
            map.bind_kbd_in(Scope::Minor(Mode::Region), key, Command::KillRingSave)
                .unwrap();
        }
        for key in ["C-g", "ESC"] {
            map.bind_kbd_in(Scope::Minor(Mode::Region), key, Command::DeactivateMark)
                .unwrap();
        }
        map.bind_kbd("q", Command::KillBuffer).unwrap();
        map.bind_kbd("x q", Command::Quit).unwrap();
        map.bind_kbd_in(Scope::Override, "M--", Command::Quit)
            .unwrap();
        map.bind_kbd_in(Scope::Override, "C-M-g", Command::QuitQuietly)
            .unwrap();
        map.bind_kbd("S", Command::SelectionDwim).unwrap();
        map.bind_kbd("Q", Command::SessionExitCd).unwrap();
        map.bind_kbd("M-q", Command::SessionExitCd).unwrap();
        map.bind_kbd("C-f", Command::ForwardChar).unwrap();
        map.bind_kbd("C-b", Command::BackwardChar).unwrap();
        map.bind_kbd("<left>", Command::BackwardChar).unwrap();
        map.bind_kbd("<right>", Command::ForwardChar).unwrap();
        map.bind_kbd("C-<left>", Command::BackwardWord).unwrap();
        map.bind_kbd("C-<right>", Command::ForwardWord).unwrap();
        map.bind_kbd("C-<down>", Command::ForwardParagraph).unwrap();
        map.bind_kbd("C-<up>", Command::BackwardParagraph).unwrap();
        map.bind_kbd("M-}", Command::ForwardParagraph).unwrap();
        map.bind_kbd("M-{", Command::BackwardParagraph).unwrap();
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
        // The global keys each mode package declares for entering its modes.
        let catalog = map.registry.modes.clone();
        for (package, bindings) in catalog.global_bindings() {
            let global = map
                .registry
                .resolve_keys(package, bindings)
                .unwrap_or_else(|err| panic!("{err}"));
            for (keys, command) in global {
                map.bind(&keys, command);
            }
        }
        map.bind_kbd(
            "<modeline-filename> <down-mouse-1>",
            Command::ModelineOpenPath,
        )
        .unwrap();
        map.bind_kbd(
            "<modeline-filename> <mouse-motion>",
            Command::ModelineHoverPath,
        )
        .unwrap();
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
        for (keys, command) in [
            ("<body> <down-mouse-1>", Command::MouseDragRegion),
            ("<body> S-<down-mouse-1>", Command::MouseExtendRegion),
            ("<body> <mouse-1>", Command::MouseSetPoint),
            ("<body> <drag-mouse-1>", Command::MouseDragRegion),
        ] {
            map.bind_kbd(keys, command).unwrap();
        }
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
            map.bind(
                &Self::pointer_keys(PointerArea::Body, mouse).unwrap(),
                if modifiers == KeyModifiers::SHIFT {
                    Command::MouseExtendRegion
                } else {
                    Command::MouseDragRegion
                },
            );
            for (kind, command) in [
                (
                    MouseEventKind::Drag(MouseButton::Left),
                    Command::MouseDragRegion,
                ),
                (
                    MouseEventKind::Up(MouseButton::Left),
                    Command::MouseSetPoint,
                ),
            ] {
                map.bind(
                    &Self::pointer_keys(PointerArea::Body, MouseEvent { kind, ..mouse }).unwrap(),
                    command,
                );
            }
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
                    if modifiers == KeyModifiers::SHIFT {
                        Command::MouseExtendRegion
                    } else if modifiers.contains(KeyModifiers::ALT)
                        && command != Command::OpenLinkOtherWindow
                    {
                        Command::EditInEditor
                    } else if area == PointerArea::DocumentAnchor && modifiers.is_empty() {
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
        for mode in edits_in_minibuffer() {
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
        map.bind_kbd_in(picker, "TAB", Command::SelectionDwim)
            .unwrap();
        map.bind_kbd_in(picker, "M-RET", Command::PickerCollectFile)
            .unwrap();
        map.bind_kbd_in(picker, "M-p", Command::PickerBrowse)
            .unwrap();
        let zoxide = Scope::Minor(Mode::Zoxide);
        for (key, command) in [
            ("M-z", Command::ZoxideJump),
            ("M-p", Command::ZoxideProjects),
            ("M-RET", Command::ZoxideOpenListing),
            ("TAB", Command::SelectionDwim),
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
            (
                "<directory-link-segment> <down-mouse-1>",
                Command::EntryLinkClick,
            ),
            (
                "<directory-link-segment> <mouse-motion>",
                Command::EntryLinkHover,
            ),
            ("<directory-root> <down-mouse-1>", Command::EntryRootClick),
            ("<directory-root> <mouse-motion>", Command::EntryRootHover),
            (
                "<directory-preview> <down-mouse-1>",
                Command::EntryPreviewClick,
            ),
            (
                "<directory-preview> <mouse-motion>",
                Command::EntryPreviewHover,
            ),
            (
                "<directory-row> <down-mouse-1>",
                Command::EntrySelectOrAcceptRow,
            ),
            ("<directory-row> <wheel-up>", Command::MenuPrevious),
            ("<directory-row> <wheel-down>", Command::MenuNext),
            ("C-l", Command::EntryParent),
            ("C-j", Command::EntryFollowLink),
            ("M-h", Command::EntryHidden),
            ("M-i", Command::EntryIgnore),
            ("M-s", Command::EntryContentScope),
            ("M-t", Command::EntryContentView),
            ("C-t", Command::EntryCycleKinds),
            ("M-.", Command::EntryToggleRoot),
            ("M-,", Command::EntryHistoryBack),
            // Terminals reporting CSI-u (kitty keyboard) codes deliver C-M-,;
            // legacy encodings have no code for it, and M-x still reaches it.
            ("C-M-,", Command::EntryHistoryForward),
            ("C-s", Command::EntryNextMatch),
            ("M-x", Command::Execute),
            ("M-q", Command::SessionExitCd),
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
        // Each major mode's own map, from its descriptor; a buffer's mode
        // and its parents are active, innermost first. Resolved commands enter
        // the shared executor; remaining native input adapters retain the
        // genuine key where they need text or legacy input semantics.
        // The descriptors name their commands; the registry resolves them,
        // and a built-in mode naming an unknown command fails here, in every
        // test that builds the default keymap.
        // Each package minor mode's own map, from its record.
        for &record in map
            .registry
            .minor_records()
            .to_vec()
            .iter()
            .filter(|record| !record.keys.is_empty())
        {
            let resolved = map
                .registry
                .resolve_keys(&record.name.render(NameDisplay::Qualified), record.keys)
                .unwrap_or_else(|err| panic!("{err}"));
            for (keys, command) in resolved {
                map.bind_in(Scope::Minor(Mode::of(record)), &keys, command);
            }
        }
        for mode in catalog.modes().filter(|mode| !mode.keys.is_empty()) {
            let resolved = map
                .registry
                .resolve_keys(&mode.name.render(NameDisplay::Qualified), mode.keys)
                .unwrap_or_else(|err| panic!("{err}"));
            for (&(key, _), (keys, command)) in mode.keys.iter().zip(resolved) {
                map.bind_in(Scope::Major(mode.name), &keys, command);
                // A mode's physical page keys run the frame's page burst;
                // their commands from `M-x` move point by one half page.
                if matches!(key, "<next>" | "<prior>") {
                    map.mark_scroll_burst(Scope::Major(mode.name), key);
                }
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
            ("C-l", Command::RecenterOrReload),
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
        self.bindings_generation.advance();
    }

    /// Every key sequence `scope` binds, as `kbd` labels, with its
    /// command, sorted by [`key_order`], as Emacs's `describe-bindings`
    /// lists a map. A prefix appears only through the sequences under it.
    pub(super) fn bindings(&self, scope: Scope) -> Vec<(String, Command)> {
        self.bindings_of(scope, BindingInputs::All)
    }

    /// [`Keymap::bindings`] limited to the sequences pressed by `inputs`.
    pub(super) fn bindings_of(
        &self,
        scope: Scope,
        inputs: BindingInputs,
    ) -> Vec<(String, Command)> {
        fn walk(
            node: &KeyNode,
            inputs: BindingInputs,
            prefix: &mut Vec<String>,
            out: &mut Vec<(String, Command)>,
        ) {
            if let Some(command) = node.command {
                out.push((prefix.join(" "), command));
            }
            for (key, child) in &node.children {
                if inputs == BindingInputs::Keyboard && key.key.is_pointer() {
                    continue;
                }
                prefix.push(key.label());
                walk(child, inputs, prefix, out);
                prefix.pop();
            }
        }
        let mut out = Vec::new();
        if let Some(root) = self.bindings.maps.get(&scope) {
            walk(root, inputs, &mut Vec::new(), &mut out);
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
        self.bindings_generation.advance();
    }

    /// Make an existing binding the physical key of the page burst.
    fn mark_scroll_burst(&mut self, scope: Scope, spec: &str) {
        let bindings = Arc::get_mut(&mut self.bindings).unwrap();
        let mut node = bindings.maps.get_mut(&scope).unwrap();
        for key in kbd(spec).unwrap() {
            node = node.children.get_mut(&key).unwrap();
        }
        node.scroll_burst = true;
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
    /// `minors` (innermost last).
    pub(super) fn set_modes(&mut self, major: &'static MajorMode, minors: &[Mode]) {
        // Called before every key: compare in place and rebuild the retained
        // list only when the modes changed, so an unchanged key allocates nothing.
        if let Some((last, requested)) = &self.state.requested
            && std::ptr::eq(*last, major)
            && **requested == *minors
        {
            return;
        }
        let active = || {
            minors
                .iter()
                .rev()
                .copied()
                .map(Scope::Minor)
                .chain(major.keymap_names().map(Scope::Major))
                .chain(std::iter::once(Scope::Global))
        };
        if !self.state.active.iter().copied().eq(active()) {
            self.cancel();
            self.state.active.clear();
            self.state.active.extend(active());
            self.state.searched = self
                .state
                .active
                .iter()
                .position(|scope| matches!(scope, Scope::Minor(mode) if mode.shadows_later_maps()))
                .map_or(self.state.active.len(), |index| index + 1);
            self.generation = self.generation.wrapping_add(1);
        }
        self.state.requested = MinorModes::copied(minors).map(|minors| (major, minors));
    }

    /// The scopes a lookup searches, in order: the active stack up to and
    /// including its first exclusive minor map, or the global map alone
    /// before any mode is set.
    fn searched_scopes(&self) -> &[Scope] {
        if self.state.active.is_empty() {
            &[Scope::Global]
        } else {
            &self.state.active[..self.state.searched]
        }
    }

    pub(super) fn last_resolution(&self) -> Option<ResolutionEvidence> {
        self.last_resolution
    }

    pub(super) fn shift_translated(&self) -> bool {
        self.last_resolution
            .as_ref()
            .is_some_and(|evidence| evidence.shift_translated)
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
        for scope in self.searched_scopes() {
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
            ResolutionEvidence::new(ResolvedMap::Scope(Scope::Minor(Mode::WhichKey)), 1, false),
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
        self.last_resolution = Some(ResolutionEvidence::new(
            ResolvedMap::Scope(Scope::Override),
            1,
            false,
        ));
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
            MouseEventKind::Up(button) => ChordKey::UpMouse(match button {
                MouseButton::Left => 1,
                MouseButton::Middle => 2,
                MouseButton::Right => 3,
            }),
            MouseEventKind::Drag(button) => ChordKey::DragMouse(match button {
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
                .chain(major.keymap_names().map(Scope::Major))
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
                    ResolutionEvidence::new(ResolvedMap::Scope(scope), keys.len(), false),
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
                Some(ResolutionEvidence::new(
                    ResolvedMap::Scope(Scope::Override),
                    1,
                    false,
                )),
            );
        }
        let resolved = self.resolve_with_evidence(std::iter::once(key.into()));
        if resolved.0 == Resolution::Unbound
            && let Some((command, evidence)) = self.typing_fallback(key)
        {
            return (Resolution::Command(command), Some(evidence));
        }
        resolved
    }

    fn typing_fallback(&self, key: KeyEvent) -> Option<(Command, ResolutionEvidence)> {
        typed_char(key)?;
        for scope in self.searched_scopes() {
            if let Scope::Minor(mode) = scope
                && let Some(command) = self.typing_command(*mode)
            {
                return Some((
                    command,
                    ResolutionEvidence::new(ResolvedMap::Fallback(*mode), 1, false),
                ));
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
        match self.translated_node(keys, sequence_len) {
            Some((scope, node, shift_translated)) => match node.command {
                Some(command) => (
                    Resolution::Command(command),
                    Some(ResolutionEvidence::new(
                        ResolvedMap::Scope(scope),
                        sequence_len,
                        shift_translated,
                    )),
                ),
                None => (Resolution::Prefix, None),
            },
            None => (Resolution::Unbound, None),
        }
    }

    #[inline]
    fn translated_node(
        &self,
        keys: impl Iterator<Item = KeyChord> + Clone,
        sequence_len: usize,
    ) -> Option<(Scope, &KeyNode, bool)> {
        if let Some((scope, node)) = self.resolved_node(keys.clone()) {
            return Some((scope, node, false));
        }
        self.shifted_node(keys, sequence_len)
            .map(|(scope, node)| (scope, node, true))
    }

    // Exact bindings do not prepare or copy the shifted retry's iterator.
    #[inline(never)]
    fn shifted_node(
        &self,
        keys: impl Iterator<Item = KeyChord> + Clone,
        sequence_len: usize,
    ) -> Option<(Scope, &KeyNode)> {
        // Exclusive input owns its modifiers, including shared page commands.
        if self.state.searched < self.state.active.len() {
            return None;
        }
        let last = keys.clone().last()?;
        if !last.modifiers.contains(KeyModifiers::SHIFT) {
            return None;
        }
        let unshifted = keys.enumerate().map(|(index, mut key)| {
            if index + 1 == sequence_len {
                key.modifiers.remove(KeyModifiers::SHIFT);
                if let ChordKey::Key(KeyCode::Char(ch)) = key.key {
                    key.key = ChordKey::Key(KeyCode::Char(ch.to_ascii_lowercase()));
                }
            }
            key
        });
        let found = self.resolved_node(unshifted)?;
        found.1.command.filter(|command| command.shift_select())?;
        Some(found)
    }

    /// The first active binding or prefix for `keys`, in dispatch order.
    fn resolved_node(
        &self,
        keys: impl Iterator<Item = KeyChord> + Clone,
    ) -> Option<(Scope, &KeyNode)> {
        for scope in self.searched_scopes() {
            if let Some(node) = self
                .bindings
                .maps
                .get(scope)
                .and_then(|root| root.at_iter(keys.clone()))
                .filter(|node| node.command.is_some() || !node.children.is_empty())
            {
                return Some((*scope, node));
            }
        }
        None
    }

    /// The command of a fresh key whose binding runs the page burst
    /// ([`KeyNode::scroll_burst`]), resolved as dispatch resolves it.
    pub(super) fn scroll_burst_command(&self, key: KeyEvent) -> Option<Command> {
        ScrollBurst::from_event(&Event::Key(key))?;
        if self.override_lookup(key.into()).is_some() {
            return None;
        }
        let (_, node, _) = self.translated_node(std::iter::once(key.into()), 1)?;
        node.command.filter(|_| node.scroll_burst)
    }

    pub(super) fn feed(&mut self, key: KeyEvent) -> Resolution {
        let resolution = self.feed_chord(key.into());
        if resolution == Resolution::Unbound
            && let Some((command, evidence)) = self.typing_fallback(key)
        {
            self.last_resolution = Some(evidence);
            self.last_key_sequence = ResolvedKeySequence::capture(&[key.into()]);
            return Resolution::Command(command);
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
        self.record().exclusive
    }

    /// Whether the mode's input is edited with the minibuffer's keys, whose
    /// map is active beneath it: every search and picker.
    pub(super) fn edits_in_minibuffer(self) -> bool {
        matches!(
            self,
            Self::EntrySearch
                | Self::Zoxide
                | Self::Isearch
                | Self::HeadingSearch
                | Self::TreeSearch
                | Self::MarkSearch
                | Self::FindFile
                | Self::BufferSearch
                | Self::CommandPalette
                | Self::Xref
                | Self::ChoiceList
        )
    }
}

/// The built-in commands' identities, as Emacs names a command (Emacs's own
/// name where one exists): one arm per variant, from which
/// [`Command::identity`]'s match and [`Command::BUILTIN`], the list of every
/// built-in command, are both generated. The match is exhaustive, so the
/// compiler keeps the list complete. A variant with a numeric argument is
/// listed with the argument 1; a major mode, a minor mode's toggle and a
/// registered command are named by their records instead.
macro_rules! builtin_identities {
    ($($variant:ident $(($argument:literal))? => $identity:expr $(; $select:literal)?,)*) => {
        impl Command {
            /// Every built-in command, each once: the session's
            /// qualified-name index seeds from it.
            pub(in crate::tui) const BUILTIN: &'static [Command] =
                &[$(Command::$variant $(($argument))?),*];

            /// Declared once beside each identity, as Emacs's interactive ^.
            pub(super) const fn shift_select(self) -> bool {
                match self {
                    $(builtin_identities!(@pattern $variant $($argument)?) =>
                        builtin_identities!(@select $($select)?),)*
                    Self::Registered(command) => command.interactive.shift_select,
                    Self::SetMajorMode(_) | Self::ToggleMinorMode(_) => false,
                }
            }

            /// The command's identity; a major mode is its own name.
            pub(super) fn identity(self) -> CommandName {
                use CommandName as Id;
                match self {
                    $(builtin_identities!(@pattern $variant $($argument)?) => $identity,)*
                    Self::SetMajorMode(mode) => Id::of_mode(mode.name),
                    Self::ToggleMinorMode(mode) => Id::of_mode(mode.name),
                    Self::Registered(command) => command.name,
                }
            }
        }
    };
    (@select $select:literal) => { $select };
    (@select) => { false };
    (@pattern $variant:ident $argument:literal) => {
        Command::$variant(_)
    };
    (@pattern $variant:ident) => {
        Command::$variant
    };
}

builtin_identities! {
    KillBuffer => Id::global("kill-buffer"),
    BuryBuffer => Id::global("bury-buffer"),
    ToggleFundamentalMode => Id::global("toggle-fundamental-mode"),
    OrgLinkPreviewMode => Id::global("org-link-preview-mode"),
    Quit => Id::global("exit"),
    QuitQuietly => Id::global("exit-quietly"),
    SessionExitCd => Id::global("session-exit-cd"),
    Start => Id::global("beginning-of-buffer"); true,
    End => Id::global("end-of-buffer"); true,
    EditInEditor => Id::global("open-in-editor"),
    Execute => Id::global("execute-extended-command"),
    ShowFileMarks => Id::global("consult-mark"),
    IsearchCompleteWord => Id::in_mode(Mode::Isearch, "complete-word"),
    IsearchReverse => Id::global("isearch-backward"),
    FindDefinition => Id::global("xref-find-definitions"),
    OrgAnchorBacklinks => Id::global("org-anchor-backlinks"),
    FindReferences => Id::global("xref-find-references"),
    ZoxideJump => Id::global("zoxide-jump"),
    ZoxideProjects => Id::in_mode(Mode::Zoxide, "toggle-projects"),
    ZoxideOpenListing => Id::in_mode(Mode::Zoxide, "open-listing"),
    OpenProjectFile => Id::global("find-project-file"),
    OpenMarkedBuffer => Id::global("consult-buffers"),
    SplitWindowBelow => Id::global("split-window-below"),
    SplitWindowRight => Id::global("split-window-right"),
    OtherWindow => Id::global("other-window"),
    DeleteWindow => Id::global("delete-window"),
    DeleteOtherWindows => Id::global("delete-other-windows"),
    BalanceWindows => Id::global("balance-windows"),
    EnlargeWindow => Id::global("enlarge-window"),
    ShrinkWindow => Id::global("shrink-window"),
    ShrinkWindowHorizontally => Id::global("shrink-window-horizontally"),
    EnlargeWindowHorizontally => Id::global("enlarge-window-horizontally"),
    ShrinkWindowIfLargerThanBuffer => Id::global("shrink-window-if-larger-than-buffer"),
    ModelineOpenPath => Id::global("modeline-open-path"),
    ModelineHoverPath => Id::global("modeline-hover-path"),
    MouseDragModeLine => Id::global("mouse-drag-mode-line"),
    MouseDragVerticalLine => Id::global("mouse-drag-vertical-line"),
    MouseSetPoint => Id::global("mouse-set-point"),
    MouseDragRegion => Id::global("mouse-drag-region"),
    MouseExtendRegion => Id::global("mouse-extend-region"),
    ShowLog => Id::global("messages"),
    ClosePreview => Id::global("close-preview"),
    InspectAction => Id::global("inspect-action"),
    InteractionStats => Id::global("interaction-stats"),
    RefreshInteractionStats => Id::global("interaction-stats-refresh-or-recenter"),
    DumpInteractionStats => Id::global("interaction-stats-dump"),
    StartMemorySampling => Id::global("interaction-stats-memory-sampling-start"),
    ToggleDamageOverlay => Id::global("toggle-damage-overlay"),
    StopMemorySampling => Id::global("interaction-stats-memory-sampling-stop"),
    Help => Id::global("describe-bindings"),
    PreviousBuffer => Id::global("previous-buffer"),
    NextBuffer => Id::global("next-buffer"),
    Suspend => Id::global("suspend-frame"),
    FileInfo => Id::global("file-info"),
    StoreLink => Id::global("store-link"),
    SearchHeadings => Id::global("consult-outline"),
    IsearchForward => Id::global("isearch-forward"),
    ToggleTree => Id::global("toggle-tree"),
    ShowMarks => Id::global("consult-mark-ring"),
    ToggleDrawers => Id::global("toggle-drawers"),
    FoldChildren => Id::global("fold-children"),
    UnfoldChildren => Id::global("unfold-children"),
    Recenter => Id::global("recenter-top-bottom"),
    RecenterOrReload => Id::global("recenter-or-reload"),
    ReloadBuffer => Id::global("reload-buffer"),
    UpdateModeContent => Id::global("update-mode-content"),
    LoadTheme => Id::global("load-theme"),
    EnableTheme => Id::global("enable-theme"),
    DisableTheme => Id::global("disable-theme"),
    OrgToggleLevelNumbers => Id::global("org-toggle-level-numbers"),
    OrgCycleKeywordMarkers => Id::global("org-cycle-keyword-markers"),
    SetFillColumn => Id::global("set-fill-column"),
    FillColumnReset => Id::global("fill-column-reset"),
    SetFrameRate => Id::global("set-frame-rate"),
    ToggleLineWrap => Id::global("toggle-line-wrap"),
    LineWrapReset => Id::global("line-wrap-reset"),
    OutlineToggleIds => Id::global("outline-toggle-ids"),
    ForwardChar => Id::global("forward-char"); true,
    BackwardChar => Id::global("backward-char"); true,
    ForwardWord => Id::global("forward-word"); true,
    BackwardWord => Id::global("backward-word"); true,
    BeginningOfLine => Id::global("beginning-of-line"); true,
    EndOfLine => Id::global("end-of-line"); true,
    LineDown => Id::global("next-line"); true,
    LineUp => Id::global("previous-line"); true,
    ForwardParagraph => Id::global("forward-paragraph"); true,
    BackwardParagraph => Id::global("backward-paragraph"); true,
    PageDown => Id::global("scroll-up-command"); true,
    HalfPageDown => Id::global("scroll-up-half-command"); true,
    HalfPageUp => Id::global("scroll-down-half-command"); true,
    OrgEnter => Id::global("org-enter"),
    OrgCycle => Id::global("org-cycle"),
    OrgShifttab => Id::global("org-shifttab"),
    NextItem => Id::global("next-item-or-heading"),
    PreviousItem => Id::global("previous-item-or-heading"),
    NextSibling => Id::global("outline-forward-same-level"),
    PreviousSibling => Id::global("outline-backward-same-level"),
    UpHeading => Id::global("outline-up-heading"),
    ToggleFold => Id::global("toggle-fold"),
    FoldEntry => Id::global("outline-hide-entry"),
    UnfoldEntry => Id::global("outline-show-entry"),
    FoldLevel(1) => Id::global("outline-show-levels"),
    FoldMoreLevels => Id::global("outline-show-more-levels"),
    FoldFewerLevels => Id::global("outline-show-fewer-levels"),
    NarrowToSubtree => Id::global("outline-narrow-to-subtree"),
    Widen => Id::global("widen"),
    NarrowToSubtreeToggle => Id::global("outline-narrow-to-subtree-toggle"),
    PopMark => Id::global("pop-to-mark-command"),
    KillRingSave => Id::global("kill-ring-save"),
    CopyRegionVisible => Id::global("copy-region-visible"),
    SetMark => Id::global("set-mark-command"),
    ExchangePointAndMark => Id::global("exchange-point-and-mark"),
    MarkWholeBuffer => Id::global("mark-whole-buffer"),
    DeactivateMark => Id::global("deactivate-mark"),
    PopGlobalMark => Id::global("pop-global-mark"),
    MenuNext => Id::global("menu-next"),
    MenuPrevious => Id::global("menu-previous"),
    MenuNextWrap => Id::global("menu-next-wrapping"),
    MenuPreviousWrap => Id::global("menu-previous-wrapping"),
    MenuAccept => Id::global("menu-accept"),
    MenuCancel => Id::global("menu-cancel"),
    WhichKeyPreviousPage => Id::in_mode(Mode::WhichKey, "previous-page"),
    WhichKeyNextPage => Id::in_mode(Mode::WhichKey, "next-page"),
    WhichKeyHelp => Id::in_mode(Mode::WhichKey, "help"),
    CancelTree => Id::in_mode(Mode::Tree, "leave"),
    AcceptTree => Id::in_mode(Mode::Tree, "accept"),
    SelectAndHideTree => Id::in_mode(Mode::Tree, "select-and-hide"),
    HideTree => Id::in_mode(Mode::Tree, "hide"),
    InputSelfInsert => Id::in_mode(Mode::Minibuffer, "self-insert"),
    InputStart => Id::in_mode(Mode::Minibuffer, "start-of-input"),
    InputEnd => Id::in_mode(Mode::Minibuffer, "end-of-input"),
    SelectionStart => Id::in_mode(Mode::Minibuffer, "select-first-result"),
    SelectionEnd => Id::in_mode(Mode::Minibuffer, "select-last-result"),
    InputBackwardChar => Id::in_mode(Mode::Minibuffer, "backward-char"),
    InputForwardChar => Id::in_mode(Mode::Minibuffer, "forward-char"),
    InputBackwardWord => Id::in_mode(Mode::Minibuffer, "backward-word"),
    InputForwardWord => Id::in_mode(Mode::Minibuffer, "forward-word"),
    InputDeleteWord => Id::in_mode(Mode::Minibuffer, "kill-word"),
    InputCapitalizeWord => Id::in_mode(Mode::Minibuffer, "capitalize-word"),
    InputLowercaseWord => Id::in_mode(Mode::Minibuffer, "downcase-word"),
    InputUppercaseWord => Id::in_mode(Mode::Minibuffer, "upcase-word"),
    InputKillLine => Id::in_mode(Mode::Minibuffer, "kill-line"),
    InputKillAll => Id::in_mode(Mode::Minibuffer, "clear"),
    InputKillBackwardWord => Id::in_mode(Mode::Minibuffer, "backward-kill-word"),
    InputDeleteBackward => Id::in_mode(Mode::Minibuffer, "delete-backward-char"),
    PreviewScrollUp => Id::in_mode(Mode::Minibuffer, "preview-scroll-up"),
    PreviewScrollDown => Id::in_mode(Mode::Minibuffer, "preview-scroll-down"),
    MouseFollowLink => Id::global("mouse-follow-link"),
    OpenLinkOtherWindow => Id::global("open-link-other-window"),
    PreviewHover => Id::in_mode(Mode::Minibuffer, "preview-hover"),
    PreviewOpenPoint => Id::in_mode(Mode::Minibuffer, "preview-open-point"),
    InputDeleteForward => Id::in_mode(Mode::Minibuffer, "delete-forward-char"),
    PickerMode => Id::global("picker-mode"),
    SelectionDwim => Id::global("selection-dwim"),
    ShowSelections => Id::global("selections"),
    SelectionsVisit => Id::global("selections-visit"),
    SelectionsRemove => Id::global("selections-remove"),
    SelectionsCopy => Id::global("selections-copy"),
    SelectionsCopyAll => Id::global("selections-copy-all"),
    SelectionsMoveUp => Id::global("selections-move-up"),
    SelectionsMoveDown => Id::global("selections-move-down"),
    PickerCollectFile => Id::in_mode(Mode::Picker, "collect-file"),
    PickerClearSelection => Id::in_mode(Mode::Picker, "clear-selection"),
    PickerReviewSelection => Id::in_mode(Mode::Picker, "review-selection"),
    PickerAccept => Id::in_mode(Mode::Picker, "accept"),
    PickerCancel => Id::in_mode(Mode::Picker, "cancel"),
    PickerBrowse => Id::in_mode(Mode::Picker, "browse"),
    EntrySearch => Id::global("directory-search"),
    EntryNextMatch => Id::global("directory-next-match"),
    EntryPreviousMatch => Id::global("directory-previous-match"),
    EntrySelectRow => Id::in_mode(Mode::Zoxide, "select-row"),
    EntrySelectOrAcceptRow => Id::in_mode(Mode::EntrySearch, "select-or-accept-row"),
    EntryRootClick => Id::in_mode(Mode::EntrySearch, "root-click"),
    EntryRootHover => Id::in_mode(Mode::EntrySearch, "root-hover"),
    EntryLinkClick => Id::in_mode(Mode::EntrySearch, "link-segment-click"),
    EntryLinkHover => Id::in_mode(Mode::EntrySearch, "link-segment-hover"),
    EntryPreviewClick => Id::in_mode(Mode::EntrySearch, "preview-click"),
    EntryPreviewHover => Id::in_mode(Mode::EntrySearch, "preview-hover"),
    EntryParent => Id::global("directory-parent"),
    EntryFollowLink => Id::global("directory-follow-link"),
    EntryToggleRoot => Id::in_mode(Mode::EntrySearch, "toggle-root"),
    EntryHistoryBack => Id::global("directory-history-back"),
    EntryHistoryForward => Id::global("directory-history-forward"),
    EntryRefresh => Id::global("directory-refresh"),
    EntryHidden => Id::global("directory-toggle-hidden"),
    EntryIgnore => Id::global("directory-toggle-ignore"),
    EntryContentScope => Id::in_mode(Mode::EntrySearch, "content-scope"),
    EntryContentView => Id::in_mode(Mode::EntrySearch, "content-view"),
    EntryCycleKinds => Id::in_mode(Mode::EntrySearch, "cycle-entry-kinds"),
    FindFileParentDirectory => Id::in_mode(Mode::FindFile, "parent-directory"),
    FindFileChildDirectory(1) => Id::in_mode(Mode::FindFile, "child-directory"),
    FindFileAnchorDirectory => Id::in_mode(Mode::FindFile, "file-directory"),
    FindFileToggleRoot => Id::in_mode(Mode::FindFile, "toggle-root"),
    FindFileToggleHidden => Id::in_mode(Mode::FindFile, "toggle-hidden"),
    FindFilePreviousRoot => Id::in_mode(Mode::FindFile, "previous-root"),
    FindFileNextRoot => Id::in_mode(Mode::FindFile, "next-root"),
    ConfirmYes => Id::in_mode(Mode::Confirm, "yes"),
    ConfirmNo => Id::in_mode(Mode::Confirm, "no"),
}

impl Command {
    /// Whether both are the one command: `f 2` and `f 3` are the same
    /// command with a different digit, so they share a name and a doc.
    pub(super) fn is_same_command(self, other: Self) -> bool {
        self.identity() == other.identity()
    }

    pub(in crate::tui) fn help_group(self) -> Option<&'static registry::HelpGroup<'static>> {
        match self {
            Self::Registered(record) => record.help_group.as_ref(),
            _ => None,
        }
    }

    /// The command's user-facing documentation sentence.
    pub(super) fn doc(self) -> &'static str {
        match self {
            Self::KillBuffer => {
                "Kill the current buffer and release its state; show the previous buffer, or quit when none is left."
            }
            Self::ToggleFundamentalMode => {
                "Toggle between fundamental-mode and the buffer's standard major mode, keeping point and companion state."
            }
            Self::OrgLinkPreviewMode => {
                "Toggle the companion preview of the hovered link, link at point, or first link on the current visual row. Off by default; scroll it with the wheel or click a source point to enter it."
            }
            Self::BuryBuffer => {
                "Hide the current buffer and retain its state; show a previous buffer when one exists."
            }
            Self::Quit => "Exit peregrine from any buffer.",
            Self::QuitQuietly => {
                "Exit peregrine from any buffer without emitting the session's result; without a result file it exits as exit does."
            }
            Self::SessionExitCd => {
                "Exit peregrine asking the caller to change to the session's directory: the listing's root, else the current buffer file's directory, else the starting directory; the selections go too. Without a result file it exits as exit does."
            }
            Self::Start => "Move point to the start of the buffer, leaving a mark.",
            Self::End => "Move point to the end of the buffer, leaving a mark.",
            Self::EditInEditor => {
                "Open the location at point in your editor (PERE_EDITOR, FZFX_EDITOR, EDITOR, else emacsclient)."
            }
            Self::Suspend => "Suspend to the shell; fg resumes with a full redraw.",
            Self::ZoxideProjects => {
                "Toggle Git project roots only, preserving the directory query and narrowed scope."
            }
            Self::ZoxideOpenListing => {
                "Open the focused directory's listing instead of accepting it, so a child zoxide has not indexed can be chosen there; Enter on the listing's focused root accepts."
            }
            Self::ZoxideJump => {
                "Choose a directory from zoxide in an pere menu with right-pane previews. Change the current directory or file listing to that directory; from another buffer, open a directory listing there."
            }
            Self::OpenProjectFile => "Find a project file, with a live preview of the selection.",
            Self::OpenMarkedBuffer => "Switch among the session's open buffers, from any window.",
            Self::SplitWindowBelow => {
                "Split the window into top and bottom windows, showing the same buffer at the same point; the top one stays selected."
            }
            Self::SplitWindowRight => {
                "Split the window into two side by side, showing the same buffer at the same point; the left one stays selected."
            }
            Self::OtherWindow => {
                "Select the next window; on a frame too narrow or short for the full layout, it fills the frame."
            }
            Self::DeleteWindow => {
                "Delete the selected window and select a remaining window; its buffer stays loaded."
            }
            Self::DeleteOtherWindows => "Delete every other window, keeping the selected one.",
            Self::BalanceWindows => {
                "Give the windows equal sizes and every window's outline tree its default width, keeping each window's point and the selected window; with one window it says so."
            }
            Self::EnlargeWindow => {
                "Grow the selected window by one row, taking space from a neighboring window without moving point."
            }
            Self::ShrinkWindow => {
                "Shrink the selected window by one row, giving space to a neighboring window without moving point."
            }
            Self::ShrinkWindowHorizontally => {
                "Shrink the selected window by one column, giving space to a neighboring window without moving point."
            }
            Self::EnlargeWindowHorizontally => {
                "Grow the selected window by one column, taking space from a neighboring window without moving point."
            }
            Self::ShrinkWindowIfLargerThanBuffer => {
                "Shrink the selected window's height to fit its displayed buffer when it has excess rows; never enlarge it."
            }
            Self::ModelineOpenPath => {
                "Open the clicked modeline path segment in the directory view."
            }
            Self::ModelineHoverPath => {
                "Highlight the modeline directory segment under the pointer."
            }
            Self::MouseDragModeLine => {
                "Drag a modeline separating top and bottom windows to resize them, keeping each at least three rows; the selected window stays selected."
            }
            Self::MouseExtendRegion => {
                "Extend the active region to the painted body position, starting a temporary region from point when inactive."
            }
            Self::MouseSetPoint => {
                "On release, finish the body gesture retaining its selection; otherwise move point and deactivate the region."
            }
            Self::MouseDragRegion => {
                "Move point to the painted body position; drag to select a temporary region."
            }
            Self::MouseDragVerticalLine => {
                "Drag the divider between two side-by-side windows to resize them, keeping each at least the window minimum width (10 columns by default, `windows.min-width`); the selected window stays selected."
            }
            Self::ShowLog => "Show *log*: file opens, messages, warnings and errors.",
            Self::DumpInteractionStats => {
                "Write the current process's interaction statistics as a new JSON file in the state directory. Statistics stay in memory until this explicit dump; existing files are never replaced."
            }
            Self::ClosePreview => {
                "Close the explicit companion preview while keeping its host buffer and point."
            }
            Self::InspectAction => {
                "Activate the exact prepared action at point: a button runs its named command; a chart cell opens a lower preview pane listing its frozen contributors, slowest first."
            }
            Self::StartMemorySampling => {
                "Sample this process's platform memory about every 500 ms while the statistics collector is idle, for the idle memory strip in *interaction-stats*. Idle samples never become interaction records. Off by default."
            }
            Self::ToggleDamageOverlay => {
                "Cycle repaint damage visualization: off, terminal differ, compositor. Damaged cells tint briefly, then restore once after about 300 ms. Full or large repaints tint only the bottom modeline. Green will mark shifted cells once terminal shifts exist."
            }
            Self::StopMemorySampling => {
                "Stop idle platform-memory sampling; retained idle samples stay in the strip and the dump."
            }
            Self::InteractionStats => {
                "Select an existing statistics window or open one, and refresh its frozen snapshot."
            }
            Self::RefreshInteractionStats => {
                "Refresh interaction statistics on the first invocation; consecutive invocations center the current line, then place it at the top and bottom."
            }
            Self::FileInfo => {
                "Show the file's path, permissions, modified time, Org ID and Git history."
            }
            Self::StoreLink => {
                "Copy an Org link to point to the system clipboard, as Emacs's org-store-link: the ID or heading of an Org entry, else the file and point's line."
            }
            Self::Execute => "Search for a command by name and run it (M-x).",
            Self::OrgAnchorBacklinks => {
                "List links to the anchor at point or on its line in this document; choose a link and use b to return to the anchor."
            }
            Self::FindDefinition => {
                "Find the definition of the symbol at point through the mode's xref backends."
            }
            Self::FindReferences => {
                "List the places that use the symbol at point, its definition included, through the mode's xref backends."
            }
            Self::SearchHeadings => {
                "Search headings or symbols; in the search, clear it and return to where it started."
            }
            Self::IsearchForward => {
                "Search the focused window's text incrementally; in a search, the next match."
            }
            Self::IsearchCompleteWord => "Complete the word at the selected text-search match.",
            Self::IsearchReverse => {
                "Search the focused window's text backward; in a search, the previous match."
            }
            Self::ToggleTree => {
                "Show the heading or symbol tree; focus it when only one pane fits or it is already open."
            }
            Self::CancelTree => {
                "Restore the contents position from before tree focus, then focus the contents."
            }
            Self::AcceptTree => {
                "Keep the tree selection's contents position and focus the contents."
            }
            Self::SelectAndHideTree => {
                "Accept the selected outline node's contents position and hide the tree."
            }
            Self::HideTree => {
                "Hide the visible outline tree. From tree focus, keep its previewed position; from contents, keep its current position."
            }
            Self::ShowMarks => {
                "Search the global mark ring, previewing each mark; marks in *log* and *help* are left out."
            }
            Self::ShowFileMarks => "Search the marks set in this buffer, previewing each mark.",
            Self::ToggleDrawers => {
                "Show or hide drawers, Org keyword lines, meta and COMMENT entries."
            }
            Self::FoldChildren => {
                "Fold descendants, leaving their root open; outside entries or on a childless top entry, fold the current narrowed outline."
            }
            Self::UnfoldChildren => {
                "Unfold descendants at every depth; outside entries or on a childless top entry, unfold the current narrowed outline."
            }
            Self::UpdateModeContent => {
                "Update derived content through the current mode without rereading its host file."
            }
            Self::ReloadBuffer => {
                "Request fresh resource contents while preserving the view; recenter and repaint buffers without a mutable resource."
            }
            Self::Recenter => {
                "Put the current line at the center, then the top, then the bottom, and repaint the screen."
            }
            Self::RecenterOrReload => {
                "Reload the buffer when it shows the (stale) notice, keeping the focused line where it is; otherwise put the current line at the center, then the top, then the bottom. Repaints the screen either way."
            }
            Self::MenuNext => "Select the next result.",
            Self::MenuPrevious => "Select the previous result.",
            Self::MenuNextWrap => "Select the next result, wrapping to the first.",
            Self::MenuPreviousWrap => "Select the previous result, wrapping to the last.",
            Self::MenuAccept => "Accept the selected result.",
            Self::MenuCancel => "Close the menu and go back to where it started.",
            Self::WhichKeyPreviousPage => {
                "Show the previous page of pending prefix choices without cancelling the prefix."
            }
            Self::WhichKeyNextPage => {
                "Show the next page of pending prefix choices without cancelling the prefix."
            }
            Self::WhichKeyHelp => {
                "Show help for the pending prefix in its menu without cancelling it."
            }
            Self::SelectionStart => "Select the first result.",
            Self::SelectionEnd => "Select the last result.",
            Self::InputSelfInsert => {
                "Insert the supplied character or pasted text into the active query."
            }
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
            Self::PreviewScrollUp => {
                "Scroll the preview under the mouse upward without changing the selected target."
            }
            Self::PreviewScrollDown => {
                "Scroll the preview under the mouse downward without changing the selected target."
            }
            Self::MouseFollowLink => {
                "Follow the presented document or header link under the mouse; Alt opens it in the editor."
            }
            Self::OpenLinkOtherWindow => {
                "Open the link under point, or the first link on the current displayed line, in the other window. Ctrl-click uses the presented link under the mouse."
            }
            Self::PreviewHover => {
                "Highlight the interactive target under the pointer in the displayed preview."
            }
            Self::PreviewOpenPoint => {
                "Open the displayed preview at the source point under the mouse, including link companions; in standalone multi-select picking, collect that exact location and keep picking."
            }
            Self::InputDeleteForward => "Delete the character after the cursor.",
            Self::PickerMode => {
                "Toggle the listing's selection keys (TAB, M-RET) in the current entry window; on by default. The session's selections stay either way."
            }
            Self::SelectionDwim => {
                "Select or unselect what is selectable at point: the focused row of a listing (then move to the next result), point's exact position in a file, or the tree's heading or symbol line."
            }
            Self::ShowSelections => {
                "Show *selections*: the session's selected files, directories and positions, in selection order."
            }
            Self::SelectionsVisit => {
                "Visit the selection on the current line of *selections*: its file, its directory listing, or its line and column."
            }
            Self::SelectionsRemove => {
                "Remove the selection on the current line of *selections* from the session's selections."
            }
            Self::SelectionsCopy => {
                "Copy the selection on the current line of *selections* to the clipboard."
            }
            Self::SelectionsCopyAll => {
                "Copy all session selections to the clipboard in selection order."
            }
            Self::SelectionsMoveUp => {
                "Move the selection on the current line of *selections* one place earlier in the selection order, the order written on exit; point stays on it."
            }
            Self::SelectionsMoveDown => {
                "Move the selection on the current line of *selections* one place later in the selection order, the order written on exit; point stays on it."
            }
            Self::PickerCollectFile => {
                "Add the focused target’s containing file without removing collected locations."
            }
            Self::PickerClearSelection => "Remove every collected target.",
            Self::PickerReviewSelection => {
                "Show or leave the retained collection, including hidden and unresolved targets."
            }
            Self::PickerAccept => {
                "Accept the collected files, directories and locations, or the focused allowed target when empty, and return results to the caller after validation. Available in pere pick."
            }
            Self::PickerCancel => {
                "Cancel pere pick and return to the caller without any selection records."
            }
            Self::PickerBrowse => {
                "Toggle between pere pick and ordinary browsing. Browsing, select from any buffer or listing and exit (core/exit) to return the selections, or the target at point when none, as the pick's results; core/exit-quietly cancels. From a listing, toggle again to return to the pick with the selections kept."
            }
            Self::EntrySearch => "Resume the selected preview in the live directory query.",
            Self::EntryNextMatch => {
                "Select the next query match, skipping connecting directory rows."
            }
            Self::EntryPreviousMatch => {
                "Select the previous query match, skipping connecting directory rows."
            }
            Self::EntrySelectRow => {
                "Select the clicked directory row and preview it without opening it."
            }
            Self::EntrySelectOrAcceptRow => {
                "Select the clicked directory row; double click to accept it."
            }
            Self::EntryLinkClick => {
                "Follow the clicked symbolic-link target segment, keeping the query."
            }
            Self::EntryLinkHover => "Highlight the symbolic-link target segment under the pointer.",
            Self::EntryRootClick => {
                "Browse the clicked root path directory; the current root stays unchanged."
            }
            Self::EntryRootHover => "Highlight the directory root path segment under the pointer.",
            Self::EntryPreviewClick => {
                "Select the clicked directory preview entry; clear the query if it excludes that entry."
            }
            Self::EntryPreviewHover => "Highlight the directory preview entry under the pointer.",
            Self::EntryParent => "Browse the parent directory in a fresh temporary view.",
            Self::EntryFollowLink => {
                "Follow the selected symbolic link to its resolved directory or file, keeping the query; M-, returns."
            }
            Self::EntryToggleRoot => {
                "Return a directory zoom to the project root, preserving the query and cursor; otherwise switch between the project root and the directory where it was opened."
            }
            Self::EntryHistoryBack => {
                "Go back to the directory this window showed before, with its query, cursor and selection."
            }
            Self::EntryHistoryForward => {
                "Go forward again to the directory left by going back, with its query, cursor and selection."
            }
            Self::EntryRefresh => {
                "Refresh shared directory facts while preserving window search state."
            }
            Self::EntryHidden => "Toggle hidden entries in the shared directory discovery policy.",
            Self::EntryIgnore => "Toggle ignore rules in the shared directory discovery policy.",
            Self::EntryContentScope => {
                "Toggle content conditions between one matching line and the whole file; each window retains its choice."
            }
            Self::EntryContentView => {
                "Toggle content results between a directory tree and a flat list of matching lines; keep the query and selected file."
            }
            Self::EntryCycleKinds => {
                "Cycle the listing between files (their directories stay as context rows), directories only and both; keep the query and selected entry."
            }
            Self::FindFileParentDirectory => "Search from the parent directory.",
            Self::FindFileChildDirectory(_) => {
                "Search one directory down, toward the selected file; M-2 to M-4 go that many levels down, stopping at the selected file's directory. The query and the selected file stay."
            }
            Self::FindFileAnchorDirectory => "Search again from the selected file's directory.",
            Self::FindFileToggleRoot => {
                "Search from the directory this picker was opened in (or the start directory), or from the project root when already there."
            }
            Self::FindFilePreviousRoot => {
                "Search again from the directory this picker searched from before, with the query and selected file it was left with; at the oldest, wrap to the newest."
            }
            Self::FindFileNextRoot => {
                "Step forward through the directories this picker searched from, as the previous-root command steps back; at the newest, wrap to the oldest."
            }
            Self::FindFileToggleHidden => {
                "List and match hidden files and folders, or hide them again, keeping the query and the selected file. A picker outside a project starts with them hidden."
            }
            Self::OrgCycle => {
                "Cycle the heading or plain list item at point, as Org does: folded (its first line only), then children (its text and its child headings or sub-items, each folded), then subtree (everything); one without children toggles between folded and open. On a block's #+begin_ line or a drawer's :NAME: line, fold or open that element alone. In other text, move to the heading above."
            }
            Self::OrgShifttab => {
                "Cycle the whole buffer (or the narrowed subtree), as Org does: overview (top-level headings), then contents (every heading, no text), then everything."
            }
            Self::NextItem => "Move to the next list item, or else the next heading.",
            Self::PreviousItem => "Move to the previous list item, or else the previous heading.",
            Self::NextSibling => "Move to the next heading at the same level.",
            Self::PreviousSibling => "Move to the previous heading at the same level.",
            Self::UpHeading => "Move to the current heading, then to its parent.",
            Self::OrgEnter => {
                "Follow the link under point, or the first link on the current displayed line when point is outside a link, with the same destination, marks and landing as clicking it. A line without links is unchanged."
            }
            Self::ToggleFold => "Fold or expand the entry at point.",
            Self::FoldEntry => "Fold the entry at point.",
            Self::UnfoldEntry => "Expand the entry at point.",
            Self::FoldLevel(_) => {
                "Show the headings of levels 1 to the key's digit (1 to 5) with their text, and nothing deeper: a heading of that level shows its own text and hides its child headings (marked ↴); 1 shows the top level only. 0, or the deepest level or past it, shows everything: every heading and body open. In source buffers, symbol nesting supplies the levels and boundary symbols fold their whole contents."
            }
            Self::FoldMoreLevels => {
                "Show one more headline level than now, with its text; the depth is the deepest level shown, so a deeper heading under a fold does not count. Reaching the deepest heading's level shows everything, every body open."
            }
            Self::FoldFewerLevels => {
                "Show one headline level less than now, with the text of the levels still shown, down to the top level only (see core/outline-show-more-levels)."
            }
            Self::NarrowToSubtree => {
                "Narrow the window to the subtree at point: the heading or symbol and everything under it. From the tree, narrow to the selected entry."
            }
            Self::Widen => {
                "Show the whole buffer again after narrowing, whatever narrowed it (core/outline-narrow-to-subtree, a --zoom section or a symbol)."
            }
            Self::NarrowToSubtreeToggle => {
                "Widen when the window is narrowed, and otherwise narrow to the subtree at point (from the tree, the selected entry). Narrowing is the window's zoom: a subtree narrowed here, a --zoom section and a source view's symbol all count as narrowed, and the toggle widens to the whole buffer rather than one level; use core/outline-narrow-to-subtree to narrow to another subtree directly."
            }
            Self::Help => "Show *help*: every key, with the keys of the buffer it was opened from.",
            Self::KillRingSave => {
                "Copy the region as rendered, including folded bodies, and deactivate the mark on success."
            }
            Self::CopyRegionVisible => {
                "Copy the region as rendered with folded bodies omitted, and deactivate the mark on success."
            }
            Self::SetMark => {
                "Set the mark at point and activate the region; repeated, toggle activation."
            }
            Self::ExchangePointAndMark => "Exchange point and mark and activate the region.",
            Self::MarkWholeBuffer => "Put point at the start and mark at the end of the buffer.",
            Self::PopGlobalMark => "Go to the newest global mark and rotate the global ring.",
            Self::DeactivateMark => "Deactivate the region, keeping the mark.",
            Self::PopMark => {
                "Go to the buffer mark, rotate older marks, and deactivate the region."
            }
            Self::PreviousBuffer => "Step back through the buffers this window showed.",
            Self::NextBuffer => "Step forward through the buffers this window showed.",
            Self::ForwardChar => "Move point forward one displayed cell.",
            Self::BackwardChar => "Move point backward one displayed cell.",
            Self::ForwardWord => "Move point to the end of the next displayed word.",
            Self::BackwardWord => "Move point to the beginning of the previous displayed word.",
            Self::BeginningOfLine => {
                "Move to the row start, or source line start with wrapping off."
            }
            Self::EndOfLine => "Move to the row end, or source line end with wrapping off.",
            Self::LineDown => "Move point down a line; the window scrolls at its edge.",
            Self::LineUp => "Move point up a line; the window scrolls at its edge.",
            Self::ForwardParagraph => {
                "Move point forward to the separator line that ends the paragraph."
            }
            Self::BackwardParagraph => {
                "Move point backward to the separator line that starts the paragraph."
            }
            Self::PageDown => "Scroll down a page; point keeps its row on screen.",
            Self::HalfPageDown => "Move point down half a page.",
            Self::HalfPageUp => "Move point up half a page.",
            Self::SetMajorMode(mode) => mode.doc.unwrap_or("Show the buffer in this major mode."),
            Self::ToggleMinorMode(mode) => mode.doc.unwrap_or("Switch the minor mode on or off."),
            Self::Registered(command) => command.doc,
            Self::LoadTheme => {
                "Choose the base theme, previewing each one live; overlays stay on top, and the choice is kept for the next start."
            }
            Self::EnableTheme => {
                "Stack a theme from the faces file on top as an overlay, previewing it live; kept for the next start."
            }
            Self::DisableTheme => {
                "Remove an overlay theme from the stack, previewing the result live; kept for the next start."
            }
            Self::OrgToggleLevelNumbers => {
                "Show or hide each heading's level in faint subscript digits after its bullet (●₁, ●₂), in every buffer of the session."
            }
            Self::OutlineToggleIds => {
                "Show or hide each heading's Org ID (the [ID] after its title) in the heading tree, in every buffer of the session. The command-line --tree output always shows them."
            }
            Self::OrgCycleKeywordMarkers => {
                "Cycle how headings show their TODO keyword, in every buffer of the session: the keyword alone, its marker beside it (☐ TODO, ◧ STARTED, ⧗ WAITING, ☑ DONE, ☒ CANCELLED), or the marker instead of it. A file's own #+TODO: words take the TODO or DONE marker by their side of the |."
            }
            Self::SetFillColumn => {
                "Ask in the minibuffer for the column this buffer's paragraphs and list items fill to, as Emacs's set-fill-column does, starting from the current column. A number is kept between 20 and 500, and the echo says when it was clamped; anything else changes nothing. Only this buffer changes, in every window that shows it; other buffers keep theirs. Rows still wrap at the window's width."
            }
            Self::SetFrameRate => {
                "Choose this frame's publication rate from a menu: none (unrestricted), auto (60 frames per second at phone width, else unrestricted), 30, 60 or 120. The current policy is selected and marked. An explicit rate applies at every terminal width and during previews; configuration is unchanged. The echo reports the new rate."
            }
            Self::ToggleLineWrap => {
                "Toggle soft wrapping for this buffer in every window that shows it, remembering the previous wrapping style. Other buffers keep their setting. With wrapping off, the window scrolls horizontally to keep point visible and marks clipped text at its edges."
            }
            Self::LineWrapReset => {
                "Clear this buffer's line-wrap override and inherit source.line-wrap-style from config.toml again (indented by default)."
            }
            Self::FillColumnReset => {
                "Give this buffer its file's own fill column again (fill-column in its -*- line or Local Variables), else the default: 80, or what fill.column in config.toml sets."
            }
            Self::ConfirmYes => {
                "Answer yes: do what the confirmation window asks about, such as opening the link in the browser."
            }
            Self::ConfirmNo => {
                "Answer no and close the confirmation window; with no answer it says no by itself after 5 seconds."
            }
        }
    }

    /// The commands that only their keys run: `M-x` cannot start them
    /// (they need a key sequence, a picker or a prompt), so it does not
    /// list them, but each has a name all the same. Tests check they need
    /// no registrar.
    #[cfg(test)]
    pub(in crate::tui) const KEYED: &'static [Command] = &[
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

    /// Every command, including the major-mode commands exposed by the loader.
    #[cfg(test)]
    pub(super) fn all() -> impl Iterator<Item = Self> {
        let mut all: Vec<Self> = Vec::new();
        for command in registry::builtin_commands().chain(
            crate::test_fixtures::CATALOG
                .mode_commands()
                .map(Self::SetMajorMode),
        ) {
            if !all.contains(&command) {
                all.push(command);
            }
        }
        all.into_iter()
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
                | Self::ForwardParagraph
                | Self::BackwardParagraph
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
    pub hosted_entries: Option<super::entry_view::EntryCapabilities>,
    /// What decides the window's active minor modes ([`Self::active`]).
    pub minor: MinorModeFacts,
    pub pick_invocation: bool,
    /// A pick was left for browsing (`M-p`) and can be resumed.
    pub pick_browsing: bool,
    pub tree_visible: bool,
    pub narrowed: bool,
    /// The buffer shows a whole file as written ([`registry::Requirement::WholeFile`]).
    pub whole_file: bool,
    /// The file writer may replace that file ([`registry::Requirement::FileEdit`]).
    pub file_edit: bool,
    pub update_supported: bool,
    pub reload_supported: bool,
    pub link_supported: bool,
    pub anchor_supported: bool,
    pub link_preview_supported: bool,
    pub editor_supported: bool,
    pub info_supported: bool,
    pub multiple_windows: bool,
    pub can_split: bool,
    pub window_input: bool,
}

impl CommandContext {
    fn supports(&self, requirement: registry::Requirement) -> bool {
        use registry::Requirement::*;
        match requirement {
            WindowInput => self.window_input,
            Document => self.mode.document().is_some(),
            Outline => self.mode.document().is_some() || self.mode.symbols().is_some(),
            Links => self.link_supported,
            WholeFile => self.whole_file,
            FileEdit => self.file_edit,
            Reload => self.reload_supported,
            ModeUpdate => self.update_supported,
            Editor => self.editor_supported,
            FileInfo => self.info_supported,
            MultipleWindows => self.multiple_windows,
            CanSplit => self.can_split,
            Narrowed => self.narrowed,
            TreeVisible => self.tree_visible,
        }
    }

    pub(super) fn for_mode(mode: &'static MajorMode) -> Self {
        Self {
            mode,
            owner: None,
            hosted_entries: None,
            minor: MinorModeFacts::default(),
            pick_invocation: false,
            pick_browsing: false,
            tree_visible: false,
            narrowed: false,
            whole_file: !mode.is_special(),
            file_edit: !mode.is_special(),
            update_supported: false,
            reload_supported: !mode.is_special(),
            link_supported: !mode.is_special(),
            anchor_supported: false,
            link_preview_supported: false,
            editor_supported: !mode.is_special(),
            info_supported: !mode.is_special(),
            multiple_windows: false,
            can_split: false,
            window_input: true,
        }
    }

    /// The window's active minor modes, as `M-x` and `*help*` list their
    /// commands: the one rule over [`Self::minor`].
    pub(super) fn minor_modes(&self) -> MinorModes {
        active_minor_modes(&self.minor, ActiveFor::Commands)
    }

    /// Whether minor mode `mode` is active in the window.
    pub(super) fn active(&self, mode: Mode) -> bool {
        self.minor_modes().contains(&mode)
    }

    /// The mode of an overlay that hosts entries over the window.
    pub(super) fn hosted_mode(&self) -> Option<Mode> {
        self.minor.overlay.filter(|_| self.minor.overlay_hosts)
    }

    /// The window shows live directory entries.
    pub(super) fn entries_live(&self) -> bool {
        self.minor.window == Some(Mode::EntrySearch)
    }

    /// The window's own search, whose input `M-x` edits.
    pub(super) fn native_search(&self) -> Option<Mode> {
        self.minor
            .window
            .filter(|mode| matches!(mode, Mode::Isearch | Mode::HeadingSearch | Mode::TreeSearch))
    }
}

impl Command {
    /// Standalone pickers retain their entry owner until acceptance or cancellation.
    /// Raw key/pointer dispatch and named-command eligibility share this policy;
    /// this question does not require the key payload or an overlay origin.
    pub(super) fn standalone_pick_allowed(self) -> bool {
        if let Self::Registered(descriptor) = self {
            return descriptor.interactive.standalone_pick;
        }
        matches!(
            self,
            Self::Quit
                | Self::QuitQuietly
                | Self::Suspend
                | Self::Execute
                | Self::ZoxideJump
                | Self::ZoxideProjects
                | Self::ZoxideOpenListing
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
                | Self::SelectionDwim
                | Self::PickerCollectFile
                | Self::PickerClearSelection
                | Self::PickerReviewSelection
                | Self::PickerAccept
                | Self::PickerBrowse
                | Self::PickerCancel
                | Self::EntrySearch
                | Self::EntryNextMatch
                | Self::EntryPreviousMatch
                | Self::EntrySelectRow
                | Self::EntrySelectOrAcceptRow
                | Self::EntryRootClick
                | Self::EntryRootHover
                | Self::EntryLinkClick
                | Self::EntryLinkHover
                | Self::EntryPreviewClick
                | Self::EntryPreviewHover
                | Self::EntryParent
                | Self::EntryFollowLink
                | Self::EntryToggleRoot
                | Self::EntryHistoryBack
                | Self::EntryHistoryForward
                | Self::EntryRefresh
                | Self::EntryHidden
                | Self::EntryIgnore
                | Self::EntryContentScope
                | Self::EntryContentView
                | Self::EntryCycleKinds
                | Self::ConfirmYes
                | Self::ConfirmNo
        )
    }

    /// Help may describe supported pointer bindings without offering them in M-x.
    pub(super) fn available_binding(self, context: &CommandContext) -> bool {
        self.available(context)
            || super::pick_invocation::Invocation::eligible(self, context.pick_invocation, false)
                && context
                    .hosted_entries
                    .is_some_and(|entries| entries.supports_hosted(self))
    }

    /// Whether this named operation is supported by its invocation owner.
    /// Exhaustive command metadata keeps new commands from inheriting a blanket
    /// global permission. This asks pure facts, independently of key bindings.
    pub(super) fn available(self, context: &CommandContext) -> bool {
        if !super::pick_invocation::Invocation::eligible(
            self,
            context.pick_invocation,
            context.hosted_entries.is_some(),
        ) {
            return false;
        }
        let mode = context.mode;
        let entries = context.entries_live() && mode.entries().is_some();
        let search = context.native_search().is_some();
        let ordinary = context.window_input && !entries;
        let document = ordinary && context.supports(registry::Requirement::Document);
        let outline = ordinary && context.supports(registry::Requirement::Outline);
        match self {
            Self::MouseFollowLink
            | Self::MouseSetPoint
            | Self::MouseDragRegion
            | Self::MouseExtendRegion
            | Self::MouseDragVerticalLine
            | Self::MouseDragModeLine
            | Self::WhichKeyPreviousPage
            | Self::WhichKeyNextPage
            | Self::WhichKeyHelp
            | Self::EntrySelectRow
            | Self::EntrySelectOrAcceptRow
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
            _ if context.hosted_entries.is_some() => {
                matches!(
                    self,
                    Self::Execute | Self::Help | Self::ZoxideJump | Self::SelectionDwim
                ) || context
                    .hosted_entries
                    .is_some_and(|entries| entries.supports_hosted(self))
            }
            Self::ModelineOpenPath | Self::ModelineHoverPath => context.window_input,
            Self::Registered(descriptor) => {
                registry::interactive_available(&descriptor.interactive, context)
                    && descriptor.name.mode.is_none_or(|mode| context.active(mode))
            }
            Self::ToggleMinorMode(record) if record.buffer_local => {
                ordinary
                    && mode.offered_minor_modes().any(|offered| offered == record)
                    && (record
                        .requires
                        .iter()
                        .all(|requirement| context.supports(*requirement))
                        || context.active(Mode::of(record)))
            }
            Self::ToggleMinorMode(_) => context.window_input,
            Self::SetMajorMode(target) => {
                context.window_input && (target.entries().is_some() || !mode.is_special())
            }
            Self::KillBuffer
            | Self::BuryBuffer
            | Self::OpenProjectFile
            | Self::OpenMarkedBuffer
            | Self::ShowLog
            | Self::ShowSelections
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
            | Self::Quit
            | Self::QuitQuietly
            | Self::SessionExitCd => true,
            Self::RefreshInteractionStats => mode
                .generator()
                .and_then(|generator| generator.refresh_command())
                .is_some_and(|name| self.identity().is_named(name)),
            Self::Execute => context.window_input || search,
            Self::ZoxideJump => context.window_input,
            Self::ZoxideProjects | Self::ZoxideOpenListing => false,
            Self::PickerMode => context.window_input && context.entries_live(),
            Self::PickerAccept | Self::PickerCancel => context.pick_invocation,
            // Only a pick that collects (not `--single`) leaves for browsing,
            // and a listing returns to the pick it left.
            Self::PickerBrowse => {
                (context.pick_invocation || context.pick_browsing) && context.active(Mode::Picker)
            }
            Self::SelectionDwim => context.window_input,
            Self::SelectionsVisit
            | Self::SelectionsRemove
            | Self::SelectionsCopy
            | Self::SelectionsCopyAll
            | Self::SelectionsMoveUp
            | Self::SelectionsMoveDown => {
                ordinary
                    && mode
                        .get::<super::selection::review::SelectionsBuffer>()
                        .is_some()
            }
            Self::PickerCollectFile | Self::PickerClearSelection | Self::PickerReviewSelection => {
                context.window_input && context.active(Mode::Picker)
            }
            Self::EntryRootClick
            | Self::EntryRootHover
            | Self::EntryLinkClick
            | Self::EntryLinkHover
            | Self::EntryPreviewClick
            | Self::EntryPreviewHover
            | Self::EntrySearch
            | Self::EntryNextMatch
            | Self::EntryPreviousMatch
            | Self::EntryParent
            | Self::EntryFollowLink
            | Self::EntryToggleRoot
            | Self::EntryHistoryBack
            | Self::EntryHistoryForward
            | Self::EntryRefresh
            | Self::EntryHidden
            | Self::EntryIgnore
            | Self::EntryContentScope
            | Self::EntryContentView
            | Self::EntryCycleKinds => context.window_input && entries,
            Self::IsearchCompleteWord => context.active(Mode::Isearch),
            Self::IsearchForward | Self::IsearchReverse => context.window_input || search,
            Self::SearchHeadings => {
                context.window_input && (entries || outline) || context.active(Mode::HeadingSearch)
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
            Self::CancelTree | Self::AcceptTree => outline && context.active(Mode::Tree),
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
            Self::UpdateModeContent => ordinary && context.update_supported,
            Self::ToggleFundamentalMode => ordinary && !mode.is_special(),
            Self::ClosePreview => ordinary && context.active(Mode::CompanionPreview),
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
            | Self::KillRingSave
            | Self::CopyRegionVisible
            | Self::SetMark
            | Self::ExchangePointAndMark
            | Self::MarkWholeBuffer
            | Self::DeactivateMark
            | Self::PopGlobalMark
            | Self::ForwardChar
            | Self::BackwardChar
            | Self::ForwardWord
            | Self::BackwardWord
            | Self::BeginningOfLine
            | Self::EndOfLine
            | Self::ForwardParagraph
            | Self::BackwardParagraph => ordinary,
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
            ChordKey::Area(PointerArea::Body) => {
                out.push_str("<body>");
                return out;
            }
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
            ChordKey::Area(PointerArea::DirectoryPreview) => {
                out.push_str("<directory-preview>");
                return out;
            }
            ChordKey::Area(PointerArea::DirectoryLinkSegment) => {
                out.push_str("<directory-link-segment>");
                return out;
            }
            ChordKey::Area(PointerArea::DirectoryRoot) => {
                out.push_str("<directory-root>");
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
            ChordKey::UpMouse(button) => {
                out.push_str(&format!("<mouse-{button}>"));
                return out;
            }
            ChordKey::DragMouse(button) => {
                out.push_str(&format!("<drag-mouse-{button}>"));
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
    if lower == "body" {
        return Ok(KeyChord {
            key: ChordKey::Area(PointerArea::Body),
            modifiers,
        });
    }
    for (prefix, drag) in [("drag-mouse-", true), ("mouse-", false)] {
        if let Some(button) = lower
            .strip_prefix(prefix)
            .and_then(|button| button.parse::<u8>().ok())
            .filter(|button| (1..=3).contains(button))
        {
            return Ok(KeyChord {
                key: if drag {
                    ChordKey::DragMouse(button)
                } else {
                    ChordKey::UpMouse(button)
                },
                modifiers,
            });
        }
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
    if lower == "directory-preview" {
        return Ok(KeyChord {
            key: ChordKey::Area(PointerArea::DirectoryPreview),
            modifiers,
        });
    }
    if lower == "directory-link-segment" {
        return Ok(KeyChord {
            key: ChordKey::Area(PointerArea::DirectoryLinkSegment),
            modifiers,
        });
    }
    if lower == "directory-root" {
        return Ok(KeyChord {
            key: ChordKey::Area(PointerArea::DirectoryRoot),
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
mod tests;
