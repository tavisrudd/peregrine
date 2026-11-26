//! Qualified name values and their explicit display policy.
//! Command enumeration and dispatch remain with the keymap.

/// A group of names above modes, like an Emacs package prefix: a path of
/// segments, root first, joined by `/` (`core`; a nested one would be
/// `ext/sub`). Every name is qualified by one, as data: the built-in
/// modes and commands are all in [`Namespace::CORE`], and whatever is not
/// built in, such as an extension's, names its own.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Namespace(&'static [&'static str]);

impl Namespace {
    /// Every built-in mode and command.
    pub const CORE: Self = Self(&["core"]);
    /// Between the segments of a namespace, and between a namespace and a
    /// name.
    pub const SEPARATOR: char = '/';

    /// Borrow static name components without formatting a qualified name.
    pub const fn segments(self) -> &'static [&'static str] {
        self.0
    }

    /// A namespace from its path, root first.
    pub const fn new(path: &'static [&'static str]) -> Self {
        Self(path)
    }
}

/// How a place that shows names writes them. Every stored, compared and
/// bound name is fully qualified; this is only the display, and every
/// place that shows a name chooses one, with no default.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NameDisplay {
    /// `core/next-line`.
    Qualified,
    /// `next-line`: leaves out the leading `core` segment of the
    /// namespace and nothing else (`M-x` shows names this way for now).
    DropCore,
}

impl NameDisplay {
    /// The one function that writes a name: the namespace's segments, then
    /// `local`, joined by `/`.
    pub fn render(self, namespace: Namespace, local: &str) -> String {
        self.render_path(namespace.0, local)
    }

    /// The same rendering before a registration's namespace is interned.
    pub fn render_path(self, path: &[&str], local: &str) -> String {
        let path = match (self, path.split_first()) {
            (Self::DropCore, Some((&"core", rest))) => rest,
            _ => path,
        };
        let mut name = String::new();
        for segment in path {
            name.push_str(segment);
            name.push(Namespace::SEPARATOR);
        }
        name.push_str(local);
        name
    }
}

/// Session-lifetime storage for non-built-in names. Records are never unloaded;
/// command references may outlive a registry snapshot, just like static modes.
#[derive(Clone, Default)]
pub struct Interner {
    texts: std::collections::HashSet<&'static str>,
    paths: std::collections::HashSet<&'static [&'static str]>,
}

impl Interner {
    pub fn text(&mut self, text: &str) -> &'static str {
        if let Some(stored) = self.texts.get(text) {
            return stored;
        }
        let stored = Box::leak(text.to_owned().into_boxed_str());
        self.texts.insert(stored);
        stored
    }

    pub fn validate_namespace(path: &[&str]) -> Result<(), String> {
        if path.is_empty() || path[0] == "core" {
            return Err("an extension needs its own non-core namespace".into());
        }
        for segment in path {
            Self::validate_local(segment)?;
        }
        Ok(())
    }

    pub fn validate_local(text: &str) -> Result<(), String> {
        if text.is_empty()
            || text
                .chars()
                .any(|ch| ch == '/' || ch.is_whitespace() || ch.is_control())
        {
            return Err(format!("invalid name segment {text:?}"));
        }
        Ok(())
    }

    /// Call only after validating the complete registration.
    pub fn namespace(&mut self, path: &[&str]) -> Namespace {
        let segments: Vec<_> = path.iter().map(|segment| self.text(segment)).collect();
        if let Some(stored) = self.paths.get(segments.as_slice()) {
            return Namespace(stored);
        }
        let stored = Box::leak(segments.into_boxed_slice());
        self.paths.insert(stored);
        Namespace(stored)
    }
}

/// A name in a namespace: what a mode is called.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Name {
    pub namespace: Namespace,
    pub local: &'static str,
}

impl Name {
    pub const fn new(namespace: Namespace, local: &'static str) -> Self {
        Self { namespace, local }
    }

    /// A name in the `core` namespace.
    pub const fn core(local: &'static str) -> Self {
        Self::new(Namespace::CORE, local)
    }

    pub fn render(self, display: NameDisplay) -> String {
        display.render(self.namespace, self.local)
    }
}

/// Declared command requirements; the executor evaluates its current owner facts.
#[derive(Clone, Copy, Debug, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Requirement {
    WindowInput,
    Document,
    Outline,
    Links,
    /// The buffer shows a whole file as written (no includes or
    /// projection), so its source bytes are the file's.
    WholeFile,
    /// A whole local file of the current revision that the file writer may
    /// replace.
    FileEdit,
    Reload,
    ModeUpdate,
    Editor,
    FileInfo,
    MultipleWindows,
    CanSplit,
    Narrowed,
    TreeVisible,
}

/// A registered command's capability declaration and invocation policy.
#[derive(Clone, Debug, serde::Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct InteractiveSpec {
    pub requires: Vec<Requirement>,
    pub standalone_pick: bool,
    /// Shift-translated invocation starts or extends a temporary region.
    pub shift_select: bool,
}

impl Default for InteractiveSpec {
    fn default() -> Self {
        Self {
            requires: vec![Requirement::WindowInput],
            standalone_pick: false,
            shift_select: false,
        }
    }
}

/// A qualified name split at its last `/`: the segments of the namespace
/// and the local part (`<mode>-<cmd>` or `<cmd>`), as a key binding in a
/// user's config would write it.
pub fn split_qualified(text: &str) -> Option<(Vec<&str>, &str)> {
    let (path, local) = text.rsplit_once(Namespace::SEPARATOR)?;
    let segments: Vec<_> = path.split(Namespace::SEPARATOR).collect();
    (!local.is_empty() && segments.iter().all(|segment| !segment.is_empty()))
        .then_some((segments, local))
}

/// A command named as data, as a mode's keys bind it: its qualified name
/// and the numeric argument the key passes (`f 3` runs
/// `core/outline-show-levels` with 3). The viewer's keymap resolves it to
/// the command through the same name index as `M-x` when the mode
/// registers; a name it does not know is a registration error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandRef {
    pub name: Name,
    pub argument: Option<u8>,
}

impl CommandRef {
    pub const fn new(name: Name) -> Self {
        Self {
            name,
            argument: None,
        }
    }

    /// The same command with the numeric argument a key passes it.
    pub const fn with_argument(self, argument: u8) -> Self {
        Self {
            argument: Some(argument),
            ..self
        }
    }
}

/// A key sequence in Emacs notation and the command it runs.
pub type KeyBinding = (&'static str, CommandRef);
