//! Content detection: cookies, Local Variables, shebangs, magic and
//! fallback signatures over the fixture catalog.

use super::*;
use crate::loading::toggled_mode_for_resource;

fn mode_for_content(path: &Path, content: &str) -> &'static MajorMode {
    crate::test_fixtures::CATALOG.mode_for_content(path, content.as_bytes())
}
#[test]
fn precedence_and_registered_declarations_are_deterministic() {
    for (path, text, expected) in [
        (
            "script.rs",
            "#!/usr/bin/python3 -u\nprint(1)\n",
            &pere_lang::modes::PYTHON_MODE,
        ),
        (
            "script",
            "#!/usr/bin/env -S python3 -u\n",
            &pere_lang::modes::PYTHON_MODE,
        ),
        (
            "script",
            "#!/usr/bin/env A=b -u A bash -eu\n",
            &pere_lang::modes::BASH_MODE,
        ),
        (
            "script",
            "#!/usr/bin/env --split-string=\"python3 -u\"\n",
            &pere_lang::modes::PYTHON_MODE,
        ),
        (
            "script",
            "#!/usr/bin/not-python\n",
            &super::super::FUNDAMENTAL_MODE,
        ),
        (
            "script",
            "# -*- mode: rust; eval: (danger) -*-\n",
            &pere_lang::modes::RUST_MODE,
        ),
        (
            "script",
            "# -*- core/python-mode -*-\n",
            &pere_lang::modes::PYTHON_MODE,
        ),
        ("script", "# -*- sh -*-\n", &pere_lang::modes::BASH_MODE),
        (
            "script",
            "#!/bin/sh\n# -*- python -*-\n",
            &pere_lang::modes::PYTHON_MODE,
        ),
        (
            "script",
            "# -*- python -*-\n# Local Variables:\n# mode: rust\n# End:\n",
            &pere_lang::modes::PYTHON_MODE,
        ),
        (
            "script",
            "# Local Variables:\n# mode: rust\n# End:\n",
            &pere_lang::modes::RUST_MODE,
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
        ("script", "---\nanswer: 42\n", &pere_modes::modes::YAML_MODE),
        (
            "config.lock",
            "---\nkey: value\n",
            &pere_modes::modes::YAML_MODE,
        ),
        (
            "page.md",
            "---\ntitle: Page\n---\n",
            &super::super::MARKDOWN_MODE,
        ),
        (
            "script",
            "# Local Variables:\r\n# mode: rust\r\n# End:\r\n",
            &pere_lang::modes::RUST_MODE,
        ),
        ("script.rs", "fn main() {}\n", &pere_lang::modes::RUST_MODE),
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
            &pere_lang::modes::PYTHON_MODE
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
            toggled_mode_for_resource(
                &crate::test_fixtures::CATALOG,
                &super::super::FUNDAMENTAL_MODE,
                path,
                Some(&resource)
            )
            .unwrap(),
            &pere_lang::modes::PYTHON_MODE
        );
    });
    assert_eq!(allocations, 0);
    std::sync::Arc::get_mut(&mut resource).unwrap().mime = Some("rust".into());
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        assert_eq!(
            toggled_mode_for_resource(
                &crate::test_fixtures::CATALOG,
                &super::super::FUNDAMENTAL_MODE,
                path,
                Some(&resource)
            )
            .unwrap(),
            &pere_lang::modes::RUST_MODE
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
        crate::test_fixtures::CATALOG.mode_for_content(Path::new("script"), &bytes),
        &pere_lang::modes::PYTHON_MODE
    );
    let text = format!(
        "{}\n# Local Variables:\n# mode: rust\n# End:\n",
        "界".repeat(PROBE_BYTES)
    );
    assert_eq!(
        crate::test_fixtures::CATALOG.mode_for_content(Path::new("script"), text.as_bytes()),
        &pere_lang::modes::RUST_MODE
    );
}

#[test]
fn license_extensions_retain_text_capabilities() {
    let markdown = "# License\n\n[terms](https://example.org)\n";
    let mode = mode_for_content(Path::new("LICENSE.md"), markdown);
    assert_eq!(mode, &super::super::MARKDOWN_MODE);
    let document = OutlineDocument::from_source(mode, markdown, Path::new("LICENSE.md"));
    assert_eq!(document.anchor_line("#license"), Some(1));
    assert!(
        mode.prepare(markdown, Some(Path::new("LICENSE.md")))
            .contains("[[https://example.org][terms]]")
    );
    assert_eq!(
        mode_for_content(Path::new("LICENSE.txt"), "terms\n"),
        &super::super::TEXT_MODE
    );
    assert!(super::super::TEXT_MODE.comment_links().is_some());
}

