//! Qualified name values and their explicit display policy.
//! Command enumeration and dispatch remain with the keymap.

/// A group of names above modes, like an Emacs package prefix: a path of
/// segments, root first, joined by `/` (`core`; a nested one would be
/// `ext/sub`). Every name is qualified by one, as data: the built-in
/// modes and commands are all in [`Namespace::CORE`], and whatever is not
/// built in, such as an extension's, names its own.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct Namespace(&'static [&'static str]);

impl Namespace {
    /// Every built-in mode and command.
    pub(crate) const CORE: Self = Self(&["core"]);
    /// Between the segments of a namespace, and between a namespace and a
    /// name.
    pub(crate) const SEPARATOR: char = '/';

    /// Borrow static name components without formatting a qualified name.
    pub(crate) const fn segments(self) -> &'static [&'static str] {
        self.0
    }

    /// A namespace from its path, root first.
    #[cfg(test)]
    pub(crate) const fn new(path: &'static [&'static str]) -> Self {
        Self(path)
    }
}

/// How a place that shows names writes them. Every stored, compared and
/// bound name is fully qualified; this is only the display, and every
/// place that shows a name chooses one, with no default.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NameDisplay {
    /// `core/next-line`.
    Qualified,
    /// `next-line`: leaves out the leading `core` segment of the
    /// namespace and nothing else (`M-x` shows names this way for now).
    DropCore,
}

impl NameDisplay {
    /// The one function that writes a name: the namespace's segments, then
    /// `local`, joined by `/`.
    pub(crate) fn render(self, namespace: Namespace, local: &str) -> String {
        self.render_path(namespace.0, local)
    }

    /// The same rendering before a registration's namespace is interned.
    pub(crate) fn render_path(self, path: &[&str], local: &str) -> String {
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
pub(crate) struct Interner {
    texts: std::collections::HashSet<&'static str>,
    paths: std::collections::HashSet<&'static [&'static str]>,
}

impl Interner {
    pub(crate) fn text(&mut self, text: &str) -> &'static str {
        if let Some(stored) = self.texts.get(text) {
            return stored;
        }
        let stored = Box::leak(text.to_owned().into_boxed_str());
        self.texts.insert(stored);
        stored
    }

    pub(crate) fn validate_namespace(path: &[&str]) -> Result<(), String> {
        if path.is_empty() || path[0] == "core" {
            return Err("an extension needs its own non-core namespace".into());
        }
        for segment in path {
            Self::validate_local(segment)?;
        }
        Ok(())
    }

    pub(crate) fn validate_local(text: &str) -> Result<(), String> {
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
    pub(crate) fn namespace(&mut self, path: &[&str]) -> Namespace {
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
pub(crate) struct Name {
    pub(crate) namespace: Namespace,
    pub(crate) local: &'static str,
}

impl Name {
    pub(crate) const fn new(namespace: Namespace, local: &'static str) -> Self {
        Self { namespace, local }
    }

    /// A name in the `core` namespace.
    pub(crate) const fn core(local: &'static str) -> Self {
        Self::new(Namespace::CORE, local)
    }

    pub(crate) fn render(self, display: NameDisplay) -> String {
        display.render(self.namespace, self.local)
    }
}

/// Declared command requirements; the executor evaluates its current owner facts.
#[derive(Clone, Copy, Debug, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Requirement {
    WindowInput,
    Document,
    Outline,
    Links,
    SurveyWrite,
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
pub(crate) struct InteractiveSpec {
    pub requires: Vec<Requirement>,
    pub standalone_pick: bool,
}

impl Default for InteractiveSpec {
    fn default() -> Self {
        Self {
            requires: vec![Requirement::WindowInput],
            standalone_pick: false,
        }
    }
}

/// A qualified name split at its last `/`: the segments of the namespace
/// and the local part (`<mode>-<cmd>` or `<cmd>`), as a key binding in a
/// user's config would write it.
#[cfg(any(feature = "ext", test))]
pub(crate) fn split_qualified(text: &str) -> Option<(Vec<&str>, &str)> {
    let (path, local) = text.rsplit_once(Namespace::SEPARATOR)?;
    let segments: Vec<_> = path.split(Namespace::SEPARATOR).collect();
    (!local.is_empty() && segments.iter().all(|segment| !segment.is_empty()))
        .then_some((segments, local))
}
