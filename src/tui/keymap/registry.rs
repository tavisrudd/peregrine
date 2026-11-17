//! Who registers each named command: the global registry, a major mode or
//! a minor mode. Built-in registrars own static slices; the session snapshot
//! adds registered command records. A major mode names its commands and the
//! commands its keys run as data in its descriptor (`commands` and `keys`);
//! the registry resolves those names through its qualified-name index, the
//! one `M-x` and recorded commands use, when the mode registers, and an
//! unknown name refuses the registration. A window's
//! registered commands are its active minor modes', then its major mode's
//! lineage innermost first, then [`GLOBAL`]; `M-x` and `*help*` read them
//! through [`CommandStack`]. Registration only says whether a command
//! belongs to the window's modes; whether it can run now is
//! [`Command::available`]'s question, asked separately. The bodies some
//! commands run in place of the executor's shared match are selected by [`route`],
//! independent of registration.

use super::super::commands::{self as routes, Executed};
use super::super::frame_state::SessionRuntime;
use super::{Command, CommandContext, CommandName, KeyChord, Mode};
use crate::command_name::Name;
use crate::command_name::{CommandRef, KeyBinding};
use crate::command_name::{Interner, NameDisplay};
use pere_core::mode::{MajorMode, MinorMode};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::tui::entry_view::Retired;

#[cfg(feature = "ext")]
mod extension;

/// The session's command records and the index of their qualified names.
/// Binding trees borrow this same immutable snapshot; they do not own records.
pub(crate) struct Registry {
    names: Interner,
    pub(in crate::tui) modes: Arc<pere_core::mode::Catalog>,
    identity: Arc<()>,
    roots: HashSet<&'static str>,
    by_name: HashMap<String, Command>,
    commands: Vec<Command>,
    globals: Vec<Command>,
    /// Each major mode's resolved `commands`, by the mode's name; a mode
    /// that registers none has no entry.
    major: HashMap<Name, Vec<Command>>,
    /// Each minor mode's resolved `commands`, by the mode; a mode that
    /// registers none has no entry.
    minor: HashMap<Mode, Vec<Command>>,
    /// The minor modes packages and extensions registered, in order.
    minor_records: Vec<&'static MinorMode>,
    #[cfg(test)]
    retirement_probe: std::sync::Mutex<Option<RetirementProbe>>,
}

/// Prepared registration data, without any active or parked input state.
/// The expected snapshot is a publication token, not the stable session identity.
#[cfg(any(feature = "ext", test))]
pub(in crate::tui) struct Registration {
    prepared: Retired<PreparedRegistration>,
}

#[cfg(any(feature = "ext", test))]
struct PreparedRegistration {
    expected: Arc<Registry>,
    snapshot: BindingSnapshot,
}

pub(in crate::tui) struct BindingSnapshot {
    bindings: Arc<super::KeyBindings>,
    registry: Arc<Registry>,
}

impl BindingSnapshot {
    pub(in crate::tui) fn keymap(&self) -> super::Keymap {
        super::Keymap {
            bindings: self.bindings.clone(),
            registry: self.registry.clone(),
            bindings_generation: Default::default(),
            state: super::KeyState::default(),
            parked: Vec::new(),
            generation: 0,
            last_resolution: None,
            last_key_sequence: None,
        }
    }
}
impl super::Keymap {
    pub(in crate::tui) fn binding_snapshot(&self) -> Retired<BindingSnapshot> {
        Retired::new(BindingSnapshot {
            bindings: self.bindings.clone(),
            registry: self.registry.clone(),
        })
    }
}

/// The registry of the test fixture catalog, for tests that need a session.
#[cfg(test)]
impl Default for Registry {
    fn default() -> Self {
        Self::new(crate::test_fixtures::catalog())
    }
}

