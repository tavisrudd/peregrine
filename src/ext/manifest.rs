//! Lazy extension metadata and pinned component bytes. This module never
//! registers names: C1115 admits these records through the session Keymap.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use pere_ext::wasmtime::component::{ComponentType, Lift, types::ComponentItem};
use pere_ext::{Loaded, Request, content_hash, valid_content_hash};
use serde::Deserialize;

use super::call::{ErrorKind, GuestError, Policy};
use super::host::{Activity, Extension, Host, SETTINGS};
use crate::command_name::{InteractiveSpec, Interner, NameDisplay};
use crate::worker::{WorkerJob, WorkerPermit};

const MANIFEST_LIMIT: usize = 1024 * 1024;
const COMPONENT_LIMIT: usize = 64 * 1024 * 1024;
const DESCRIBE_BUDGET: Duration = Duration::from_millis(50);

/// Provided guest behaviour, distinct from requested access to the host.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum Capability {
    Outline {
        mode: String,
    },
    Command {
        name: String,
        doc: String,
        #[serde(default)]
        interactive: InteractiveSpec,
        #[serde(default)]
        binding: Option<String>,
    },
}

/// A mode the manifest derives, with its parent resolved in the catalog
/// the manifest was parsed against.
#[derive(Clone, Debug)]
pub(crate) struct DerivedMode {
    pub(crate) qualified: String,
    pub(crate) parent: &'static pere_core::mode::MajorMode,
    pub(crate) label: String,
    pub(crate) doc: String,
    pub(crate) rules: Vec<FileRule>,
}

/// A derived mode as the manifest declares it, its parent by name.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeclaredMode {
    #[serde(rename = "name")]
    qualified: String,
    parent: String,
    label: String,
    doc: String,
    #[serde(default)]
    rules: Vec<FileRule>,
}

/// Owned manifest representation of the mode loader's literal patterns.
#[derive(Clone, Debug, Deserialize)]
#[serde(
    tag = "kind",
    content = "text",
    rename_all = "kebab-case",
    deny_unknown_fields
)]
pub(crate) enum FileRule {
    Extension(String),
    Name(String),
    Path(String),
}

