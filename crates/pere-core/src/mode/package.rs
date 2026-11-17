//! Mode packages: what one mode family contributes to the loader, as
//! static data the [`super::Catalog`] walks in place.
//!
//! A package declares its major modes, its file type rules split by tier,
//! the remaps it makes (Emacs's `major-mode-remap-alist`), its interpreter,
//! content signature, MIME type and alias tables, the global keys that enter
//! its modes, its faces, and the roles it fills (the fallback mode, the launcher, the
//! directory icon and the inspection buffer). The application passes the catalog an ordered list
//! of packages; no package code runs while a mode is selected.

use super::{MajorMode, MinorMode};
use crate::command_name::KeyBinding;
use crate::faces::{NO_FACES, PackageFaces};
use crate::rules::Pattern;

/// The kinds of file type rule, in the fixed order the loader tries them,
/// like the order of entries Emacs's `auto-mode-alist` keeps by kind. The
/// retry with a backup or version suffix stripped runs between
/// [`Tier::Extension`] and [`Tier::Late`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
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
    pub const EARLY: [Self; 5] = [
        Self::Virtual,
        Self::Name,
        Self::NameGlob,
        Self::PathGlob,
        Self::Extension,
    ];

    /// Whether a rule of this kind belongs in this tier.
    #[cfg(any(test, feature = "test-support"))]
    pub fn admits(self, pattern: &Pattern<'_>) -> bool {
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
pub type Rule = (Pattern<'static>, &'static MajorMode);

/// A package's file type rules, one slice per tier, each in the order the
/// loader tries it.
#[derive(Clone, Copy)]
pub struct Rules {
    pub virtual_paths: &'static [Rule],
    pub names: &'static [Rule],
    pub name_globs: &'static [Rule],
    pub path_globs: &'static [Rule],
    pub extensions: &'static [Rule],
    pub late_globs: &'static [Rule],
}

impl Rules {
    pub const NONE: Self = Self {
        virtual_paths: &[],
        names: &[],
        name_globs: &[],
        path_globs: &[],
        extensions: &[],
        late_globs: &[],
    };

    pub fn tier(&self, tier: Tier) -> &'static [Rule] {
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
    #[cfg(any(test, feature = "test-support"))]
    pub fn all(&self) -> impl Iterator<Item = (Tier, &'static Rule)> + '_ {
        Tier::EARLY
            .into_iter()
            .chain([Tier::Late])
            .flat_map(|tier| self.tier(tier).iter().map(move |rule| (tier, rule)))
    }
}

/// An interpreter a shebang names, as Emacs's `interpreter-mode-alist`.
#[derive(Clone, Copy)]
pub struct Interpreter {
    pub name: &'static str,
    /// Also matches the name followed by a version, such as `python3.12`.
    pub versioned: bool,
    pub mode: &'static MajorMode,
}

impl Interpreter {
    /// An interpreter named exactly, with no version.
    pub const fn exact(name: &'static str, mode: &'static MajorMode) -> Self {
        Self {
            name,
            versioned: false,
            mode,
        }
    }

    pub fn matches(&self, command: &str) -> bool {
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
pub struct Magic {
    pub prefixes: &'static [&'static str],
    /// Applies only when the file name's mode permits weak content
    /// detection ([`MajorMode::weak_content_detection`]).
    pub weak: bool,
    pub mode: &'static MajorMode,
}

/// What a fallback content signature tests.
#[derive(Clone, Copy)]
pub enum Signature {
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
pub struct FallbackSignature {
    pub after: &'static MajorMode,
    pub signature: Signature,
    pub mode: &'static MajorMode,
}

/// The modes a package supplies for roles the loader's callers ask for.
#[derive(Clone, Copy)]
pub struct Roles {
    /// The mode a path no rule matches gets, and the inert placeholder.
    pub fallback: Option<&'static MajorMode>,
    /// The mode of a launch without an initial file.
    pub launcher: Option<&'static MajorMode>,
    /// The mode whose icon a directory shows in a listing.
    pub directory: Option<&'static MajorMode>,
    /// The mode generated inspection content opens in.
    pub inspection: Option<&'static MajorMode>,
}

impl Roles {
    pub const NONE: Self = Self {
        fallback: None,
        launcher: None,
        directory: None,
        inspection: None,
    };
}

/// One of the [`Roles`] a catalog's callers ask for.
#[derive(Clone, Copy, Debug)]
pub enum Role {
    Fallback,
    Launcher,
    Directory,
    Inspection,
}

impl Role {
    const fn of(self, roles: &Roles) -> Option<&'static MajorMode> {
        match self {
            Self::Fallback => roles.fallback,
            Self::Launcher => roles.launcher,
            Self::Directory => roles.directory,
            Self::Inspection => roles.inspection,
        }
    }

    const ALL: [Self; 4] = [
        Self::Fallback,
        Self::Launcher,
        Self::Directory,
        Self::Inspection,
    ];

    /// The mode the last of `packages` claiming the role supplies, as a
    /// later package wins within a rule tier.
    const fn claimed_in(self, packages: &[&ModePackage]) -> Option<&'static MajorMode> {
        let mut index = packages.len();
        while index > 0 {
            index -= 1;
            if let Some(mode) = self.of(&packages[index].roles) {
                return Some(mode);
            }
        }
        None
    }

    /// The first role no package of `packages` claims, if any; a constant
    /// assertion over the application's list makes it a build failure.
    pub const fn unclaimed(packages: &[&ModePackage]) -> Option<Self> {
        let mut index = 0;
        while index < Self::ALL.len() {
            if Self::ALL[index].claimed_in(packages).is_none() {
                return Some(Self::ALL[index]);
            }
            index += 1;
        }
        None
    }

    /// [`Self::claimed_in`] for a package list that must claim the role:
    /// one that does not is refused, at compile time for a constant
    /// catalog, when the catalog is built otherwise.
    pub const fn claimant(self, packages: &[&ModePackage]) -> &'static MajorMode {
        if let Some(mode) = self.claimed_in(packages) {
            return mode;
        }
        match self {
            Self::Fallback => panic!("no mode package claims the fallback role"),
            Self::Launcher => panic!("no mode package claims the launcher role"),
            Self::Directory => panic!("no mode package claims the directory role"),
            Self::Inspection => panic!("no mode package claims the inspection role"),
        }
    }
}

/// One mode family's contribution to the loader. Public so the `pere`
/// binary can list the application's packages; its fields stay private to
/// the library.
pub struct ModePackage {
    /// The package's name, for diagnostics and the global keys' label.
    pub name: &'static str,
    pub modes: &'static [&'static MajorMode],
    /// The minor modes the package defines, which windows switch on and
    /// off over any major mode.
    pub minor_modes: &'static [&'static MinorMode],
    pub rules: Rules,
    /// Modes this package replaces with its own, wherever any rule, detection
    /// or type name selects them, as Emacs's `major-mode-remap-alist`. A
    /// package that wants another package's files declares a remap instead
    /// of claiming the same pattern.
    pub remaps: &'static [(&'static MajorMode, &'static MajorMode)],
    pub interpreters: &'static [Interpreter],
    /// Other names a mode cookie or Local Variables line may use for a mode.
    pub aliases: &'static [(&'static str, &'static MajorMode)],
    pub magic: &'static [Magic],
    pub signatures: &'static [FallbackSignature],
    pub mime_types: &'static [(&'static str, &'static MajorMode)],
    /// Global keys that enter the package's modes.
    pub global_bindings: &'static [KeyBinding],
    /// Commands with native bodies the package defines; its modes name
    /// them in their commands and bind them by name.
    pub commands: &'static [crate::command_effect::NativeCommand],
    pub roles: Roles,
    /// The extensions, matched ignoring case, of files this package's file
    /// types cover that a directory listing hides because the viewer cannot
    /// show them (images, archives, objects). Every other file is listed.
    pub hidden_extensions: &'static [&'static str],
    /// The faces the package declares, such as its modes' icon and listing
    /// faces. A theme composed with the catalog places them after the core
    /// faces, in package order ([`crate::faces::FaceLayout`]).
    pub faces: &'static PackageFaces,
}