impl Registry {
    /// The built-in commands and the commands and keys of the modes of
    /// `modes`, the application's catalog.
    pub(in crate::tui) fn new(modes: Arc<pere_core::mode::Catalog>) -> Self {
        let commands: Vec<_> = builtin_commands()
            .chain(Command::KEYED.iter().copied())
            .chain(modes.mode_commands().map(Command::SetMajorMode))
            .collect();
        let by_name = commands
            .iter()
            .map(|command| (command.identity().render(NameDisplay::Qualified), *command))
            .collect();
        let mut registry = Self {
            names: Interner::default(),
            modes,
            identity: Arc::new(()),
            roots: HashSet::new(),
            by_name,
            commands,
            globals: Vec::new(),
            major: HashMap::new(),
            minor: HashMap::new(),
            minor_records: Vec::new(),
            #[cfg(test)]
            retirement_probe: Default::default(),
        };
        let modes = registry.modes.clone();
        // A package command's owner and a major mode's buffer-local mode
        // are installed, whether or not a package also lists the record,
        // before the commands that name them register.
        let owners = modes
            .minor_modes()
            .chain(
                modes
                    .modes()
                    .flat_map(|mode| mode.minor_modes.iter().copied()),
            )
            .chain(modes.native_commands().filter_map(|command| command.owner));
        for record in owners {
            if !registry.minor_records.contains(&record) {
                registry
                    .install_minor_mode(record)
                    .unwrap_or_else(|err| panic!("{err}"));
            }
        }
        registry.register_native_commands(&modes);
        for mode in modes.modes() {
            // A built-in mode naming an unknown command is a programming
            // error that every test constructing a registry reports.
            let mut rows = registry
                .mode_rows(&mode.name.render(NameDisplay::Qualified), mode.commands)
                .unwrap_or_else(|err| panic!("{err}"));
            // The toggles of the buffer-local modes it offers are its own
            // commands, after the ones it names.
            rows.extend(
                mode.minor_modes
                    .iter()
                    .filter(|record| record.doc.is_some())
                    .map(|record| Command::ToggleMinorMode(record)),
            );
            registry.install_rows(mode.name, rows);
        }
        // A built-in minor mode naming an unknown or a registered command is
        // a programming error that every test constructing a registry reports.
        for &mode in super::BUILTIN_MINOR_MODES {
            let rows = registry
                .mode_rows(
                    &mode.name().render(NameDisplay::Qualified),
                    mode.builtin_commands(),
                )
                .unwrap_or_else(|err| panic!("{err}"));
            assert!(
                !rows.iter().any(|row| matches!(row, Command::Registered(_))),
                "{mode:?} lists a registered command; its owner registers it"
            );
            if !rows.is_empty() {
                registry.minor.insert(mode, rows);
            }
        }
        registry
    }
}

impl Registry {
    /// Register the packages' native commands, each under the root of its own
    /// namespace (`core` for the built-in packages), through the same
    /// admission as an extension's commands, so the modes' command lists and
    /// keys can name them. A package root other than `core` is claimed, so no
    /// extension can take it afterwards.
    fn register_native_commands(&mut self, modes: &pere_core::mode::Catalog) {
        let mut roots: Vec<&'static str> = Vec::new();
        for command in modes.native_commands() {
            if !roots.contains(&command.namespace[0]) {
                roots.push(command.namespace[0]);
            }
        }
        for root in roots {
            let root = self.names.text(root);
            if root != "core" {
                self.roots.insert(root);
            }
            let owner = ExtensionNamespace {
                identity: self.identity.clone(),
                root,
                builtin: true,
            };
            let specs: Vec<_> = modes
                .native_commands()
                .filter(|command| command.namespace[0] == root)
                .map(|command| CommandSpec {
                    namespace: command.namespace,
                    local: command.local,
                    minor_mode: command.owner,
                    doc: command.doc,
                    interactive: InteractiveSpec {
                        requires: command.requires.to_vec(),
                        standalone_pick: false,
                    },
                    help_group: None,
                    body: CommandBody::Effects(command),
                    binding: None,
                })
                .collect();
            // A package defining an invalid command is a programming error
            // that every test constructing a registry reports.
            self.register_commands(&owner, &specs)
                .unwrap_or_else(|err| panic!("{err}"));
        }
    }
}

/// A registrar's authority over one unique top-level namespace in one session.
/// The first production issuer is C1115's manifest loader.
pub(in crate::tui) struct ExtensionNamespace {
    identity: Arc<()>,
    root: &'static str,
    /// A package's authority over its own root (`core` for the built-in
    /// packages): its commands belong to the modes that name them, not to
    /// every window.
    builtin: bool,
}

pub(in crate::tui) use crate::command_name::{InteractiveSpec, Requirement};

/// Whether `context` supports every requirement of `spec`.
pub(in crate::tui) fn interactive_available(
    spec: &InteractiveSpec,
    context: &CommandContext,
) -> bool {
    spec.requires
        .iter()
        .all(|requirement| context.supports(*requirement))
}

/// Opaque guest function identity. Execution/effects belong to C1113/C1115.
#[derive(Clone, Copy, Debug)]
pub(in crate::tui) struct GuestExport {
    pub component: u32,
    pub function: u32,
}

#[derive(Clone, Copy, Debug)]
#[allow(dead_code)] // Native/guest registrars first arrive on C1115.
pub(in crate::tui) enum CommandBody {
    Native(Route),
    GuestExport(GuestExport),
    /// A package's native command, whose body answers through the effect
    /// contract. Only a package (a built-in namespace authority) registers
    /// one.
    Effects(&'static pere_core::command_effect::NativeCommand),
}

/// Presentation metadata shared by commands in one help area.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::tui) struct HelpGroup<'a> {
    pub title: &'a str,
    pub intro: &'a str,
}

pub(crate) struct CommandDescriptor {
    session: Arc<()>,
    pub(in crate::tui) name: CommandName,
    pub(in crate::tui) doc: &'static str,
    pub(in crate::tui) interactive: InteractiveSpec,
    pub(in crate::tui) help_group: Option<HelpGroup<'static>>,
    pub(in crate::tui) body: CommandBody,
}

