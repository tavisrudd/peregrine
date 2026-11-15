//! Mode packages: what one mode family contributes to the loader, as
//! static data the [`super::Catalog`] walks in place.
//!
//! A package declares its major modes, its file type rules split by tier,
//! the remaps it makes (Emacs's `major-mode-remap-alist`), its interpreter,
//! content signature, MIME type and alias tables, the global keys that enter
//! its modes, and the roles it fills (the fallback mode, the launcher and
//! the directory icon). The application passes the catalog an ordered list
//! of packages; no package code runs while a mode is selected.

use super::{KeyBinding, MajorMode, Pattern};

/// The kinds of file type rule, in the fixed order the loader tries them,
/// like the order of entries Emacs's `auto-mode-alist` keeps by kind. The
/// retry with a backup or version suffix stripped runs between
/// [`Tier::Extension`] and [`Tier::Late`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tier {
    /// Virtual buffer paths and the commit path.
    Virtual,
    /// Exact file names.
    Name,
    /// File name globs.
    NameGlob,
    /// Whole-path globs, for system files.
    PathGlob,
    /// Extensions, and case-sensitive suffix globs such as `*.pm`.
    Extension,
    /// Generic globs tried only after the suffix retry (`conf.*`, `*.1`).
    Late,
}

impl Tier {
    /// The tiers tried before the suffix retry, in order.
    pub(crate) const EARLY: [Self; 5] = [
        Self::Virtual,
        Self::Name,
        Self::NameGlob,
        Self::PathGlob,
        Self::Extension,
    ];

    /// Whether a rule of this kind belongs in this tier.
    #[cfg(test)]
    pub(crate) fn admits(self, pattern: &Pattern<'_>) -> bool {
        match (self, pattern) {
            (Self::Virtual, Pattern::Path(_) | Pattern::Commit)
            | (Self::Name, Pattern::Name(_))
            | (Self::NameGlob | Self::Late, Pattern::NameGlob(_))
            | (Self::PathGlob, Pattern::PathGlob(_))
            | (Self::Extension, Pattern::Extension(_)) => true,
            (Self::Extension, Pattern::NameGlob(glob)) => glob
                .strip_prefix("*.")
                .is_some_and(|suffix| !suffix.contains('*')),
            _ => false,
        }
    }
}

/// A file type rule and the mode it selects.
pub(crate) type Rule = (Pattern<'static>, &'static MajorMode);

/// A package's file type rules, one slice per tier, each in the order the
/// loader tries it.
#[derive(Clone, Copy)]
pub(crate) struct Rules {
    pub(crate) virtual_paths: &'static [Rule],
    pub(crate) names: &'static [Rule],
    pub(crate) name_globs: &'static [Rule],
    pub(crate) path_globs: &'static [Rule],
    pub(crate) extensions: &'static [Rule],
    pub(crate) late_globs: &'static [Rule],
}

impl Rules {
    pub(crate) const NONE: Self = Self {
        virtual_paths: &[],
        names: &[],
        name_globs: &[],
        path_globs: &[],
        extensions: &[],
        late_globs: &[],
    };

    pub(crate) fn tier(&self, tier: Tier) -> &'static [Rule] {
        match tier {
            Tier::Virtual => self.virtual_paths,
            Tier::Name => self.names,
            Tier::NameGlob => self.name_globs,
            Tier::PathGlob => self.path_globs,
            Tier::Extension => self.extensions,
            Tier::Late => self.late_globs,
        }
    }

    /// Every rule with its tier, in tier order.
    #[cfg(test)]
    pub(crate) fn all(&self) -> impl Iterator<Item = (Tier, &'static Rule)> + '_ {
        Tier::EARLY
            .into_iter()
            .chain([Tier::Late])
            .flat_map(|tier| self.tier(tier).iter().map(move |rule| (tier, rule)))
    }
}

/// An interpreter a shebang names, as Emacs's `interpreter-mode-alist`.
#[derive(Clone, Copy)]
pub(crate) struct Interpreter {
    pub(crate) name: &'static str,
    /// Also matches the name followed by a version, such as `python3.12`.
    pub(crate) versioned: bool,
    pub(crate) mode: &'static MajorMode,
}

impl Interpreter {
    pub(crate) fn matches(&self, command: &str) -> bool {
        match command.strip_prefix(self.name) {
            Some(version) if self.versioned => version
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'.' | b'-')),
            Some(rest) => rest.is_empty(),
            None => false,
        }
    }
}

/// A text start that selects a mode before the file name's mode does, as
/// Emacs's `magic-mode-alist`.
#[derive(Clone, Copy)]
pub(crate) struct Magic {
    pub(crate) prefixes: &'static [&'static str],
    /// Applies only when the file name's mode permits weak content
    /// detection ([`MajorMode::weak_content_detection`]).
    pub(crate) weak: bool,
    pub(crate) mode: &'static MajorMode,
}

