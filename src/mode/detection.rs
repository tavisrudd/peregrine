//! Bounded, data-only automatic mode selection over an already loaded snapshot.
use super::{Catalog, MajorMode};
use std::path::Path;

const PROBE_BYTES: usize = 4096;

#[cfg(test)]
fn mode_for_content(path: &Path, content: &str) -> &'static MajorMode {
    mode_for_bytes(&Catalog::BUILTIN, path, content.as_bytes())
}

pub(super) fn mode_for_bytes(catalog: &Catalog, path: &Path, content: &[u8]) -> &'static MajorMode {
    let filename = catalog.mode_for(path);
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
    cookie(catalog, head)
        .or_else(|| local_variables(catalog, tail))
        .or_else(|| shebang(head))
        .or_else(|| magic(head, filename))
        .or_else(|| fallback_signature(prefix, head, filename))
        .unwrap_or(filename)
}

fn named(catalog: &Catalog, name: &str) -> Option<&'static MajorMode> {
    let name = name.trim().strip_prefix("core/").unwrap_or(name.trim());
    if matches!(name, "sh" | "sh-mode" | "shell" | "shell-mode") {
        return Some(&super::BASH_MODE);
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

fn interpreter(command: &str) -> Option<&'static MajorMode> {
    let name = command.rsplit('/').next()?.trim_matches(['\'', '"']);
    // An interpreter name with an optional version, such as `python3.12`.
    let versioned = |base: &str| {
        name.strip_prefix(base).is_some_and(|version| {
            version
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'.' | b'-'))
        })
    };
    if versioned("python") {
        Some(&super::PYTHON_MODE)
    } else if versioned("ruby") || versioned("jruby") || name == "rbx" {
        Some(&super::RUBY_MODE)
    } else if versioned("perl") || name == "miniperl" {
        Some(&super::PERL_MODE)
    } else if versioned("php") {
        Some(&super::PHP_MODE)
    } else if versioned("lua") || name == "luajit" {
        Some(&super::LUA_MODE)
    } else {
        match name {
            "sh" | "sh5" | "bash" | "bash2" | "rbash" | "dash" | "ash" | "csh" | "jsh" | "ksh"
            | "wsh" | "zsh" | "mksh" | "dtksh" | "pdksh" | "wksh" | "es" | "tcsh" | "itcsh"
            | "oash" | "rc" | "rpm" => Some(&super::BASH_MODE),
            "node" | "nodejs" | "gjs" | "rhino" => Some(&super::JS_MODE),
            "make" => Some(&super::MAKEFILE_MODE),
            "awk" | "gawk" | "nawk" | "mawk" => Some(&super::AWK_MODE),
            "wish" | "wishx" | "tcl" | "tclsh" | "expect" => Some(&super::TCL_MODE),
            "guile" | "scm" => Some(&super::SCHEME_MODE),
            "clisp" | "sbcl" => Some(&super::LISP_MODE),
            "fish" => Some(&super::FISH_MODE),
            "pwsh" => Some(&super::POWERSHELL_MODE),
            "Rscript" => Some(&super::R_MODE),
            "julia" => Some(&super::JULIA_MODE),
            "elixir" => Some(&super::ELIXIR_MODE),
            "escript" => Some(&super::ERLANG_MODE),
            "groovy" => Some(&super::GROOVY_MODE),
            "crystal" => Some(&super::CRYSTAL_MODE),
            "emacs" => Some(&super::EMACS_LISP_MODE),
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
    let ambiguous = filename.weak_content_detection;
    if head.starts_with("%YAML ")
        || ambiguous && (head.starts_with("---\n") || head.starts_with("---\r\n"))
    {
        Some(&super::YAML_MODE)
    } else {
        None
    }
}

/// Emacs's `magic-fallback-mode-alist`: when no file name rule matched, an
/// image or zip signature, an HTML document start or an XML declaration
/// picks the mode.
fn fallback_signature(
    prefix: &[u8],
    head: &str,
    filename: &MajorMode,
) -> Option<&'static MajorMode> {
    // Emacs's `conf-mode-maybe`: XML under a configuration name is XML.
    let xml = head
        .trim_start_matches('\u{feff}')
        .trim_start()
        .starts_with("<?xml");
    if std::ptr::eq(filename, &super::CONF_MODE) {
        return (xml && !html_start(head)).then_some(&super::XML_MODE);
    }
    if !std::ptr::eq(filename, &super::FUNDAMENTAL_MODE) {
        return None;
    }
    const IMAGES: &[&[u8]] = &[
        b"\x89PNG\r\n\x1a\n",
        b"\xff\xd8\xff",
        b"GIF87a",
        b"GIF89a",
        b"II*\0",
        b"MM\0*",
    ];
    let webp = prefix.len() >= 12 && prefix.starts_with(b"RIFF") && &prefix[8..12] == b"WEBP";
    if webp || IMAGES.iter().any(|signature| prefix.starts_with(signature)) {
        Some(&super::IMAGE_MODE)
    } else if prefix.starts_with(b"PK\x03\x04") || prefix.starts_with(b"PK\x05\x06") {
        Some(&super::ARCHIVE_MODE)
    } else if html_start(head) {
        Some(&super::HTML_MODE)
    } else if xml {
        Some(&super::XML_MODE)
    } else {
        None
    }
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