impl PartialEq for CommandDescriptor {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}
impl Eq for CommandDescriptor {}
impl std::fmt::Debug for CommandDescriptor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.name.render(NameDisplay::Qualified))
    }
}

/// A derived mode and its loader rules, registered before the snapshot is shared.
#[allow(dead_code)] // C1115 supplies manifest mode descriptors.
pub(in crate::tui) struct ModeSpec<'a> {
    pub namespace: &'a [&'a str],
    pub local: &'a str,
    pub descriptor: MajorMode,
    pub label: &'a str,
    pub doc: Option<&'a str>,
    pub rules: &'a [pere_core::rules::Pattern<'a>],
}

/// An extension's minor mode: its name, doc, keys (each naming one of its
/// commands by local name) and the commands it owns.
#[allow(dead_code)] // C1115 supplies manifest minor modes.
#[derive(Clone, Copy)]
pub(in crate::tui) struct MinorModeSpec<'a> {
    pub namespace: &'a [&'a str],
    pub local: &'a str,
    pub doc: Option<&'a str>,
    pub keys: &'a [(&'a str, &'a str)],
    pub commands: &'a [CommandSpec<'a>],
}

/// A registered minor mode, its commands and its keys, resolved.
pub(in crate::tui) type RegisteredMinorMode = (
    &'static MinorMode,
    Vec<Command>,
    Vec<(Vec<KeyChord>, Command)>,
);

/// A registered mode and its keys, parsed and resolved.
pub(in crate::tui) type RegisteredMode = (&'static MajorMode, Vec<(Vec<KeyChord>, Command)>);

/// One load-time record and optional global binding, validated as a batch.
pub(in crate::tui) struct CommandSpec<'a> {
    pub namespace: &'a [&'a str],
    pub local: &'a str,
    /// The minor mode the command belongs to, in the same namespace: the
    /// command is named `<ns>/<mode>-<local>` and runs only while the mode is on.
    pub minor_mode: Option<&'static MinorMode>,
    pub doc: &'a str,
    pub interactive: InteractiveSpec,
    pub help_group: Option<HelpGroup<'a>>,
    pub body: CommandBody,
    pub binding: Option<&'a str>,
}

/// Durable identity; numeric key arguments are data, never descriptor addresses.
#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::tui) struct RecordedCommand {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument: Option<u8>,
}
impl RecordedCommand {
    pub(in crate::tui) fn named(name: String) -> Self {
        Self {
            name,
            argument: None,
        }
    }
}

