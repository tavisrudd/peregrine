//! Manifest adaptation into the one registry transaction. Reading, pinning and
//! executable validation remain extension-host responsibilities.
use super::*;
use crate::document::OrgCapabilities as _;
use crate::ext::manifest::{Capability, Manifest};
use crate::mode::ModeCapabilities as _;

impl RegistrationSource {
    /// Prepare metadata only. No component is installed or made callable here.
    /// Live outline activation and the installation trigger await user decisions.
    #[allow(dead_code)] // C1115 core has no production activation caller yet.
    pub(in crate::tui) fn prepare_manifest(
        &self,
        manifest: &Manifest,
    ) -> Result<Registration, String> {
        for capability in manifest.capabilities() {
            if let Capability::Outline { mode } = capability {
                let derived = manifest
                    .modes()
                    .iter()
                    .find(|derived| derived.qualified == *mode)
                    .ok_or("an outline override needs a named derived mode")?;
                let parent = derived.parent;
                if parent.document().is_some() || parent.entries().is_some() || parent.is_special()
                {
                    return Err("an outline override requires an ordinary source parent".into());
                }
                return Err("live guest outlines are not enabled".into());
            }
        }
        let declarations: Vec<_> = manifest
            .capabilities()
            .iter()
            .filter_map(|capability| match capability {
                Capability::Command {
                    name,
                    doc,
                    interactive,
                    binding,
                } => Some((name, doc, interactive, binding)),
                Capability::Outline { .. } => None,
            })
            .collect();
        let command_names: Vec<_> = declarations
            .iter()
            .map(|(name, ..)| super::super::split_qualified(name).expect("validated manifest name"))
            .collect();
        let commands: Vec<_> = declarations
            .iter()
            .zip(&command_names)
            .map(
                |((_, doc, interactive, binding), (namespace, local))| CommandSpec {
                    namespace,
                    local,
                    minor_mode: None,
                    doc,
                    interactive: (*interactive).clone(),
                    help_group: Some(HelpGroup {
                        title: manifest.namespace(),
                        intro: "Commands provided by this extension.",
                    }),
                    body: CommandBody::GuestExport(GuestExport {
                        component: 0,
                        function: 0,
                    }),
                    binding: binding.as_deref(),
                },
            )
            .collect();
        let mode_names: Vec<_> = manifest
            .modes()
            .iter()
            .map(|mode| {
                super::super::split_qualified(&mode.qualified).expect("validated manifest name")
            })
            .collect();
        let rules: Vec<Vec<_>> = manifest
            .modes()
            .iter()
            .map(|mode| {
                mode.rules
                    .iter()
                    .map(crate::ext::manifest::FileRule::pattern)
                    .collect()
            })
            .collect();
        let modes = manifest
            .modes()
            .iter()
            .zip(&mode_names)
            .zip(&rules)
            .map(|((mode, (namespace, local)), rules)| ModeSpec {
                namespace,
                local,
                descriptor: MajorMode::derived(mode.parent, "", None),
                label: &mode.label,
                doc: Some(&mode.doc),
                rules,
            })
            .collect();
        self.prepare_registration(manifest.namespace(), &commands, modes)
    }
}

#[cfg(test)]
mod tests;
