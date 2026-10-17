//! Bounded, data-only automatic mode selection over an already loaded snapshot.
use super::{MajorMode, MODES};
use std::path::Path;

const PROBE_BYTES: usize = 4096;

#[cfg(test)]
fn mode_for_content(path: &Path, content: &str) -> &'static MajorMode {
    mode_for_bytes(path, content.as_bytes())
}

pub(super) fn mode_for_bytes(path: &Path, content: &[u8]) -> &'static MajorMode {
    let filename = super::mode_for(path);
    if filename.is_special() || filename.is_generated() {
        return filename;
    }
    let prefix = &content[..content.len().min(PROBE_BYTES)];
    let head = match std::str::from_utf8(prefix) {
        Ok(text) => text,
        Err(error) if error.error_len().is_none() => {
            std::str::from_utf8(&prefix[..error.valid_up_to()]).unwrap_or_default()
        }
        Err(_) => "",
    };
    let mut start = content.len().saturating_sub(PROBE_BYTES);
    while content.get(start).is_some_and(|byte| byte & 0xc0 == 0x80) {
        start += 1;
    }
    let tail = std::str::from_utf8(&content[start..]).unwrap_or_default();
    cookie(head)
        .or_else(|| local_variables(tail))
        .or_else(|| shebang(head))
        .or_else(|| magic(head, filename))
        .unwrap_or(filename)
}

fn named(name: &str) -> Option<&'static MajorMode> {
    let name = name.trim().strip_prefix("core/").unwrap_or(name.trim());
    if matches!(name, "sh" | "sh-mode" | "shell" | "shell-mode") {
        return Some(&super::BASH_MODE);
    }
    MODES.iter().copied().find(|mode| {
        !mode.is_special()
            && !mode.is_generated()
            && (mode.name.local.eq_ignore_ascii_case(name)
                || mode
                    .name
                    .local
                    .strip_suffix("-mode")
                    .is_some_and(|short| short.eq_ignore_ascii_case(name)))
    })
}

fn declaration(text: &str) -> Option<&'static MajorMode> {
    let mut found: Option<&'static MajorMode> = None;
    for item in text.split(';') {
        let Some((key, value)) = item.split_once(':') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("mode") {
            let mode = named(value)?;
            if found.is_some_and(|previous| !std::ptr::eq(previous, mode)) {
                return None;
            }
            found = Some(mode);
        }
    }
    found
}

fn cookie(head: &str) -> Option<&'static MajorMode> {
    let mut lines = head.lines();
    let first = lines.next()?.trim_start_matches('\u{feff}');
    let line = if first.starts_with("#!") {
        lines.next()?
    } else {
        first
    };
    let (_, remaining) = line.split_once("-*-")?;
    let (body, _) = remaining.split_once("-*-")?;
    if body.contains(':') {
        declaration(body)
    } else {
        named(body)
    }
}

fn local_variables(tail: &str) -> Option<&'static MajorMode> {
    // Require the same comment prefix and suffix on every line, including End.
    let (before, remaining) = tail.rsplit_once("Local Variables:")?;
    let prefix = before.rsplit_once('\n').map_or(before, |(_, line)| line);
    let (suffix, remaining) = remaining.split_once('\n')?;
    let suffix = suffix.trim_end_matches('\r');
    let mut mode: Option<&'static MajorMode> = None;
    for line in remaining.lines() {
        let value = line.strip_prefix(prefix)?.strip_suffix(suffix)?.trim();
        if value.eq_ignore_ascii_case("End:") {
            return mode;
        }
        if let Some((key, name)) = value.split_once(':') {
            if key.trim().eq_ignore_ascii_case("mode") {
                let selected = named(name)?;
                if mode.is_some_and(|previous| !std::ptr::eq(previous, selected)) {
                    return None;
                }
                mode = Some(selected);
            }
        }
    }
    None
}

fn interpreter(command: &str) -> Option<&'static MajorMode> {
    let name = command.rsplit('/').next()?.trim_matches(['\'', '"']);
    let python = name.strip_prefix("python").is_some_and(|version| {
        version.is_empty()
            || version
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'.')
    });
    if python {
        Some(&super::PYTHON_MODE)
    } else {
        match name {
            "sh" | "bash" | "dash" | "ksh" | "zsh" => Some(&super::BASH_MODE),
            "node" | "nodejs" => Some(&super::JS_MODE),
            "nu" => Some(&super::NUSHELL_MODE),
            _ => None,
        }
    }
}

fn shebang(head: &str) -> Option<&'static MajorMode> {
    let line = head.lines().next()?.strip_prefix("#!")?.trim();
    let mut words = line.split_ascii_whitespace();
    let executable = words.next()?;
    if executable.rsplit('/').next()? != "env" {
        return interpreter(executable);
    }
    while let Some(word) = words.next() {
        match word {
            "-S" | "--split-string" | "-i" | "--ignore-environment" | "--" => continue,
            "-u" | "--unset" | "-C" | "--chdir" => {
                words.next()?;
            }
            _ if word.starts_with("--split-string=") => {
                return interpreter(word.trim_start_matches("--split-string="));
            }
            _ if word.starts_with('-') || word.contains('=') => continue,
            _ => return interpreter(word),
        }
    }
    None
}