impl Registry {
    #[cfg(any(feature = "ext", test))]
    fn successor(&self) -> Self {
        Self {
            names: self.names.clone(),
            modes: Arc::new((*self.modes).clone()),
            identity: self.identity.clone(),
            roots: self.roots.clone(),
            by_name: self.by_name.clone(),
            commands: self.commands.clone(),
            globals: self.globals.clone(),
            major: self.major.clone(),
            minor: self.minor.clone(),
            minor_records: self.minor_records.clone(),
            #[cfg(test)]
            retirement_probe: Default::default(),
        }
    }
    #[allow(dead_code)] // C1115 consumes the complete session catalog.
    pub(in crate::tui) fn commands(&self) -> impl Iterator<Item = Command> + '_ {
        self.commands.iter().copied()
    }

    pub(in crate::tui) fn owns(&self, descriptor: &CommandDescriptor) -> bool {
        Arc::ptr_eq(&self.identity, &descriptor.session)
    }

    pub(in crate::tui) fn lookup(&self, qualified: &str) -> Option<Command> {
        self.by_name.get(qualified).copied()
    }

    /// The command a mode's descriptor names, through the same index as
    /// [`Registry::decode`].
    pub(in crate::tui) fn resolve(&self, command: CommandRef) -> Result<Command, String> {
        self.decode(&RecordedCommand {
            name: command.name.render(NameDisplay::Qualified),
            argument: command.argument,
        })
    }

    /// A mode's key bindings, parsed and resolved, or the first one whose
    /// keys or command name are invalid.
    /// `mode` is the mode's qualified name, for the error.
    pub(in crate::tui) fn resolve_keys(
        &self,
        mode: &str,
        keys: &[KeyBinding],
    ) -> Result<Vec<(Vec<KeyChord>, Command)>, String> {
        keys.iter()
            .map(|&(spec, command)| {
                let parsed = super::kbd(spec).map_err(|err| format!("{mode}: {err}"))?;
                if parsed.is_empty() {
                    return Err(format!("{mode}: empty mode binding"));
                }
                let command = self
                    .resolve(command)
                    .map_err(|err| format!("{mode} {spec}: {err}"))?;
                Ok((parsed, command))
            })
            .collect()
    }

    /// The commands a mode's descriptor registers, resolved; `mode` is the
    /// mode's qualified name, for the error.
    fn mode_rows(&self, mode: &str, commands: &[Name]) -> Result<Vec<Command>, String> {
        commands
            .iter()
            .map(|&name| {
                self.resolve(CommandRef::new(name))
                    .map_err(|err| format!("{mode}: {err}"))
            })
            .collect()
    }

    fn install_rows(&mut self, mode: Name, rows: Vec<Command>) {
        if !rows.is_empty() {
            self.major.insert(mode, rows);
        }
    }

    /// The command rows of `mode`, then of each mode it derives from.
    pub(in crate::tui) fn major_rows(
        &self,
        mode: &'static MajorMode,
    ) -> impl Iterator<Item = &[Command]> + '_ {
        mode.lineage_names()
            .filter_map(|name| self.major.get(&name).map(Vec::as_slice))
    }

    /// Install a package's or an extension's minor mode: for a mode with a
    /// doc, the command that switches it, named as the mode; a global
    /// command, except a buffer-local mode's, which belongs to the major
    /// modes that offer it ([`Registry::new`]). Its commands
    /// join its rows as they register, from the owner each one names
    /// ([`Self::register_commands`]); nothing else lists them.
    fn install_minor_mode(&mut self, record: &'static MinorMode) -> Result<(), String> {
        let qualified = record.name.render(NameDisplay::Qualified);
        if !matches!(Mode::of(record), Mode::Record(_)) {
            return Err(format!("{qualified} is a built-in minor mode"));
        }
        if self.minor_records.contains(&record) {
            return Err(format!("{qualified} is already registered"));
        }
        if record.doc.is_some() {
            if self.by_name.contains_key(&qualified) {
                return Err(format!("{qualified} is already registered"));
            }
            let command = Command::ToggleMinorMode(record);
            self.by_name.insert(qualified, command);
            self.commands.push(command);
            if !record.buffer_local {
                self.globals.push(command);
            }
        }
        self.minor_records.push(record);
        Ok(())
    }

    /// The minor modes packages and extensions registered, in order.
    pub(in crate::tui) fn minor_records(&self) -> &[&'static MinorMode] {
        &self.minor_records
    }

    /// Admit and install an extension's minor mode with the commands it
    /// owns, returning the mode, its commands and its keys. Every name and
    /// key is checked before anything is published; the commands go through
    /// the ordinary command admission.
    #[allow(dead_code)] // C1115 is the first production registrar for extensions.
    pub(in crate::tui) fn register_minor_mode(
        &mut self,
        owner: &ExtensionNamespace,
        spec: MinorModeSpec<'_>,
    ) -> Result<RegisteredMinorMode, String> {
        let qualified = self.admit_name(owner, spec.namespace, spec.local)?;
        if spec.doc.is_some_and(|doc| doc.trim().is_empty()) {
            return Err("a minor mode's documentation cannot be empty".into());
        }
        let stem = spec.local.trim_suffix("-mode");
        if spec
            .commands
            .iter()
            .any(|command| format!("{stem}-{}", command.local) == spec.local)
        {
            return Err(format!("{qualified} names one of its own commands"));
        }
        let mut keys = Vec::with_capacity(spec.keys.len());
        for &(key, local) in spec.keys {
            let parsed = super::kbd(key).map_err(|err| format!("{qualified}: {err}"))?;
            let index = spec
                .commands
                .iter()
                .position(|command| command.local == local)
                .ok_or_else(|| format!("{qualified} {key}: {local} is not one of its commands"))?;
            if parsed.is_empty() {
                return Err(format!("{qualified}: empty mode binding"));
            }
            keys.push((parsed, index));
        }
        let record: &'static MinorMode = Box::leak(Box::new(MinorMode {
            name: Name::new(
                self.names.namespace(spec.namespace),
                self.names.text(spec.local),
            ),
            doc: spec.doc.map(|doc| self.names.text(doc)),
            ..MinorMode::BASE
        }));
        let specs: Vec<_> = spec
            .commands
            .iter()
            .map(|command| CommandSpec {
                namespace: command.namespace,
                local: command.local,
                minor_mode: Some(record),
                doc: command.doc,
                interactive: command.interactive.clone(),
                help_group: command.help_group,
                body: command.body,
                // The mode's keys bind its commands, in its own map.
                binding: None,
            })
            .collect();
        // The mode's name was admitted and none of its commands takes it, so
        // installing it after the commands publish cannot fail.
        let commands: Vec<Command> = self
            .register_owned_commands(owner, &specs, Some(record))?
            .into_iter()
            .map(|(command, _)| command)
            .collect();
        self.install_minor_mode(record)?;
        let keys = keys
            .into_iter()
            .map(|(keys, index)| (keys, commands[index]))
            .collect();
        Ok((record, commands, keys))
    }

    /// The commands minor mode `mode` registers.
    pub(in crate::tui) fn minor_rows(&self, mode: Mode) -> &[Command] {
        self.minor.get(&mode).map_or(&[], Vec::as_slice)
    }

    /// Encode only references owned by this snapshot. A different session
    /// resolves the stored name to its own command record during decoding.
    pub(in crate::tui) fn encode(&self, command: Command) -> Result<RecordedCommand, String> {
        let name = command.identity().render(NameDisplay::Qualified);
        let canonical = self
            .lookup(&name)
            .ok_or_else(|| format!("unknown command {name}"))?;
        let argument = match (command, canonical) {
            (Command::FoldLevel(n), Command::FoldLevel(_))
            | (Command::FindFileChildDirectory(n), Command::FindFileChildDirectory(_)) => Some(n),
            _ if command == canonical => None,
            _ => return Err("command belongs to another session".into()),
        };
        Ok(RecordedCommand { name, argument })
    }

    pub(in crate::tui) fn decode(&self, recorded: &RecordedCommand) -> Result<Command, String> {
        let command = self
            .lookup(&recorded.name)
            .ok_or_else(|| format!("unknown command {}", recorded.name))?;
        match (command, recorded.argument) {
            (Command::FoldLevel(_), Some(n)) => Ok(Command::FoldLevel(n)),
            (Command::FindFileChildDirectory(_), Some(n)) => Ok(Command::FindFileChildDirectory(n)),
            (_, None) => Ok(command),
            (_, Some(_)) => Err("this command takes no numeric argument".into()),
        }
    }

    /// Claim once per extension before the snapshot is shared. C1115 supplies
    /// the manifest's root; a handle cannot register in another session.
    #[allow(dead_code)] // First production registrar is C1115.
    pub(in crate::tui) fn claim_namespace(
        &mut self,
        root: &str,
    ) -> Result<ExtensionNamespace, String> {
        Interner::validate_namespace(&[root])?;
        if self.roots.contains(root) {
            return Err(format!("namespace {root} is already owned"));
        }
        let root = self.names.text(root);
        self.roots.insert(root);
        Ok(ExtensionNamespace {
            identity: self.identity.clone(),
            root,
            builtin: false,
        })
    }

    fn admit_owner(&self, owner: &ExtensionNamespace) -> Result<(), String> {
        if Arc::ptr_eq(&self.identity, &owner.identity) {
            Ok(())
        } else {
            Err("namespace belongs to another session".into())
        }
    }

    /// Admit one owned name without interning or publishing any state.
    fn admit_name(
        &self,
        owner: &ExtensionNamespace,
        namespace: &[&str],
        local: &str,
    ) -> Result<String, String> {
        self.admit_owner(owner)?;
        if owner.builtin {
            namespace
                .iter()
                .try_for_each(|segment| Interner::validate_local(segment))?;
        } else {
            Interner::validate_namespace(namespace)?;
        }
        Interner::validate_local(local)?;
        if namespace[0] != owner.root {
            return Err("namespace is outside the extension's root".into());
        }
        let qualified = NameDisplay::Qualified.render_path(namespace, local);
        if self.by_name.contains_key(&qualified)
            || self
                .modes
                .modes()
                .any(|mode| mode.name.render(NameDisplay::Qualified) == qualified)
        {
            return Err(format!("{qualified} is already registered"));
        }
        Ok(qualified)
    }

    /// Admit and install a derived mode, returning it with its resolved keys.
    #[allow(dead_code)] // C1115 is the first production registrar.
    pub(in crate::tui) fn register_mode(
        &mut self,
        owner: &ExtensionNamespace,
        spec: ModeSpec<'_>,
    ) -> Result<RegisteredMode, String> {
        let qualified = self.admit_name(owner, spec.namespace, spec.local)?;
        if !spec
            .descriptor
            .parent()
            .is_some_and(|parent| self.modes.contains(parent))
        {
            return Err("derived mode parent belongs to another catalog".into());
        }
        if spec.label.trim().is_empty() || spec.doc.is_some_and(|doc| doc.trim().is_empty()) {
            return Err("a mode needs a label and nonempty documentation when invocable".into());
        }
        // Names resolve only through this session's index, so a mode cannot
        // bind another session's command.
        let keys = self.resolve_keys(&qualified, spec.descriptor.keys)?;
        let rows = self.mode_rows(&qualified, spec.descriptor.commands)?;
        let catalog = Arc::get_mut(&mut self.modes).ok_or("mode catalog is already shared")?;
        let mut descriptor = spec.descriptor;
        descriptor.name = crate::command_name::Name::new(
            self.names.namespace(spec.namespace),
            self.names.text(spec.local),
        );
        descriptor.label = self.names.text(spec.label);
        descriptor.doc = spec.doc.map(|doc| self.names.text(doc));
        let mode = Box::leak(Box::new(descriptor));
        catalog.install(mode, spec.rules, &mut self.names);
        self.install_rows(mode.name, rows);
        if mode.doc.is_some() {
            let command = Command::SetMajorMode(mode);
            self.by_name.insert(qualified, command);
            self.commands.push(command);
            self.globals.push(command);
        }
        Ok((mode, keys))
    }

    /// Validate every name and binding before interning or publishing anything.
    pub(in crate::tui) fn register_commands(
        &mut self,
        owner: &ExtensionNamespace,
        specs: &[CommandSpec<'_>],
    ) -> Result<Vec<(Command, Vec<KeyChord>)>, String> {
        self.register_owned_commands(owner, specs, None)
    }

    /// [`Self::register_commands`], where `pending` is a minor mode its
    /// registration installs once the commands it owns have published. A
    /// command's owner is its one declaration of ownership: an owned command
    /// joins its mode's rows here, and only an installed (or pending)
    /// package or extension mode can own one.
    fn register_owned_commands(
        &mut self,
        owner: &ExtensionNamespace,
        specs: &[CommandSpec<'_>],
        pending: Option<&'static MinorMode>,
    ) -> Result<Vec<(Command, Vec<KeyChord>)>, String> {
        self.admit_owner(owner)?;
        if !owner.builtin
            && specs
                .iter()
                .any(|spec| matches!(spec.body, CommandBody::Effects(_)))
        {
            // A native body could answer with a file edit or a prompt
            // (window plan, `decision-effect-file-edit-prompt`).
            return Err("only a mode package registers a native command body".into());
        }
        let mut names = HashSet::new();
        let mut bindings = HashSet::new();
        let mut validated = Vec::with_capacity(specs.len());
        for spec in specs {
            Interner::validate_local(spec.local)?;
            let local = match spec.minor_mode {
                Some(mode) if mode.name.namespace.segments() != spec.namespace => {
                    return Err(format!(
                        "{} belongs to a minor mode in another namespace",
                        spec.local
                    ));
                }
                Some(mode) if pending != Some(mode) && !self.minor_records.contains(&mode) => {
                    return Err(format!(
                        "{} belongs to a minor mode that is not registered",
                        spec.local
                    ));
                }
                Some(mode) => format!("{}-{}", mode.stem(), spec.local),
                None => spec.local.to_owned(),
            };
            let qualified = self.admit_name(owner, spec.namespace, &local)?;
            if spec.doc.trim().is_empty() {
                return Err("a registered command needs documentation".into());
            }
            if let Some(group) = spec.help_group {
                if group.title.trim().is_empty()
                    || group.intro.trim().is_empty()
                    || group.title.chars().any(char::is_control)
                {
                    return Err("a help group needs a title and introduction".into());
                }
                let groups = self
                    .globals
                    .iter()
                    .filter_map(|command| command.help_group())
                    .copied()
                    .chain(specs.iter().filter_map(|spec| spec.help_group));
                if groups
                    .into_iter()
                    .any(|other| other.title == group.title && other.intro != group.intro)
                {
                    return Err("one help group cannot have conflicting introductions".into());
                }
            }

            if !names.insert(qualified.clone()) {
                return Err(format!("{qualified} is already registered"));
            }
            let keys = spec
                .binding
                .map(super::kbd)
                .transpose()?
                .unwrap_or_default();
            if spec.binding.is_some() && (keys.is_empty() || !bindings.insert(keys.clone())) {
                return Err("empty or repeated binding in registration".into());
            }
            validated.push((qualified, keys));
        }
        let mut registered = Vec::with_capacity(specs.len());
        for (spec, (qualified, keys)) in specs.iter().zip(validated) {
            let name = CommandName {
                namespace: self.names.namespace(spec.namespace),
                mode: spec.minor_mode.map(Mode::of),
                short: self.names.text(spec.local),
            };
            let command = Command::Registered(Box::leak(Box::new(CommandDescriptor {
                session: self.identity.clone(),
                name,
                doc: self.names.text(spec.doc),
                interactive: spec.interactive.clone(),
                help_group: spec.help_group.map(|group| HelpGroup {
                    title: self.names.text(group.title),
                    intro: self.names.text(group.intro),
                }),
                body: spec.body,
            })));
            self.by_name.insert(qualified, command);
            self.commands.push(command);
            if let Some(mode) = spec.minor_mode {
                self.minor.entry(Mode::of(mode)).or_default().push(command);
            }
            if !owner.builtin {
                self.globals.push(command);
            }
            registered.push((command, keys));
        }
        Ok(registered)
    }
}

/// Cold worker input: immutable registration data, with no window key state.
#[cfg(any(feature = "ext", test))]
pub(in crate::tui) struct RegistrationSource {
    snapshot: Retired<BindingSnapshot>,
}

#[cfg(any(feature = "ext", test))]
impl RegistrationSource {
    /// Prepare a whole extension privately. All records use the ordinary
    /// namespace, command, mode and binding admission owners. A late refusal
    /// drops the successor, leaving even the root claim unpublished.
    #[allow(dead_code)] // Live extension activation awaits the user's decision.
    pub(in crate::tui) fn prepare_registration(
        &self,
        root: &str,
        commands: &[CommandSpec<'_>],
        modes: Vec<ModeSpec<'_>>,
    ) -> Result<Registration, String> {
        let mut candidate = super::Keymap {
            bindings: Arc::new((*self.snapshot.bindings).clone()),
            registry: Arc::new(self.snapshot.registry.successor()),
            bindings_generation: Default::default(),
            state: super::KeyState::default(),
            parked: Vec::new(),
            generation: 0,
            last_resolution: None,
            last_key_sequence: None,
        };
        let owner = candidate.claim_namespace(root)?;
        candidate.register_commands(&owner, commands)?;
        for mode in modes {
            candidate.register_mode(&owner, mode)?;
        }
        Ok(Registration {
            prepared: Retired::new(PreparedRegistration {
                expected: self.snapshot.registry.clone(),
                snapshot: BindingSnapshot {
                    bindings: candidate.bindings,
                    registry: candidate.registry,
                },
            }),
        })
    }
}

#[cfg(any(feature = "ext", test))]
impl super::Keymap {
    #[allow(dead_code)] // Live extension activation awaits the user's decision.
    pub(in crate::tui) fn registration_source(&self) -> RegistrationSource {
        RegistrationSource {
            snapshot: self.binding_snapshot(),
        }
    }

    /// Called only by the session's guarded commit. Preserve all current input
    /// state, including prefixes entered after preparation began. Return every
    /// displaced reference, including the old token, under worker retirement;
    /// the session bundles its other displaced references before releasing it.
    pub(in crate::tui) fn publish_registration(
        &mut self,
        registration: Registration,
    ) -> Registration {
        let mut prepared = registration.prepared.into_inner();
        std::mem::swap(&mut self.bindings, &mut prepared.snapshot.bindings);
        std::mem::swap(&mut self.registry, &mut prepared.snapshot.registry);
        self.generation = self.generation.wrapping_add(1);
        self.bindings_generation.advance();
        Registration {
            prepared: Retired::new(prepared),
        }
    }
}

#[cfg(any(feature = "ext", test))]
impl Registration {
    pub(in crate::tui) fn expects(&self, registry: &Arc<Registry>) -> bool {
        Arc::ptr_eq(&self.prepared.expected, registry)
    }

    pub(in crate::tui) fn registry(&self) -> &Arc<Registry> {
        &self.prepared.snapshot.registry
    }
}

/// A body that runs a command in place of the executor's shared match.
pub(in crate::tui) type Route = fn(&mut SessionRuntime, Command) -> Executed;

/// Minor modes whose every command runs one body: a command the mode owns
/// (its name's owner, [`CommandName::mode`]) is routed there, so the list of
/// its commands is not repeated.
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
    ForwardParagraph, BackwardParagraph,
    PageDown, HalfPageDown, HalfPageUp, NextSibling, PreviousSibling, UpHeading,
    NarrowToSubtreeToggle, NarrowToSubtree, Widen, PopMark,
};

/// The built-in commands that minor modes register. Each built-in minor
/// mode's record names the ones it registers; this inventory gives each such
/// name its command in the session's qualified-name index.
static MINOR_MODE_COMMANDS: &[Command] = commands! {
    CancelTree, AcceptTree, PickerToggleSelection, PickerCollectFile, PickerClearSelection,
    PickerReviewSelection, EntrySelectOrAcceptRow, EntryRootClick, EntryRootHover,
    EntryPreviewClick, EntryPreviewHover, EntryToggleRoot, EntryContentScope, EntryContentView,
    EntryCycleKinds, ZoxideProjects, EntrySelectRow, IsearchCompleteWord,
    FindFileParentDirectory, FindFileChildDirectory(1), FindFileAnchorDirectory,
    FindFileToggleRoot, FindFileToggleHidden, FindFilePreviousRoot, FindFileNextRoot,
    WhichKeyPreviousPage, WhichKeyNextPage, WhichKeyHelp, InputSelfInsert, InputStart, InputEnd,
    InputBackwardChar, InputForwardChar, InputBackwardWord, InputForwardWord, InputDeleteWord,
    InputCapitalizeWord, InputLowercaseWord, InputUppercaseWord, InputKillLine, InputKillAll,
    InputKillBackwardWord, InputDeleteBackward, InputDeleteForward, PreviewScrollUp,
    PreviewScrollDown, PreviewOpenPoint, PreviewHover, SelectionStart, SelectionEnd, ConfirmYes,
    ConfirmNo, SurveyYes, SurveyNo, SurveyOther, SurveyClear, SurveyNextUnanswered,
    SurveyPreviousUnanswered,
};

/// The built-in commands that only major modes register. A mode's
/// descriptor names the ones it registers; this inventory gives each such
/// name its command in the session's qualified-name index.
static MAJOR_MODE_COMMANDS: &[Command] = commands! {
    OrgCycle, OrgShifttab, OrgLinkPreviewMode, OrgToggleLevelNumbers, SetFillColumn,
    FillColumnReset, ToggleDrawers, OrgCycleKeywordMarkers, OutlineToggleIds, SurveyMode,
    RefreshInteractionStats, EntrySearch, EntryNextMatch, EntryPreviousMatch, EntryParent,
    EntryRefresh, EntryHidden, EntryIgnore, EntrySelectOrAcceptRow, PickerMode, PickerAccept,
    PickerCancel,
};

/// Built-in seed inventory: global, major-mode and minor registrar rows,
/// retaining repetitions. Runtime name consumers use the session's
/// qualified-name index.
pub(in crate::tui) fn builtin_commands() -> impl Iterator<Item = Command> {
    GLOBAL
        .iter()
        .chain(MAJOR_MODE_COMMANDS)
        .chain(MINOR_MODE_COMMANDS)
        .copied()
}

/// The body that runs `command` in place of the executor's shared match.
/// It does not depend on the window.
pub(in crate::tui) fn route(command: Command) -> Option<Route> {
    match command {
        Command::Registered(_) => Some(routes::registered),
        Command::OrgAnchorBacklinks => Some(routes::anchor_backlinks),
        Command::InspectAction => Some(routes::inspect_action),
        Command::ClosePreview => Some(routes::close_preview),
        Command::OrgLinkPreviewMode => Some(routes::link_preview_mode),
        Command::SurveyMode => Some(routes::survey),
        _ => {
            let owner = command.identity().mode?;
            MODE_ROUTES
                .iter()
                .find(|(mode, _)| *mode == owner)
                .map(|(_, run)| *run)
        }
    }
}

/// Where `command` works when it is not global, for a message that names
/// it: the major mode that owns it, else the minor mode. A base mode that is
/// no command (`outline-mode`) is named by the modes derived from it.
pub(in crate::tui) fn owner(command: Command, registry: &Registry) -> Option<String> {
    let owns = |rows: &[Command]| rows.iter().any(|owned| owned.is_same_command(command));
    if owns(GLOBAL) {
        return None;
    }
    let catalog = &*registry.modes;
    if let Some(mode) = catalog.modes().find(|mode| {
        registry
            .major
            .get(&mode.name)
            .is_some_and(|rows| owns(rows))
    }) {
        let names: Vec<_> = mode
            .entered_as(catalog)
            .map(|name| name.render(NameDisplay::Qualified))
            .collect();
        return Some(names.join(" or "));
    }
    // A package's or an extension's command names its minor mode.
    if let Some(mode @ Mode::Record(_)) = command.identity().mode {
        return Some(mode.name().render(NameDisplay::Qualified));
    }
    super::BUILTIN_MINOR_MODES
        .iter()
        .find(|mode| owns(registry.minor_rows(**mode)))
        .map(|mode| mode.name().render(NameDisplay::Qualified))
}

/// The registrars of the window a [`CommandContext`] describes, innermost
/// first: its active minor modes ([`CommandContext::minor_modes`]), its
/// major mode's lineage, then [`GLOBAL`].
pub(in crate::tui) struct CommandStack<'a> {
    major: &'static MajorMode,
    minors: super::MinorModes,
    registry: &'a Registry,
}

