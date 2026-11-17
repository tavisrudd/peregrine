//! The mode loader: a catalog of mode packages and the modes and rules
//! registered at run time, which answers every question that turns a path,
//! content or a type name into a mode.

use super::detection;
use super::package::{self, Role};
use super::{Icon, MajorMode, MinorMode, ModePackage};
use crate::command_name::{KeyBinding, NameDisplay};
use crate::rules::{PathMatch, Pattern, glob_literal, without_version_suffix};
use std::path::{Path, PathBuf};

/// Immutable after registration; the mode owner supplies every loader query.
/// It holds the application's ordered package list and the modes and rules
/// extensions register at run time. The `pere` binary builds the
/// application's catalog from its package list and passes it to
/// `peregrine::run`, which hands it down; the library builds none of its own.
#[derive(Clone)]
pub struct Catalog {
    packages: &'static [&'static ModePackage],
    roles: Claimed,
    modes: Vec<&'static MajorMode>,
    rules: Vec<(Pattern<'static>, &'static MajorMode)>,
}

/// The mode each role's last claiming package supplies, resolved once when
/// the catalog is built.
#[derive(Clone, Copy)]
struct Claimed {
    fallback: &'static MajorMode,
    launcher: &'static MajorMode,
    directory: &'static MajorMode,
    inspection: &'static MajorMode,
}

impl Catalog {
    /// Whether some package of `packages` claims each role the catalog's
    /// callers ask for.
    pub const fn claims_every_role(packages: &[&ModePackage]) -> bool {
        Role::unclaimed(packages).is_none()
    }