#[test]
fn emacs_interpreters_select_their_modes() {
    for (text, expected) in [
        ("#!/bin/csh -f\n", &pere_lang::modes::BASH_MODE),
        ("#!/usr/bin/env tcsh\n", &pere_lang::modes::BASH_MODE),
        ("#!/bin/mksh\n", &pere_lang::modes::BASH_MODE),
        ("#!/usr/bin/make -f\n", &pere_modes::modes::MAKEFILE_MODE),
        (
            "#!/usr/bin/env -S emacs --script\n",
            &pere_lang::modes::EMACS_LISP_MODE,
        ),
        ("#!/usr/bin/gjs\n", &pere_lang::modes::JS_MODE),
    ] {
        assert_eq!(
            mode_for_content(Path::new("script"), text),
            expected,
            "{text}"
        );
    }
}

#[test]
fn signatures_pick_a_mode_only_when_no_name_rule_matched() {
    let catalog = &crate::test_fixtures::CATALOG;
    for (name, bytes, expected) in [
        (
            "photo",
            b"\x89PNG\r\n\x1a\n\0\0".as_slice(),
            &pere_modes::modes::IMAGE_MODE,
        ),
        ("photo", b"\xff\xd8\xff\xe0", &pere_modes::modes::IMAGE_MODE),
        ("anim", b"GIF89a", &pere_modes::modes::IMAGE_MODE),
        (
            "pic",
            b"RIFF\0\0\0\0WEBPVP8 ",
            &pere_modes::modes::IMAGE_MODE,
        ),
        ("bundle", b"PK\x03\x04", &pere_modes::modes::ARCHIVE_MODE),
        (
            "page",
            b"<!DOCTYPE html>\n<p>",
            &pere_modes::modes::HTML_MODE,
        ),
        (
            "page",
            b"<?xml version=\"1.0\"?>\n<!-- c -->\n<HTML>",
            &pere_modes::modes::HTML_MODE,
        ),
        // A name rule wins over a signature.
        ("notes.txt", b"<html>", &super::super::TEXT_MODE),
        (
            "photo.rs",
            b"\x89PNG\r\n\x1a\n",
            &pere_lang::modes::RUST_MODE,
        ),
        // Not a signature.
        ("plain", b"PK is a word", &super::super::FUNDAMENTAL_MODE),
        ("plain", b"<!-- unclosed", &super::super::FUNDAMENTAL_MODE),
    ] {
        assert_eq!(
            catalog.mode_for_content(Path::new(name), bytes),
            expected,
            "{name}"
        );
    }
}

#[test]
fn language_interpreters_and_xml_declarations_select_their_modes() {
    for (text, expected) in [
        ("#!/usr/bin/env ruby\n", &pere_modes::modes::RUBY_MODE),
        ("#!/usr/bin/ruby3.2 -w\n", &pere_modes::modes::RUBY_MODE),
        ("#!/usr/bin/perl -w\n", &pere_modes::modes::PERL_MODE),
        ("#!/usr/bin/env php\n", &pere_modes::modes::PHP_MODE),
        ("#!/usr/bin/env lua5.4\n", &pere_modes::modes::LUA_MODE),
        ("#!/usr/bin/awk -f\n", &pere_modes::modes::AWK_MODE),
        ("#!/usr/bin/env tclsh\n", &pere_modes::modes::TCL_MODE),
        ("#!/usr/bin/env fish\n", &pere_modes::modes::FISH_MODE),
        ("#!/usr/bin/env Rscript\n", &pere_modes::modes::R_MODE),
        ("#!/usr/bin/env rubyx\n", &super::super::FUNDAMENTAL_MODE),
        (
            "<?xml version=\"1.0\"?>\n<root/>\n",
            &pere_modes::modes::XML_MODE,
        ),
    ] {
        assert_eq!(
            mode_for_content(Path::new("script"), text),
            expected,
            "{text}"
        );
    }
    // A configuration name with XML content, as Emacs's conf-mode-maybe.
    assert_eq!(
        mode_for_content(Path::new("web.config"), "<?xml version=\"1.0\"?>\n<c/>\n"),
        &pere_modes::modes::XML_MODE
    );
    assert_eq!(
        mode_for_content(Path::new("web.config"), "key = value\n"),
        &pere_modes::modes::CONF_MODE
    );
}

#[test]
fn uv_shebangs_select_python_mode_exactly() {
    for (text, expected) in [
        (
            "#!/usr/bin/env -S uv run --script\n",
            &pere_lang::modes::PYTHON_MODE,
        ),
        (
            "#!/usr/bin/env -S uv run --quiet --script\n",
            &pere_lang::modes::PYTHON_MODE,
        ),
        (
            "#!/usr/bin/env --split-string=\"uv run --script\"\n",
            &pere_lang::modes::PYTHON_MODE,
        ),
        (
            "#!/usr/bin/uv run --script\n",
            &pere_lang::modes::PYTHON_MODE,
        ),
        ("#!/usr/bin/env uvx\n", &super::super::FUNDAMENTAL_MODE),
    ] {
        assert_eq!(
            mode_for_content(Path::new("script"), text),
            expected,
            "{text}"
        );
    }
}