impl<'a> CommandStack<'a> {
    pub(in crate::tui) fn new(context: &CommandContext, registry: &'a Registry) -> Self {
        Self {
            major: context.mode,
            minors: context.minor_modes(),
            registry,
        }
    }

    /// The window's registered commands, innermost owner first; a command
    /// several registrars own repeats.
    pub(in crate::tui) fn commands(&self) -> impl Iterator<Item = Command> + '_ {
        self.minors
            .iter()
            .rev()
            .map(|mode| self.registry.minor_rows(*mode))
            .chain(self.registry.major_rows(self.major))
            .chain(std::iter::once(GLOBAL))
            .flat_map(|rows| rows.iter().copied())
            .chain(self.registry.globals.iter().copied())
    }

    /// Whether a registrar of this window owns `command`.
    #[cfg(test)]
    pub(in crate::tui) fn registers(&self, command: Command) -> bool {
        self.commands().any(|owned| owned.is_same_command(command))
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(in crate::tui) use tests::{
    native_runs, registered_keymap, registered_mode_keymap, registered_mode_keymap_for,
    registered_mode_keymap_with, spec,
};

#[cfg(test)]
pub(in crate::tui) use tests::registration::{
    RetirementProbe, prepare as prepare_fixture_registration, watch_registration,
    watch_registration_source,
};
#[cfg(test)]
pub(crate) use tests::{DerivedMode, registered_catalog};
