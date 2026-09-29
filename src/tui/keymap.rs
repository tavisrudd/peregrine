//! Named commands and multi-key bindings for document and menu modes.
//! A menu's local minor map precedes the shared minibuffer map, so its
//! bindings can override editing defaults without copying the whole map.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::HashMap;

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
    code: KeyCode,
    modifiers: KeyModifiers,
}

impl From<KeyEvent> for KeyChord {
    fn from(key: KeyEvent) -> Self {
        let mut modifiers = key.modifiers;
        if modifiers.contains(KeyModifiers::META) {
            modifiers.remove(KeyModifiers::META);
            modifiers.insert(KeyModifiers::ALT);
        }
        Self {
            code: key.code,
            modifiers,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Command {
    CloseFile,
    Quit,
    Start,
    End,
    EditInEditor,
    Suspend,
    OpenProjectFile,
    OpenMarkedBuffer,
    ShowLog,
    FileInfo,
    Execute,
    FindDefinition,
    SearchHeadings,
    IsearchForward,
    IsearchReverse,
    ToggleTree,
    ShowMarks,
    ToggleDrawers,
    FoldChildren,
    UnfoldChildren,
    Recenter,
    MenuNext,
    MenuPrevious,
    MenuNextWrap,
    MenuPreviousWrap,
    MenuAccept,
    MenuCancel,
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
    FindFileParentDirectory,
    FindFileChildDirectory,
    FindFileAnchorDirectory,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Resolution {
    Command(Command),
    Prefix,
    Unbound,
    Undefined,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[allow(dead_code)] // Custom modes are registered by the planned extension host.
pub(super) enum Mode {
    Org,
    Markdown,
    Source,
    Directory,
    Tree,
    Isearch,
    HeadingSearch,
    TreeSearch,
    MarkSearch,
    FindFile,
    BufferSearch,
    CommandPalette,
    Xref,
    Minibuffer,
    Help,
    Custom(u32),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum Scope {
    Global,
    Major(Mode),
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

#[derive(Default)]
pub(super) struct Keymap {
    bindings: HashMap<Scope, KeyNode>,
    active: Vec<Scope>,
    pending: Vec<KeyChord>,
}

#[derive(Default)]
struct KeyNode {
    command: Option<Command>,
    children: HashMap<KeyChord, KeyNode>,
}

impl KeyNode {
    fn at(&self, keys: &[KeyChord]) -> Option<&Self> {
        keys.iter()
            .try_fold(self, |node, key| node.children.get(key))
    }
}

impl Keymap {
    pub(super) fn document_defaults() -> Self {
        let mut map = Self::default();
        map.bind_kbd("q", Command::CloseFile).unwrap();
        map.bind_kbd("x q", Command::Quit).unwrap();
        map.bind_kbd("M--", Command::Quit).unwrap();
        map.bind_kbd("g s", Command::Start).unwrap();
        map.bind_kbd("g e", Command::End).unwrap();
        map.bind_kbd("M-RET", Command::EditInEditor).unwrap();
        map.bind_kbd("C-z", Command::Suspend).unwrap();
        map.bind_kbd("x f", Command::OpenProjectFile).unwrap();
        map.bind_kbd("C-x C-f", Command::OpenProjectFile).unwrap();
        map.bind_kbd("x b", Command::OpenMarkedBuffer).unwrap();
        map.bind_kbd("C-x b", Command::OpenMarkedBuffer).unwrap();
        map.bind_kbd("<f7> m", Command::OpenMarkedBuffer).unwrap();
        map.bind_kbd("x i", Command::FileInfo).unwrap();
        map.bind_kbd("M-x", Command::Execute).unwrap();
        map.bind_kbd_in(Scope::Global, "M-.", Command::FindDefinition)
            .unwrap();
        for mode in [Mode::Org, Mode::Markdown, Mode::Source] {
            map.bind_kbd_in(Scope::Major(mode), "M-t", Command::SearchHeadings)
                .unwrap();
            map.bind_kbd_in(Scope::Major(mode), "M-<right>", Command::FoldChildren)
                .unwrap();
            map.bind_kbd_in(Scope::Major(mode), "M-<left>", Command::UnfoldChildren)
                .unwrap();
        }
        for mode in [
            Mode::Isearch,
            Mode::HeadingSearch,
            Mode::TreeSearch,
            Mode::MarkSearch,
            Mode::FindFile,
            Mode::BufferSearch,
            Mode::CommandPalette,
            Mode::Xref,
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
        let input = Scope::Minor(Mode::Minibuffer);
        for (key, command) in [
            ("C-a", Command::InputStart),
            ("C-e", Command::InputEnd),
            ("C-b", Command::InputBackwardChar),
            ("C-f", Command::InputForwardChar),
            ("M-b", Command::InputBackwardWord),
            ("M-f", Command::InputForwardWord),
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
        let file = Scope::Minor(Mode::FindFile);
        map.bind_kbd_in(file, "C-l", Command::FindFileParentDirectory)
            .unwrap();
        map.bind_kbd_in(file, "M-o", Command::FindFileChildDirectory)
            .unwrap();
        map.bind_kbd_in(file, "C-o", Command::FindFileAnchorDirectory)
            .unwrap();
        map
    }

    pub(super) fn bind(&mut self, keys: &[KeyChord], command: Command) {
        self.bind_in(Scope::Global, keys, command);
    }

    pub(super) fn bind_in(&mut self, scope: Scope, keys: &[KeyChord], command: Command) {
        assert!(!keys.is_empty());
        let mut node = self.bindings.entry(scope).or_default();
        for key in keys {
            node = node.children.entry(*key).or_default();
        }
        node.command = Some(command);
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

    pub(super) fn set_modes(&mut self, major: Mode, minors: &[Mode], contexts: &[Context]) {
        let mut active: Vec<_> = contexts.iter().rev().copied().map(Scope::Context).collect();
        active.extend(minors.iter().rev().copied().map(Scope::Minor));
        active.push(Scope::Major(major));
        active.push(Scope::Global);
        if self.active != active {
            self.cancel();
            self.active = active;
        }
    }

    pub(super) fn cancel(&mut self) {
        self.pending.clear();
    }

    pub(super) fn which_key(&self) -> Option<String> {
        if self.pending.is_empty() {
            return None;
        }
        let prefix = self
            .pending
            .iter()
            .copied()
            .map(KeyChord::label)
            .collect::<Vec<_>>()
            .join(" ");
        let mut choices = Vec::new();
        for scope in &self.active {
            if let Some(node) = self
                .bindings
                .get(scope)
                .and_then(|root| root.at(&self.pending))
            {
                for (key, child) in &node.children {
                    let label = key.label();
                    if !choices
                        .iter()
                        .any(|(existing, _): &(String, Option<Command>)| *existing == label)
                    {
                        choices.push((label, child.command));
                    }
                }
                // No break: `feed` falls through to later scopes for keys the
                // earlier ones do not bind under this prefix, so they are
                // choices too. An earlier scope's binding shadows a later one.
            }
            if matches!(scope, Scope::Minor(mode) if mode.is_text_input()) {
                break;
            }
        }
        let mut choices: Vec<_> = choices
            .into_iter()
            .map(|(key, command)| format!("{key} {}", command.map_or("prefix", Command::label)))
            .collect();
        choices.sort();
        Some(format!("{prefix} →  {}", choices.join("   ·   ")))
    }

    pub(super) fn feed(&mut self, key: KeyEvent) -> Resolution {
        let was_pending = !self.pending.is_empty();
        self.pending.push(key.into());
        let scopes = if self.active.is_empty() {
            &[Scope::Global][..]
        } else {
            &self.active
        };
        for scope in scopes {
            if let Some(node) = self
                .bindings
                .get(scope)
                .and_then(|root| root.at(&self.pending))
            {
                if let Some(command) = node.command {
                    self.cancel();
                    return Resolution::Command(command);
                }
                if !node.children.is_empty() {
                    return Resolution::Prefix;
                }
            }
            if matches!(scope, Scope::Minor(mode) if mode.is_text_input()) {
                break;
            }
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
    fn is_text_input(self) -> bool {
        matches!(self, Self::Minibuffer | Self::Help)
    }
}

impl Command {
    fn label(self) -> &'static str {
        match self {
            Self::CloseFile => "close file",
            Self::Quit => "quit",
            Self::Start => "start",
            Self::End => "end",
            Self::EditInEditor => "open editor",
            Self::Suspend => "suspend",
            Self::OpenProjectFile => "project file",
            Self::OpenMarkedBuffer => "marked buffers",
            Self::ShowLog => "log",
            Self::FileInfo => "file info",
            Self::Execute => "execute command",
            Self::FindDefinition => "find definition",
            Self::SearchHeadings => "headings",
            Self::IsearchForward => "search text",
            Self::IsearchReverse => "reverse search",
            Self::ToggleTree => "tree",
            Self::ShowMarks => "marks",
            Self::ToggleDrawers => "drawers",
            Self::FoldChildren => "fold children",
            Self::UnfoldChildren => "unfold children",
            Self::Recenter => "recenter",
            Self::MenuNext => "next result",
            Self::MenuPrevious => "previous result",
            Self::MenuNextWrap => "next, wrapping",
            Self::MenuPreviousWrap => "previous, wrapping",
            Self::MenuAccept => "accept",
            Self::MenuCancel => "cancel",
            Self::InputStart => "start of input",
            Self::InputEnd => "end of input",
            Self::InputBackwardChar => "backward character",
            Self::InputForwardChar => "forward character",
            Self::InputBackwardWord => "backward word",
            Self::InputForwardWord => "forward word",
            Self::InputDeleteWord => "delete word",
            Self::InputCapitalizeWord => "capitalize word",
            Self::InputLowercaseWord => "lowercase word",
            Self::InputUppercaseWord => "uppercase word",
            Self::InputKillLine => "kill line",
            Self::InputKillAll => "clear input",
            Self::InputKillBackwardWord => "delete previous word",
            Self::InputDeleteBackward => "delete backward",
            Self::InputDeleteForward => "delete forward",
            Self::FindFileParentDirectory => "parent directory",
            Self::FindFileChildDirectory => "selected child directory",
            Self::FindFileAnchorDirectory => "selected file directory",
        }
    }
}

impl KeyChord {
    fn label(self) -> String {
        let mut out = String::new();
        if self.modifiers.contains(KeyModifiers::CONTROL) {
            out.push_str("C-");
        }
        if self.modifiers.contains(KeyModifiers::ALT) {
            out.push_str("M-");
        }
        if self.modifiers.contains(KeyModifiers::SHIFT) {
            out.push_str("S-");
        }
        if self.modifiers.contains(KeyModifiers::SUPER) {
            out.push_str("s-");
        }
        if self.modifiers.contains(KeyModifiers::HYPER) {
            out.push_str("H-");
        }
        match self.code {
            KeyCode::Char(ch) => out.push(ch),
            KeyCode::Enter => out.push_str("RET"),
            KeyCode::Esc => out.push_str("ESC"),
            KeyCode::Tab => out.push_str("TAB"),
            KeyCode::BackTab => out.push_str("backtab"),
            KeyCode::Up => out.push_str("up"),
            KeyCode::Down => out.push_str("down"),
            KeyCode::Left => out.push_str("left"),
            KeyCode::Right => out.push_str("right"),
            other => out.push_str(&format!("{other:?}")),
        }
        out
    }
}

#[cfg(test)]
fn plain(ch: char) -> KeyChord {
    KeyChord {
        code: KeyCode::Char(ch),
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
    loop {
        let Some((prefix, tail)) = rest.split_once('-') else {
            break;
        };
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
    let code = match name.to_ascii_lowercase().as_str() {
        "spc" | "space" => KeyCode::Char(' '),
        "ret" | "return" | "enter" => KeyCode::Enter,
        "tab" => KeyCode::Tab,
        "backtab" | "iso-lefttab" => KeyCode::BackTab,
        "esc" | "escape" => KeyCode::Esc,
        "del" | "backspace" => KeyCode::Backspace,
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
    Ok(KeyChord { code, modifiers })
}

#[cfg(test)]
mod tests {
    use super::*;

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
            Resolution::Command(Command::OpenProjectFile)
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
            Resolution::Command(Command::CloseFile)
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
    fn major_and_minor_maps_override_global_bindings() {
        let mut map = Keymap::document_defaults();
        map.bind_kbd_in(Scope::Major(Mode::Source), "q", Command::Start)
            .unwrap();
        map.bind_kbd_in(Scope::Minor(Mode::Tree), "q", Command::End)
            .unwrap();
        map.set_modes(Mode::Org, &[], &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
            Resolution::Command(Command::CloseFile)
        );
        map.set_modes(Mode::Source, &[], &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
            Resolution::Command(Command::Start)
        );
        map.set_modes(Mode::Source, &[Mode::Tree], &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
            Resolution::Command(Command::End)
        );
        map.set_modes(Mode::Source, &[Mode::Minibuffer, Mode::Isearch], &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
            Resolution::Unbound
        );
    }

    #[test]
    fn contextual_map_overrides_mode_and_text_input_hides_global_keys() {
        let mut map = Keymap::document_defaults();
        map.bind_kbd_in(Scope::Context(Context::Link), "q", Command::Start)
            .unwrap();
        map.set_modes(Mode::Org, &[Mode::Tree], &[Context::Link]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
            Resolution::Command(Command::Start)
        );
        map.set_modes(Mode::Org, &[Mode::Minibuffer], &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
            Resolution::Unbound
        );
    }

    #[test]
    fn find_file_map_overrides_shared_minibuffer_bindings() {
        let mut map = Keymap::document_defaults();
        map.set_modes(Mode::Org, &[Mode::Minibuffer, Mode::FindFile], &[]);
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

    #[test]
    fn each_search_menu_inherits_the_same_editing_map() {
        let mut map = Keymap::document_defaults();
        for mode in [
            Mode::Isearch,
            Mode::HeadingSearch,
            Mode::TreeSearch,
            Mode::MarkSearch,
            Mode::FindFile,
            Mode::BufferSearch,
            Mode::CommandPalette,
            Mode::Xref,
        ] {
            map.set_modes(Mode::Org, &[Mode::Minibuffer, mode], &[]);
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)),
                Resolution::Command(Command::InputStart)
            );
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT)),
                Resolution::Command(Command::InputDeleteWord)
            );
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
                Resolution::Command(Command::MenuNext)
            );
        }
    }

    #[test]
    fn alt_arrows_fold_children_in_document_modes_only() {
        let mut map = Keymap::document_defaults();
        for mode in [Mode::Org, Mode::Markdown, Mode::Source] {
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
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE)),
                Resolution::Unbound
            );
        }
        map.set_modes(Mode::Org, &[Mode::Minibuffer, Mode::Isearch], &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT)),
            Resolution::Unbound
        );
        map.set_modes(Mode::Directory, &[], &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT)),
            Resolution::Unbound
        );
    }

    #[test]
    fn buffer_picker_aliases_share_one_command() {
        for binding in ["x b", "C-x b", "<f7> m"] {
            let mut map = Keymap::document_defaults();
            map.set_modes(Mode::Org, &[], &[]);
            let keys = kbd(binding).unwrap();
            for key in &keys[..keys.len() - 1] {
                assert_eq!(
                    map.feed(KeyEvent::new(key.code, key.modifiers)),
                    Resolution::Prefix
                );
            }
            let last = keys.last().unwrap();
            assert_eq!(
                map.feed(KeyEvent::new(last.code, last.modifiers)),
                Resolution::Command(Command::OpenMarkedBuffer)
            );
        }
    }

    #[test]
    fn palette_bindings_name_keys_that_run_their_command() {
        for (binding, command) in crate::tui::command_palette::entry_bindings() {
            if binding.is_empty() {
                continue;
            }
            let keys = kbd(binding).unwrap();
            let resolutions: Vec<_> = [Mode::Org, Mode::Markdown, Mode::Source]
                .iter()
                .map(|&major| {
                    let mut map = Keymap::document_defaults();
                    map.set_modes(major, &[], &[]);
                    let mut last = Resolution::Unbound;
                    for key in &keys {
                        last = map.feed(KeyEvent::new(key.code, key.modifiers));
                    }
                    last
                })
                .collect();
            // Bound in the keymap, or, for keys the views still handle
            // directly, the very key the palette sends for the command.
            let bound = resolutions.contains(&Resolution::Command(command));
            let sent = resolutions
                .iter()
                .all(|resolution| *resolution == Resolution::Unbound)
                && keys.len() == 1
                && matches!(
                    crate::tui::palette_event(command),
                    Some(crossterm::event::Event::Key(key))
                        if key.code == keys[0].code && key.modifiers == keys[0].modifiers
                );
            let resolves = bound || sent;
            assert!(resolves, "palette shows {binding:?} for {command:?}");
        }
    }

    #[test]
    fn which_key_lists_every_key_that_feed_accepts_after_a_prefix() {
        let mut map = Keymap::document_defaults();
        map.bind_kbd_in(Scope::Minor(Mode::Tree), "x z", Command::Quit)
            .unwrap();
        map.set_modes(Mode::Org, &[Mode::Tree], &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
            Resolution::Prefix
        );
        let hint = map.which_key().unwrap();
        assert!(hint.contains("z quit"), "{hint}");
        assert!(hint.contains("f project file"), "{hint}");
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE)),
            Resolution::Command(Command::OpenProjectFile)
        );
    }
}