impl FileRule {
    pub(crate) fn pattern(&self) -> pere_core::rules::Pattern<'_> {
        match self {
            Self::Extension(text) => pere_core::rules::Pattern::Extension(text),
            Self::Name(text) => pere_core::rules::Pattern::Name(text),
            Self::Path(text) => pere_core::rules::Pattern::Path(text),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Declaration {
    namespace: String,
    component: PathBuf,
    sha256: String,
    #[serde(default)]
    capabilities: Vec<Capability>,
    #[serde(default)]
    modes: Vec<DeclaredMode>,
    #[serde(default)]
    grants: Vec<String>,
}

/// Syntax-checked metadata. Unique root and nested ownership admission remain
/// the registry handle's responsibility, before its snapshot is shared.
#[derive(Debug)]
pub(crate) struct Manifest {
    namespace: String,
    component: PathBuf,
    sha256: String,
    capabilities: Vec<Capability>,
    modes: Vec<DerivedMode>,
}

impl Manifest {
    /// The manifest in `text`, its derived modes' parents and outline modes
    /// resolved in `catalog`, the application's catalog.
    pub(crate) fn parse(text: &str, catalog: &pere_core::mode::Catalog) -> Result<Self, String> {
        let raw: Declaration = toml::from_str(text).map_err(|e| e.to_string())?;
        Interner::validate_namespace(&[&raw.namespace])?;
        if !valid_content_hash(&raw.sha256) {
            return Err("sha256: expected 64 lowercase hexadecimal digits".into());
        }
        if raw.component.file_name().is_none()
            || raw
                .component
                .components()
                .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
        {
            return Err("component: expected a relative path without parent components".into());
        }
        if !raw.grants.is_empty() {
            return Err("grants: no host access is available".into());
        }
        for mode in &raw.modes {
            validate_name(&mode.qualified)?;
            if mode.label.trim().is_empty() || mode.doc.trim().is_empty() {
                return Err("a derived mode needs a label and documentation".into());
            }
            for rule in &mode.rules {
                let text = match rule {
                    FileRule::Extension(text) | FileRule::Name(text) | FileRule::Path(text) => text,
                };
                if text.is_empty() || text.chars().any(char::is_control) {
                    return Err("a mode rule needs nonempty literal text without controls".into());
                }
            }
        }
        for capability in &raw.capabilities {
            match capability {
                Capability::Outline { mode } => {
                    if !raw.modes.iter().any(|derived| derived.qualified == *mode)
                        && catalog.mode_named(mode).is_none()
                    {
                        return Err(format!(
                            "outline: unknown declared or built-in mode {mode:?}"
                        ));
                    }
                }
                Capability::Command { name, doc, .. } => {
                    validate_name(name)?;
                    if doc.trim().is_empty() {
                        return Err(format!("command {name}: a doc string is required"));
                    }
                }
            }
        }
        let modes = raw
            .modes
            .into_iter()
            .map(|mode| {
                let parent = catalog
                    .mode_named(&mode.parent)
                    .ok_or_else(|| format!("unknown built-in parent {}", mode.parent))?;
                Ok(DerivedMode {
                    qualified: mode.qualified,
                    parent,
                    label: mode.label,
                    doc: mode.doc,
                    rules: mode.rules,
                })
            })
            .collect::<Result<_, String>>()?;
        Ok(Self {
            namespace: raw.namespace,
            component: raw.component,
            sha256: raw.sha256,
            capabilities: raw.capabilities,
            modes,
        })
    }

    pub(crate) fn namespace(&self) -> &str {
        &self.namespace
    }

    pub(crate) fn capabilities(&self) -> &[Capability] {
        &self.capabilities
    }

    pub(crate) fn modes(&self) -> &[DerivedMode] {
        &self.modes
    }

    fn agrees(&self, described: &Description) -> bool {
        let commands: Vec<_> = self
            .capabilities
            .iter()
            .filter_map(|capability| match capability {
                Capability::Command { name, doc, .. } => Some(DescribedCommand {
                    name: name.clone(),
                    doc: doc.clone(),
                }),
                Capability::Outline { .. } => None,
            })
            .collect();
        described
            == &Description {
                namespace: self.namespace.clone(),
                commands,
                modes: self
                    .modes
                    .iter()
                    .map(|mode| DescribedMode {
                        name: mode.qualified.clone(),
                        parent: mode.parent.name.render(NameDisplay::Qualified),
                        doc: mode.doc.clone(),
                        faces: Vec::new(),
                    })
                    .collect(),
            }
    }
}

fn validate_name(name: &str) -> Result<(), String> {
    let (parts, local) = crate::command_name::split_qualified(name)
        .ok_or_else(|| format!("invalid qualified name {name:?}"))?;
    Interner::validate_namespace(&parts)?;
    Interner::validate_local(local)
}

/// Retains the exact bytes checked against the pin, never a pathname to reopen
/// for compilation. Reuse the Request for warm artifact preparation.
pub(crate) struct Verified {
    pub(crate) manifest: Manifest,
    request: Request,
    #[cfg(test)]
    pub(crate) read_thread: std::thread::ThreadId,
}

impl Verified {
    pub(crate) fn request(&self) -> Request {
        self.request.clone()
    }

    /// The registry's admitted/interned root is supplied by the caller. This
    /// card does not install into a live session registry.
    pub(crate) fn install(
        &self,
        host: &Host,
        permit: &WorkerPermit,
        namespace: &'static str,
        artifact: Loaded,
    ) -> Result<Arc<Extension>, GuestError> {
        let refused = |reason: &str| GuestError {
            namespace,
            call: "describe",
            kind: ErrorKind::Refused(reason.to_owned()),
            timing: None,
        };
        if namespace != self.manifest.namespace {
            return Err(refused("admitted namespace differs from manifest"));
        }
        let describe = match &artifact {
            Loaded::Component(component) => component.get_export(None, "describe"),
            Loaded::Module(_) => None,
        };
        host.install_checked(permit, namespace, SETTINGS, artifact, |candidate| {
            if describe.is_none() {
                return Ok(());
            }
            if !matches!(describe, Some((ComponentItem::ComponentFunc(_), _))) {
                return Err(refused("describe is not a component function"));
            }
            let description = host.call(
                permit,
                candidate,
                "describe",
                Policy::Budget(DESCRIBE_BUDGET),
                |store, instance| {
                    let function =
                        instance.get_typed_func::<(), (Description,)>(&mut *store, "describe")?;
                    let (description,) = function.call(&mut *store, ())?;
                    Ok(description)
                },
            )?;
            if !self.manifest.agrees(&description) {
                return Err(refused("describe metadata differs from manifest"));
            }
            Ok(())
        })
    }
}

/// Read only when an outline request or extension-command discovery first
/// triggers it. Neither trigger needs advance knowledge of the manifests:
/// inspect every configured directory, then select from the returned metadata.
/// Manifests resolve the modes they name in `catalog`, the session's catalog.
pub(crate) fn on_trigger(
    directories: Vec<PathBuf>,
    catalog: Arc<pere_core::mode::Catalog>,
    activity: Arc<Activity>,
) -> WorkerJob<Vec<Result<Verified, String>>> {
    WorkerJob::spawn("Extension manifests", move |permit| {
        let mut results = Vec::with_capacity(directories.len());
        for directory in directories {
            permit.check()?;
            activity.manifest_read();
            results.push(
                read(&directory, &catalog, permit)
                    .map_err(|reason| format!("Extension {}: {reason}", directory.display())),
            );
        }
        Ok(results)
    })
}

fn read(
    directory: &Path,
    catalog: &pere_core::mode::Catalog,
    permit: &WorkerPermit,
) -> Result<Verified, String> {
    let metadata = crate::loading::read_file_snapshot_bounded(
        &directory.join("manifest.toml"),
        permit,
        MANIFEST_LIMIT,
    )
    .map_err(|e| e.to_string())?;
    let text = metadata.bytes.text().map_err(|e| e.to_string())?;
    let manifest = Manifest::parse(text, catalog)?;
    let component = crate::loading::read_file_snapshot_bounded(
        &directory.join(&manifest.component),
        permit,
        COMPONENT_LIMIT,
    )
    .map_err(|e| e.to_string())?;
    permit.check()?;
    let content = content_hash(&component.bytes);
    permit.check()?;
    if content != manifest.sha256 {
        return Err(format!(
            "component SHA-256 mismatch: expected {}, found {content}",
            manifest.sha256
        ));
    }
    Ok(Verified {
        manifest,
        request: Request {
            settings: SETTINGS,
            content,
            wasm: Arc::from(&component.bytes[..]),
        },
        #[cfg(test)]
        read_thread: std::thread::current().id(),
    })
}

// Exact C1101 describe records. Outlines are not part of that historical ABI;
// derived modes declare the same name/parent/doc records with empty faces.
#[derive(ComponentType, Lift, PartialEq, Eq)]
#[component(record)]
#[component(wasmtime_crate = pere_ext::wasmtime)]
struct Description {
    namespace: String,
    commands: Vec<DescribedCommand>,
    modes: Vec<DescribedMode>,
}

#[derive(ComponentType, Lift, PartialEq, Eq)]
#[component(record)]
#[component(wasmtime_crate = pere_ext::wasmtime)]
struct DescribedCommand {
    name: String,
    doc: String,
}

#[derive(ComponentType, Lift, PartialEq, Eq)]
#[component(record)]
#[component(wasmtime_crate = pere_ext::wasmtime)]
struct DescribedMode {
    name: String,
    parent: String,
    doc: String,
    faces: Vec<String>,
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use tests::declaration as fixture_manifest;
