//! Bounded, data-only automatic mode selection over an already loaded snapshot.
use super::{Catalog, MajorMode, package::Signature};
use std::path::Path;

const PROBE_BYTES: usize = 4096;

#[cfg(test)]
fn mode_for_content(path: &Path, content: &str) -> &'static MajorMode {
    mode_for_bytes(&crate::test_fixtures::CATALOG, path, content.as_bytes())
}

pub(super) fn mode_for_bytes(catalog: &Catalog, path: &Path, content: &[u8]) -> &'static MajorMode {
    let filename = catalog.mode_by_name(path);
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
    let selected = cookie(catalog, head)
        .or_else(|| local_variables(catalog, tail))
        .or_else(|| shebang(catalog, head))
        .or_else(|| magic(catalog, head, filename))
        .or_else(|| fallback_signature(catalog, prefix, head, filename))
        .unwrap_or(filename);
    catalog.remapped(selected)
}

fn named(catalog: &Catalog, name: &str) -> Option<&'static MajorMode> {
    let name = name.trim();
    let name = name
        .strip_prefix(crate::command_name::Namespace::CORE.segments()[0])
        .and_then(|rest| rest.strip_prefix(crate::command_name::Namespace::SEPARATOR))
        .unwrap_or(name);
    if let Some((_, mode)) = catalog
        .packages_newest_first()
        .flat_map(|package| package.aliases)
        .find(|(alias, _)| *alias == name)
    {
        return Some(*mode);
    }
    catalog.modes().find(|mode| {
        let mut parts = name.split('/');
        let qualified = mode
            .name
            .namespace
            .segments()
            .iter()
            .copied()
            .chain(std::iter::once(mode.name.local))
            .all(|part| {
                parts
                    .next()
                    .is_some_and(|text| part.eq_ignore_ascii_case(text))
            })
            && parts.next().is_none();
        let builtin_alias = mode.name.namespace == crate::command_name::Namespace::CORE
            && (mode.name.local.eq_ignore_ascii_case(name)
                || mode
                    .name
                    .local
                    .strip_suffix("-mode")
                    .is_some_and(|short| short.eq_ignore_ascii_case(name)));
        !mode.is_special() && !mode.is_generated() && (qualified || builtin_alias)
    })
}

fn declaration(catalog: &Catalog, text: &str) -> Option<&'static MajorMode> {
    let mut found: Option<&'static MajorMode> = None;
    for item in text.split(';') {
        let Some((key, value)) = item.split_once(':') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("mode") {
            let mode = named(catalog, value)?;
            if found.is_some_and(|previous| !std::ptr::eq(previous, mode)) {
                return None;
            }
            found = Some(mode);
        }
    }
    found
}

fn cookie(catalog: &Catalog, head: &str) -> Option<&'static MajorMode> {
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
        declaration(catalog, body)
    } else {
        named(catalog, body)
    }
}

fn local_variables(catalog: &Catalog, tail: &str) -> Option<&'static MajorMode> {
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
        if let Some((key, name)) = value.split_once(':')
            && key.trim().eq_ignore_ascii_case("mode")
        {
            let selected = named(catalog, name)?;
            if mode.is_some_and(|previous| !std::ptr::eq(previous, selected)) {
                return None;
            }
            mode = Some(selected);
        }
    }
    None
}

/// The mode of the interpreter `command` names, as Emacs's
/// `interpreter-mode-alist`.
fn interpreter(catalog: &Catalog, command: &str) -> Option<&'static MajorMode> {
    let name = command.rsplit('/').next()?.trim_matches(['\'', '"']);
    catalog
        .packages_newest_first()
        .flat_map(|package| package.interpreters)
        .find(|interpreter| interpreter.matches(name))
        .map(|interpreter| interpreter.mode)
}

fn shebang(catalog: &Catalog, head: &str) -> Option<&'static MajorMode> {
    let line = head.lines().next()?.strip_prefix("#!")?.trim();
    let mut words = line.split_ascii_whitespace();
    let executable = words.next()?;
    if executable.rsplit('/').next()? != "env" {
        return interpreter(catalog, executable);
    }
    while let Some(word) = words.next() {
        match word {
            "-S" | "--split-string" | "-i" | "--ignore-environment" | "--" => continue,
            "-u" | "--unset" | "-C" | "--chdir" => {
                words.next()?;
            }
            _ if word.starts_with("--split-string=") => {
                return interpreter(catalog, word.trim_start_matches("--split-string="));
            }
            _ if word.starts_with('-') || word.contains('=') => continue,
            _ => return interpreter(catalog, word),
        }
    }
    None
}

fn magic(catalog: &Catalog, head: &str, filename: &MajorMode) -> Option<&'static MajorMode> {
    let head = head.trim_start_matches('\u{feff}').trim_start();
    catalog
        .packages_newest_first()
        .flat_map(|package| package.magic)
        .find(|magic| {
            (!magic.weak || filename.weak_content_detection)
                && magic.prefixes.iter().any(|prefix| head.starts_with(prefix))
        })
        .map(|magic| magic.mode)
}

/// Emacs's `magic-fallback-mode-alist`: when no file name rule matched, an
/// image or zip signature, an HTML document start or an XML declaration
/// picks the mode.
fn fallback_signature(
    catalog: &Catalog,
    prefix: &[u8],
    head: &str,
    filename: &'static MajorMode,
) -> Option<&'static MajorMode> {
    let xml = || {
        head.trim_start_matches('\u{feff}')
            .trim_start()
            .starts_with("<?xml")
    };
    catalog
        .packages_newest_first()
        .flat_map(|package| package.signatures)
        .filter(|signature| signature.after == filename)
        .find(|signature| match signature.signature {
            Signature::Prefix(bytes) => prefix.starts_with(bytes),
            Signature::Webp => {
                prefix.len() >= 12 && prefix.starts_with(b"RIFF") && &prefix[8..12] == b"WEBP"
            }
            Signature::HtmlStart => html_start(head),
            Signature::XmlDeclaration => xml(),
            Signature::XmlNotHtml => xml() && !html_start(head),
        })
        .map(|signature| signature.mode)
}

/// Whether `head` starts an HTML document: after an optional XML
/// declaration and comments, an HTML doctype or an `<html` element.
fn html_start(head: &str) -> bool {
    let mut rest = head.trim_start_matches('\u{feff}').trim_start();
    if rest.starts_with("<?xml")
        && let Some((_, after)) = rest.split_once("?>")
    {
        rest = after.trim_start();
    }
    while let Some(comment) = rest.strip_prefix("<!--") {
        let Some((_, after)) = comment.split_once("-->") else {
            return false;
        };
        rest = after.trim_start();
    }
    let starts = |tag: &str| {
        rest.get(..tag.len())
            .is_some_and(|text| text.eq_ignore_ascii_case(tag))
    };
    starts("<!doctype html") || starts("<html")
}

#[cfg(test)]
mod tests;
