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

    /// The path without its leading `core` segment: what a place that
    /// drops `core/` shows. Only `core` is dropped, only at the root:
    /// `core/org` becomes `org`, and `ext/core` stays.
    fn without_core(self) -> &'static [&'static str] {
        match self.0.split_first() {
            Some((&"core", rest)) => rest,
            _ => self.0,
        }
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
        let path = match self {
            Self::Qualified => namespace.0,
            Self::DropCore => namespace.without_core(),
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