    /// A catalog of `packages`, in load order, with no extension modes.
    /// Every role must be claimed by one of them. Sessions copy it and add
    /// their extension modes.
    pub const fn new(packages: &'static [&'static ModePackage]) -> Self {
        Self {
            packages,
            roles: Claimed {
                fallback: Role::Fallback.claimant(packages),
                launcher: Role::Launcher.claimant(packages),
                directory: Role::Directory.claimant(packages),
                inspection: Role::Inspection.claimant(packages),
            },
            modes: Vec::new(),
            rules: Vec::new(),
        }
    }

    /// The packages, last first, as rule tiers try them.
    pub(super) fn packages_newest_first(
        &self,
    ) -> impl Iterator<Item = &'static ModePackage> + Clone {
        self.packages.iter().rev().copied()
    }

    /// The mode a path no rule matches gets, and the mode of an inert
    /// placeholder buffer while a real one is prepared.
    pub fn fallback(&self) -> &'static MajorMode {
        self.roles.fallback
    }

    /// The entry mode of a launch without an initial file.
    pub fn launcher(&self) -> &'static MajorMode {
        self.roles.launcher
    }

    /// The mode generated inspection content opens in.
    pub fn inspection(&self) -> &'static MajorMode {
        self.roles.inspection
    }

    /// The global keys that enter a mode, with the name of the package
    /// that binds each group, in package order: each binds the command
    /// named as the mode is.
    pub fn global_bindings(
        &self,
    ) -> impl Iterator<Item = (&'static str, &'static [KeyBinding])> + '_ {
        self.packages
            .iter()
            .map(|package| (package.name, package.global_bindings))
    }

    /// The commands with native bodies the packages define, in package
    /// order.
    pub fn native_commands(
        &self,
    ) -> impl Iterator<Item = &'static crate::command_effect::NativeCommand> + '_ {
        self.packages
            .iter()
            .flat_map(|package| package.commands.iter())
    }

    /// The modes `M-x` offers as commands, each setting the buffer's mode.
    pub fn mode_commands(&self) -> impl Iterator<Item = &'static MajorMode> + '_ {
        self.modes().filter(|mode| mode.doc.is_some())
    }

    /// The mode whose qualified name is `name`.
    pub fn mode_named(&self, name: &str) -> Option<&'static MajorMode> {
        self.modes()
            .find(|mode| mode.name.render(NameDisplay::Qualified) == name)
    }

    /// Each package's faces, in package order.
    pub fn package_faces(&self) -> impl Iterator<Item = &'static crate::faces::PackageFaces> + '_ {
        self.packages.iter().map(|package| package.faces)
    }

    /// The extensions a directory listing hides, from every package.
    pub fn hidden_extensions(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.packages
            .iter()
            .flat_map(|package| package.hidden_extensions.iter().copied())
    }

    pub fn listing_icon(&self, path: &Path, directory: bool) -> Icon {
        let icon = if directory {
            self.roles.directory.icon()
        } else {
            self.mode_for(path).icon()
        };
        icon.in_listing()
    }

    pub fn modes(&self) -> impl Iterator<Item = &'static MajorMode> + Clone + '_ {
        self.packages
            .iter()
            .flat_map(|package| package.modes.iter().copied())
            .chain(self.modes.iter().copied())
    }

    /// The packages' minor modes, in package order.
    pub fn minor_modes(&self) -> impl Iterator<Item = &'static MinorMode> + '_ {
        self.packages
            .iter()
            .flat_map(|package| package.minor_modes.iter().copied())
    }

    pub fn contains(&self, mode: &'static MajorMode) -> bool {
        self.modes().any(|known| known == mode)
    }

    /// The registry validates names and parent ownership before publishing.
    pub fn install(
        &mut self,
        mode: &'static MajorMode,
        rules: &[Pattern<'_>],
        names: &mut crate::command_name::Interner,
    ) {
        self.modes.push(mode);
        self.rules.extend(rules.iter().map(|rule| {
            (
                match rule {
                    Pattern::Path(text) => Pattern::Path(names.text(text)),
                    Pattern::Name(text) => Pattern::Name(names.text(text)),
                    Pattern::Extension(text) => Pattern::Extension(names.text(text)),
                    Pattern::Commit => Pattern::Commit,
                    Pattern::NameGlob(text) => Pattern::NameGlob(names.text(text)),
                    Pattern::PathGlob(text) => Pattern::PathGlob(names.text(text)),
                },
                mode,
            )
        }));
    }

    /// The native rules in the order the loader tries them: tier by tier,
    /// the last package first within a tier.
    pub fn native_rules(
        &self,
    ) -> impl Iterator<Item = &'static (Pattern<'static>, &'static MajorMode)> {
        let packages = self.packages_newest_first();
        package::Tier::EARLY
            .into_iter()
            .chain([package::Tier::Late])
            .flat_map(move |tier| {
                packages
                    .clone()
                    .flat_map(move |package| package.rules.tier(tier).iter())
            })
    }

    /// Every rule a discovery filter may name: registered rules newest
    /// first, then the native ones.
    fn all_rules(&self) -> impl Iterator<Item = &(Pattern<'static>, &'static MajorMode)> + '_ {
        self.rules
            .iter()
            .rev()
            .chain(self.native_rules().map(borrowed_rule))
    }

    /// Conservative discovery globs for files whose mode `accepts`: each
    /// extension, file-name and file-name glob rule naming an accepted
    /// mode. A name found only after stripping a backup suffix is not
    /// searched. A glob only
    /// narrows a search; callers keep a found file only when
    /// [`Self::mode_for`] selects an accepted mode for it, so a rule another
    /// one overrides cannot admit the wrong file type. Whole-path rules name
    /// virtual buffers or system files and get no glob.
    /// A file-name rule whose extension already has a glob adds none.
    pub fn discovery_globs(&self, accepts: impl Fn(&'static MajorMode) -> bool) -> Vec<String> {
        // A rule counts for the mode it selects after remaps.
        let accepted = || {
            self.all_rules()
                .filter(|(_, mode)| accepts(self.remapped(mode)))
        };
        let mut extensions: Vec<&str> = Vec::new();
        for (pattern, _) in accepted() {
            if let Pattern::Extension(extension) = pattern
                && !extensions.contains(extension)
            {
                extensions.push(extension);
            }
        }
        // Extension and name rule text matches literally; only the `*` of
        // `*.EXT` and of a name glob is a wildcard.
        let mut globs: Vec<String> = extensions
            .iter()
            .map(|extension| format!("*.{}", glob_literal(extension)))
            .collect();
        for (pattern, _) in accepted() {
            if let Pattern::NameGlob(glob) = pattern
                && !globs.iter().any(|known| known == glob)
            {
                globs.push((*glob).to_owned());
            }
            if let Pattern::Name(name) = pattern {
                let covered = Path::new(name).extension().is_some_and(|extension| {
                    extensions
                        .iter()
                        .any(|known| extension.eq_ignore_ascii_case(known))
                });
                let glob = glob_literal(name);
                if !covered && !globs.contains(&glob) {
                    globs.push(glob);
                }
            }
        }
        globs
    }

    /// Globs for the files of `mode`'s search family, such as `*.rs`, for
    /// searches that stay within one file type; see [`Self::discovery_globs`].
    pub fn file_globs(&self, mode: &'static MajorMode) -> Vec<String> {
        self.discovery_globs(|rule| rule.xref_family() == mode.xref_family())
    }

    /// The mode this catalog selects for `path` when it is in `mode`'s search
    /// family: the final authority behind [`Self::file_globs`].
    pub fn in_search_family(
        &self,
        path: &Path,
        mode: &'static MajorMode,
    ) -> Option<&'static MajorMode> {
        let selected = self.mode_for(path);
        (selected.xref_family() == mode.xref_family()).then_some(selected)
    }

    /// The virtual path of the buffer standard input fills, in `directory`,
    /// which links and other relative paths resolve against. The file name
    /// carries the extension of a file type rule that selects `mode` after
    /// remaps, registered rules first, kept only when this catalog then selects `mode` for it, so the
    /// buffer gets that mode like any file's. The name is never a real
    /// file's, so reading a real file of the same directory is never
    /// answered from standard input.
    pub fn stdin_path(&self, directory: &Path, mode: &'static MajorMode) -> PathBuf {
        self.all_rules()
            .filter_map(|(pattern, rule_mode)| match pattern {
                Pattern::Extension(extension) if self.remapped(rule_mode) == mode => {
                    Some(directory.join(format!("{STDIN_NAME}.{extension}")))
                }
                _ => None,
            })
            .find(|path| self.mode_for(path) == mode)
            .unwrap_or_else(|| directory.join(STDIN_NAME))
    }

    /// The major mode a buffer visiting `path` starts in.
    pub fn mode_for(&self, path: &Path) -> &'static MajorMode {
        self.remapped(self.mode_by_name(path))
    }

    /// `mode` after the remaps the packages declare, as Emacs's
    /// `major-mode-remap-alist`: the last package's remap wins. Special and
    /// generated buffers keep their mode.
    pub fn remapped(&self, mode: &'static MajorMode) -> &'static MajorMode {
        if mode.is_session_buffer() {
            return mode;
        }
        self.packages_newest_first()
            .flat_map(|package| package.remaps.iter())
            .find(|(from, _)| *from == mode)
            .map_or(mode, |(_, to)| *to)
    }

    /// The mode the file type rules select for `path`, before remaps:
    /// extension rules newest first, except for a special buffer's path,
    /// then the native tiers. Allocation-free, and each rule is tried at most
    /// once (and once more for the name with a backup suffix stripped).
    pub(super) fn mode_by_name(&self, path: &Path) -> &'static MajorMode {
        self.mode_by_name_counted(path, &mut || {})
    }

    pub fn mode_by_name_counted(
        &self,
        path: &Path,
        visit: &mut impl FnMut(),
    ) -> &'static MajorMode {
        visit();
        let facts = PathMatch::new(path);
        let native = self.native_mode(path, &facts, visit);
        if native.is_session_buffer() {
            return native;
        }
        self.rules
            .iter()
            .rev()
            .find(|(pattern, _)| pattern.matches(&facts))
            .map_or(native, |(_, mode)| *mode)
    }

    /// The native tiers in their fixed order: the early tiers, the retry
    /// with a backup or version suffix stripped, the late globs, then the
    /// fallback role.
    fn native_mode(
        &self,
        path: &Path,
        facts: &PathMatch<'_>,
        visit: &mut impl FnMut(),
    ) -> &'static MajorMode {
        let in_tier = |tier: package::Tier| {
            self.packages_newest_first().find_map(|package| {
                package
                    .rules
                    .tier(tier)
                    .iter()
                    .find(|(pattern, _)| pattern.matches(facts))
                    .map(|(_, mode)| *mode)
            })
        };
        package::Tier::EARLY
            .into_iter()
            .find_map(in_tier)
            .or_else(|| {
                // Retry on a borrowed prefix of the path, so lookup never
                // allocates.
                let name = facts.name?.to_str()?;
                let text = path.to_str()?.strip_suffix(name)?;
                let mut stripped = without_version_suffix(name)?;
                while let Some(prefix) = without_version_suffix(stripped) {
                    stripped = prefix;
                }
                Some(self.mode_by_name_counted(
                    Path::new(&path.to_str()?[..text.len() + stripped.len()]),
                    visit,
                ))
            })
            .or_else(|| in_tier(package::Tier::Late))
            .unwrap_or_else(|| self.fallback())
    }

    pub fn mode_for_content(&self, path: &Path, content: &[u8]) -> &'static MajorMode {
        detection::mode_for_bytes(self, path, content)
    }

    /// The short names a document type can be given, each with its mode:
    /// every file extension a file type rule maps to a mode (`md`, `rs`,
    /// `py`), extension rules first, and the mode's own name without its
    /// namespace and `-mode` (`org`, `markdown`, `rust`, `emacs-lisp`). They
    /// come from the rules, so a mode the loader learns to open is named
    /// here with no second list.
    pub fn short_names(&self) -> impl Iterator<Item = (&'static str, &'static MajorMode)> + '_ {
        self.rules
            .iter()
            .rev()
            .chain(
                self.packages
                    .iter()
                    .flat_map(|package| package.rules.extensions),
            )
            .filter_map(|(pattern, mode)| match pattern {
                Pattern::Extension(extension) => Some((*extension, *mode)),
                _ => None,
            })
            .flat_map(|(extension, mode)| {
                let local = mode.name.local;
                let stem = local.strip_suffix("-mode").unwrap_or(local);
                [(stem, mode), (extension, mode)]
            })
    }

    /// The major mode a document type names: a MIME type (parameters such
    /// as `; charset=utf-8` and case are ignored) or a short name (see
    /// [`Self::short_names`]).
    pub fn mode_for_type(&self, name: &str) -> Result<&'static MajorMode, UnknownMime> {
        let essence = name.split(';').next().unwrap_or("").trim();
        self.packages
            .iter()
            .flat_map(|package| package.mime_types)
            .find(|(known, _)| known.eq_ignore_ascii_case(essence))
            .map(|(_, mode)| *mode)
            .or_else(|| {
                self.short_names()
                    .find(|(short, _)| short.eq_ignore_ascii_case(essence))
                    .map(|(_, mode)| mode)
            })
            .map(|mode| self.remapped(mode))
            .ok_or_else(|| self.unknown_type(name))
    }

    fn unknown_type(&self, name: &str) -> UnknownMime {
        let mut message = format!("unknown type {name:?}; MIME types: ");
        for (index, (mime, _)) in self
            .packages
            .iter()
            .flat_map(|package| package.mime_types)
            .enumerate()
        {
            if index > 0 {
                message.push_str(", ");
            }
            message.push_str(mime);
        }
        message.push_str("; short names: ");
        let mut seen: Vec<&str> = Vec::new();
        for (short, _) in self.short_names() {
            if !seen.contains(&short) {
                if !seen.is_empty() {
                    message.push_str(", ");
                }
                seen.push(short);
                message.push_str(short);
            }
        }
        UnknownMime(message)
    }
}

/// A native rule as a borrow of any lifetime, to chain after the
/// registered rules.
fn borrowed_rule<'a>(rule: &'static package::Rule) -> &'a package::Rule {
    rule
}

/// The display name of the buffer standard input fills.
pub const STDIN_NAME: &str = "*stdin*";

/// A document type name the loader has no mode for, with the names it
/// knows.
#[derive(Debug)]
pub struct UnknownMime(String);

impl std::fmt::Display for UnknownMime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UnknownMime {}