fn magic(head: &str, filename: &MajorMode) -> Option<&'static MajorMode> {
    let head = head.trim_start_matches('\u{feff}').trim_start();
    let ambiguous = matches!(
        filename.name.local,
        "fundamental-mode" | "text-mode" | "conf-mode"
    );
    if head.starts_with("%YAML ")
        || ambiguous && (head.starts_with("---\n") || head.starts_with("---\r\n"))
    {
        Some(&super::YAML_MODE)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn precedence_and_registered_declarations_are_deterministic() {
        for (path, text, expected) in [
            (
                "script.rs",
                "#!/usr/bin/python3 -u\nprint(1)\n",
                &super::super::PYTHON_MODE,
            ),
            (
                "script",
                "#!/usr/bin/env -S python3 -u\n",
                &super::super::PYTHON_MODE,
            ),
            (
                "script",
                "#!/usr/bin/env A=b -u A bash -eu\n",
                &super::super::BASH_MODE,
            ),
            (
                "script",
                "#!/usr/bin/env --split-string=\"python3 -u\"\n",
                &super::super::PYTHON_MODE,
            ),
            (
                "script",
                "#!/usr/bin/not-python\n",
                &super::super::FUNDAMENTAL_MODE,
            ),
            (
                "script",
                "# -*- mode: rust; eval: (danger) -*-\n",
                &super::super::RUST_MODE,
            ),
            (
                "script",
                "# -*- core/python-mode -*-\n",
                &super::super::PYTHON_MODE,
            ),
            ("script", "# -*- sh -*-\n", &super::super::BASH_MODE),
            (
                "script",
                "#!/bin/sh\n# -*- python -*-\n",
                &super::super::PYTHON_MODE,
            ),
            (
                "script",
                "# -*- python -*-\n# Local Variables:\n# mode: rust\n# End:\n",
                &super::super::PYTHON_MODE,
            ),
            (
                "script",
                "# Local Variables:\n# mode: rust\n# End:\n",
                &super::super::RUST_MODE,
            ),
            (
                "script",
                "# Local Variables:\n# mode: rust\n",
                &super::super::FUNDAMENTAL_MODE,
            ),
            (
                "script",
                "# Local Variables:\n# mode: rust\nmode: python\n# End:\n",
                &super::super::FUNDAMENTAL_MODE,
            ),
            (
                "script",
                "# -*- mode: unknown -*-\n",
                &super::super::FUNDAMENTAL_MODE,
            ),
            (
                "script",
                "# -*- mode: rust; mode: python -*-\n",
                &super::super::FUNDAMENTAL_MODE,
            ),
            ("script", "---\nanswer: 42\n", &super::super::YAML_MODE),
            (
                "page.md",
                "---\ntitle: Page\n---\n",
                &super::super::MARKDOWN_MODE,
            ),
            (
                "script",
                "# Local Variables:\r\n# mode: rust\r\n# End:\r\n",
                &super::super::RUST_MODE,
            ),
            ("script.rs", "fn main() {}\n", &super::super::RUST_MODE),
            (
                super::super::LOG_PATH,
                "# -*- rust -*-\n",
                &super::super::LOG_MODE,
            ),
        ] {
            assert_eq!(
                mode_for_content(Path::new(path), text),
                expected,
                "{path}: {text}"
            );
        }
    }

    #[test]
    fn probes_are_bounded_and_allocate_nothing() {
        let outside = format!(
            "{}\n# Local Variables:\n# mode: rust\n# End:\n{}",
            "x".repeat(5000),
            "y".repeat(5000)
        );
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            assert_eq!(
                mode_for_content(Path::new("unknown"), &outside),
                &super::super::FUNDAMENTAL_MODE
            );
            assert_eq!(
                mode_for_content(Path::new("script"), "#!/usr/bin/env python3\n"),
                &super::super::PYTHON_MODE
            );
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn fundamental_restore_uses_snapshot_mime_and_never_allocates() {
        let path = Path::new("misleading.rs");
        let mut resource = crate::resource::ResourceData::from_file(
            b"# -*- python -*-\ndef answer(): pass\n".to_vec(),
            None,
            path,
        );
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            assert_eq!(
                super::super::toggled_mode_for_resource(
                    &super::super::FUNDAMENTAL_MODE,
                    path,
                    Some(&resource)
                )
                .unwrap(),
                &super::super::PYTHON_MODE
            );
        });
        assert_eq!(allocations, 0);
        std::sync::Arc::get_mut(&mut resource).unwrap().mime = Some("rust".into());
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            assert_eq!(
                super::super::toggled_mode_for_resource(
                    &super::super::FUNDAMENTAL_MODE,
                    path,
                    Some(&resource)
                )
                .unwrap(),
                &super::super::RUST_MODE
            );
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn byte_probes_do_not_decode_the_middle_and_keep_utf8_edges() {
        let mut bytes = b"# -*- python -*-\n".to_vec();
        bytes.extend(std::iter::repeat_n(b'x', PROBE_BYTES * 3));
        bytes[PROBE_BYTES + 1] = 0xff;
        assert_eq!(
            mode_for_bytes(Path::new("script"), &bytes),
            &super::super::PYTHON_MODE
        );
        let text = format!(
            "{}\n# Local Variables:\n# mode: rust\n# End:\n",
            "界".repeat(PROBE_BYTES)
        );
        assert_eq!(
            mode_for_bytes(Path::new("script"), text.as_bytes()),
            &super::super::RUST_MODE
        );
    }
}