/// What a fallback content signature tests.
#[derive(Clone, Copy)]
pub(crate) enum Signature {
    /// The bytes start with this.
    Prefix(&'static [u8]),
    /// A RIFF container of WebP data.
    Webp,
    /// An HTML document start.
    HtmlStart,
    /// An XML declaration.
    XmlDeclaration,
    /// An XML declaration that does not start an HTML document.
    XmlNotHtml,
}

/// A content signature tried after every other detection, as Emacs's
/// `magic-fallback-mode-alist`: it refines the mode the file name gave
/// (`after`), usually the fallback mode.
#[derive(Clone, Copy)]
pub(crate) struct FallbackSignature {
    pub(crate) after: &'static MajorMode,
    pub(crate) signature: Signature,
    pub(crate) mode: &'static MajorMode,
}

/// The modes a package supplies for roles the loader's callers ask for.
#[derive(Clone, Copy)]
pub(crate) struct Roles {
    /// The mode a path no rule matches gets, and the inert placeholder.
    pub(crate) fallback: Option<&'static MajorMode>,
    /// The mode of a launch without an initial file.
    pub(crate) launcher: Option<&'static MajorMode>,
    /// The mode whose icon a directory shows in a listing.
    pub(crate) directory: Option<&'static MajorMode>,
}

impl Roles {
    pub(crate) const NONE: Self = Self {
        fallback: None,
        launcher: None,
        directory: None,
    };
}

/// One mode family's contribution to the loader.
pub(crate) struct ModePackage {
    /// The package's name, for diagnostics and the global keys' label.
    pub(crate) name: &'static str,
    pub(crate) modes: &'static [&'static MajorMode],
    pub(crate) rules: Rules,
    /// Modes this package replaces with its own, wherever any rule, detection
    /// or type name selects them, as Emacs's `major-mode-remap-alist`. A
    /// package that wants another package's files declares a remap instead
    /// of claiming the same pattern.
    pub(crate) remaps: &'static [(&'static MajorMode, &'static MajorMode)],
    pub(crate) interpreters: &'static [Interpreter],
    /// Other names a mode cookie or Local Variables line may use for a mode.
    pub(crate) aliases: &'static [(&'static str, &'static MajorMode)],
    pub(crate) magic: &'static [Magic],
    pub(crate) signatures: &'static [FallbackSignature],
    pub(crate) mime_types: &'static [(&'static str, &'static MajorMode)],
    /// Global keys that enter the package's modes.
    pub(crate) global_bindings: &'static [KeyBinding],
    pub(crate) roles: Roles,
}

impl ModePackage {
    /// A package that contributes nothing, for `..` in package statics.
    pub(crate) const EMPTY: Self = Self {
        name: "",
        modes: &[],
        rules: Rules::NONE,
        remaps: &[],
        interpreters: &[],
        aliases: &[],
        magic: &[],
        signatures: &[],
        mime_types: &[],
        global_bindings: &[],
        roles: Roles::NONE,
    };
}

/// How many modes `packages` declare, for [`flatten_modes`].
pub(crate) const fn mode_count(packages: &[&ModePackage]) -> usize {
    let (mut count, mut index) = (0, 0);
    while index < packages.len() {
        count += packages[index].modes.len();
        index += 1;
    }
    count
}

/// Every mode `packages` declare, in list order, built at compile time so
/// the flat mode list costs nothing at startup.
pub(crate) const fn flatten_modes<const N: usize>(
    packages: &[&ModePackage],
) -> [&'static MajorMode; N] {
    let mut out = [packages[0].modes[0]; N];
    let (mut index, mut at) = (0, 0);
    while index < packages.len() {
        let modes = packages[index].modes;
        let mut inner = 0;
        while inner < modes.len() {
            out[at] = modes[inner];
            at += 1;
            inner += 1;
        }
        index += 1;
    }
    out
}

/// A pattern two native packages both claim, in the same tier.
#[cfg(test)]
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Overlap {
    pub(crate) pattern: String,
    pub(crate) first: &'static str,
    pub(crate) second: &'static str,
}

/// The comparable text of a claim: the tier, the rule kind and its text,
/// extensions in lower case since they match ignoring case.
#[cfg(test)]
fn claim_key(tier: Tier, pattern: &Pattern<'_>) -> String {
    match pattern {
        Pattern::Path(text) => format!("{tier:?} path {text}"),
        Pattern::Commit => format!("{tier:?} commit"),
        Pattern::Name(text) => format!("{tier:?} name {text}"),
        Pattern::Extension(text) => format!("{tier:?} extension {}", text.to_ascii_lowercase()),
        Pattern::NameGlob(text) => format!("{tier:?} name-glob {text}"),
        Pattern::PathGlob(text) => format!("{tier:?} path-glob {text}"),
    }
}

/// Patterns, interpreters, MIME types and aliases that two native packages
/// both claim. Each has one owner; a package that wants another's files
/// declares a remap instead.
#[cfg(test)]
pub(crate) fn overlaps(packages: &[&'static ModePackage]) -> Vec<Overlap> {
    let mut owners: Vec<(String, &'static str)> = Vec::new();
    let mut found = Vec::new();
    for package in packages {
        let claims = package
            .rules
            .all()
            .map(|(tier, (pattern, _))| claim_key(tier, pattern))
            .chain(
                package
                    .interpreters
                    .iter()
                    .map(|interpreter| format!("interpreter {}", interpreter.name)),
            )
            .chain(
                package
                    .mime_types
                    .iter()
                    .map(|(mime, _)| format!("mime {}", mime.to_ascii_lowercase())),
            )
            .chain(
                package
                    .aliases
                    .iter()
                    .map(|(alias, _)| format!("alias {alias}")),
            );
        let mut own: Vec<String> = Vec::new();
        for claim in claims {
            if let Some((_, first)) = owners.iter().find(|(known, _)| *known == claim) {
                found.push(Overlap {
                    pattern: claim.clone(),
                    first,
                    second: package.name,
                });
            }
            own.push(claim);
        }
        owners.extend(own.into_iter().map(|claim| (claim, package.name)));
    }
    found
}