impl ModePackage {
    /// A package that contributes nothing, for `..` in package statics.
    pub const EMPTY: Self = Self {
        name: "",
        modes: &[],
        minor_modes: &[],
        rules: Rules::NONE,
        remaps: &[],
        interpreters: &[],
        aliases: &[],
        magic: &[],
        signatures: &[],
        mime_types: &[],
        global_bindings: &[],
        commands: &[],
        roles: Roles::NONE,
        hidden_extensions: &[],
        faces: &NO_FACES,
    };
}

/// A pattern two native packages both claim, in any tiers.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, PartialEq, Eq)]
pub struct Overlap {
    pub pattern: String,
    pub first: &'static str,
    pub second: &'static str,
}

/// The comparable text of a claim: the rule kind and its text, whatever
/// tier holds it, so one pattern has one owner across tiers; extensions in
/// lower case since they match ignoring case.
#[cfg(any(test, feature = "test-support"))]
fn claim_key(pattern: &Pattern<'_>) -> String {
    match pattern {
        Pattern::Path(text) => format!("path {text}"),
        Pattern::Commit => "commit".to_owned(),
        Pattern::Name(text) => format!("name {text}"),
        Pattern::Extension(text) => format!("extension {}", text.to_ascii_lowercase()),
        Pattern::NameGlob(text) => format!("name-glob {text}"),
        Pattern::PathGlob(text) => format!("path-glob {text}"),
    }
}

/// Patterns, interpreters, MIME types and aliases that two native packages
/// both claim. Each has one owner; a package that wants another's files
/// declares a remap instead.
#[cfg(any(test, feature = "test-support"))]
pub fn overlaps(packages: &[&'static ModePackage]) -> Vec<Overlap> {
    let mut owners: Vec<(String, &'static str)> = Vec::new();
    let mut found = Vec::new();
    for package in packages {
        let claims = package
            .rules
            .all()
            .map(|(_, (pattern, _))| claim_key(pattern))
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
