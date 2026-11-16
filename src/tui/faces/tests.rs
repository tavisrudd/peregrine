use super::*;
use crate::mode::{base_faces::*, directory_faces::*, lang_faces::*, org_faces::*};

#[test]
fn damage_blends_light_dark_and_indexed_backgrounds() {
    for base in [[240, 240, 240], [12, 19, 27]] {
        assert_eq!(damage_background(Some(base), None, false, 0.0), base);
        let red = damage_background(Some(base), None, false, 1.0);
        assert!(red[0] > red[1] && red[0] > red[2]);
        assert!(red.iter().zip(base).all(|(a, b)| a.abs_diff(b) < 45));
        let green = damage_background(Some(base), None, true, 1.0);
        assert!(green[1] > green[0] && green[1] > green[2]);
    }
    assert_eq!(damage_background(None, Some(16), false, 0.0), [0, 0, 0]);
    assert_eq!(
        damage_background(None, Some(231), false, 0.0),
        [255, 255, 255]
    );
    assert_eq!(damage_background(None, Some(196), false, 0.0), [255, 0, 0]);
    assert_eq!(
        damage_background(None, Some(255), false, 0.0),
        [238, 238, 238]
    );
}

#[test]
fn directory_prompt_has_independent_name_and_shared_minibuffer_defaults() {
    assert_ne!(DIRECTORY_SEARCH_PROMPT.name(), SEARCH_PROMPT.name());
    assert_eq!(
        DIRECTORY_SEARCH_PROMPT.default_style(),
        SEARCH_PROMPT.default_style()
    );
}

fn theme(name: &str, faces: &[(FaceId, FaceAttributes)]) -> Theme {
    Theme {
        name: name.to_owned(),
        faces: faces.to_vec(),
        settings: ThemeSettings::default(),
    }
}

#[test]
fn default_sgr_strings_are_the_renderers_historic_literals() {
    let theme = default_theme();
    let ansi = |face: FaceId| theme.specs[face.0 as usize].ansi;
    assert_eq!(ansi(ORG_LEVEL_1), "\x1b[1;38;2;175;215;255m");
    assert_eq!(ansi(ORG_LEVEL_2), "\x1b[38;2;197;123;219m");
    assert_eq!(ansi(LINK), "\x1b[1;4;38;2;81;175;239m");
    assert_eq!(theme.link_continuation, "\x1b[4;1;38;2;81;175;239m");
    assert_eq!(ansi(BOLD), "\x1b[1m");
    assert_eq!(ansi(ORG_BLOCK), "\x1b[48;2;26;29;36m");
    assert_eq!(
        ansi(SEARCH_MATCH),
        "\x1b[1;38;2;223;223;223;48;2;56;122;167m"
    );
}

#[test]
fn names_are_unique_kebab_case_and_documented() {
    let mut seen = std::collections::HashSet::new();
    for face in FaceId::all() {
        let name = face.name();
        assert!(seen.insert(name), "{name} twice");
        assert!(
            name.bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'),
            "{name}"
        );
        assert!(!face.doc().trim().is_empty(), "{name}");
        assert_eq!(current().layout.named(name), Some(face));
    }
    assert_eq!(level(0), ORG_LEVEL_1);
    assert_eq!(level(3), ORG_LEVEL_3);
    assert_eq!(level(12), ORG_LEVEL_8);
}

#[test]
fn later_overlays_win_and_unspecified_attributes_fall_through() {
    let blue = FaceAttributes {
        fg: Some(Some([0, 0, 255])),
        attrs_mask: Face::ITALIC,
        attrs: Face::ITALIC,
        ..FaceAttributes::default()
    };
    let red_not_bold = FaceAttributes {
        fg: Some(Some([255, 0, 0])),
        attrs_mask: Face::BOLD,
        ..FaceAttributes::default()
    };
    let under = theme("under", &[(ORG_LEVEL_1, blue), (ORG_TAG, blue)]);
    let over = theme("over", &[(ORG_LEVEL_1, red_not_bold)]);
    let styles = composite(&[&under, &over]);
    // The top overlay's foreground and bold; the lower one's italic.
    assert_eq!(
        styles[ORG_LEVEL_1.0 as usize],
        FaceStyle {
            fg: Some([255, 0, 0]),
            bg: None,
            attrs: Face::ITALIC,
        }
    );
    // Only the lower overlay names this face: its fg, the default's rest.
    assert_eq!(
        styles[ORG_TAG.0 as usize],
        FaceStyle {
            fg: Some([0, 0, 255]),
            bg: None,
            attrs: Face::ITALIC,
        }
    );
    // No overlay names this one: the default.
    assert_eq!(styles[LINK.0 as usize], LINK.default_style());
    // A default background cleared by an overlay.
    let clear = theme(
        "clear",
        &[(
            ORG_BLOCK,
            FaceAttributes {
                bg: Some(None),
                ..FaceAttributes::default()
            },
        )],
    );
    assert_eq!(composite(&[&clear])[ORG_BLOCK.0 as usize].bg, None);
}

#[test]
fn tables_are_interned_by_content_with_their_own_generation() {
    let a = theme(
        "a",
        &[(
            ORG_LEVEL_7,
            FaceAttributes {
                fg: Some(Some([1, 2, 3])),
                ..FaceAttributes::default()
            },
        )],
    );
    let first = intern(
        &current().layout,
        composite(&[&a]),
        ThemeSettings::default(),
        Vec::new(),
    );
    let again = intern(
        &current().layout,
        composite(&[&a]),
        ThemeSettings::default(),
        Vec::new(),
    );
    assert!(std::ptr::eq(first, again));
    assert_ne!(first.generation, 0);
    // An empty overlay is the default theme itself.
    assert_eq!(
        intern(
            &current().layout,
            composite(&[&Theme::default()]),
            ThemeSettings::default(),
            Vec::new()
        )
        .generation,
        0
    );
    // The overlay's colour over the face's own weight.
    let overlaid = FaceStyle {
        fg: Some([1, 2, 3]),
        ..ORG_LEVEL_7.default_style()
    };
    assert_eq!(first.specs[ORG_LEVEL_7.0 as usize].ansi, overlaid.sgr());
}

#[test]
fn a_link_continuation_always_differs_from_the_link() {
    for style in [
        LINK.default_style(),
        fg(1, 2, 3),
        fg(1, 2, 3).bold(),
        attrs(Face::UNDERLINE),
        fg(1, 2, 3).bg(4, 5, 6),
    ] {
        let continuation = link_continuation_sgr(style.sgr_groups());
        assert_ne!(continuation, style.sgr());
        assert!(continuation.starts_with("\x1b["), "{continuation:?}");
    }
}

#[test]
fn a_link_face_that_sets_nothing_still_marks_links() {
    let none = FaceAttributes {
        fg: Some(None),
        attrs_mask: Face::BOLD | Face::UNDERLINE,
        ..FaceAttributes::default()
    };
    let styles = composite(&[&theme("plain", &[(LINK, none)])]);
    let table = ResolvedTheme::build(
        current().layout.clone(),
        styles,
        ThemeSettings::default(),
        99,
    );
    assert_eq!(table.specs[LINK.0 as usize].ansi, "\x1b[24m");
    assert_eq!(table.link_continuation, "\x1b[24;24m");
}

#[test]
fn faces_file_overrides_and_reports_each_problem_once() {
    let text = r##"
active = ["pastel", "missing"]

[faces]
link = { fg = "#7aa2f7", underline = true }
org-levl-1 = { fg = "#fff" }
org-tag = { fg = "blue", sparkle = true, bold = "yes" }

[themes.pastel]
org-level-1 = { fg = "#abc", bold = false }
org-level-8 = { bg = "default", italic = true }
"##;
    let (file, problems) = parse_faces_file(text);
    assert_eq!(file.active, ["pastel"]);
    let stack = ThemeStack {
        base: None,
        overlays: file.active.clone(),
    }
    .layers(&file);
    assert_eq!(stack.len(), 2);
    let styles = composite(&stack);
    assert_eq!(
        styles[ORG_LEVEL_1.0 as usize],
        FaceStyle {
            fg: Some([0xaa, 0xbb, 0xcc]),
            bg: None,
            attrs: 0,
        }
    );
    assert_eq!(
        styles[ORG_LEVEL_8.0 as usize].attrs,
        ORG_LEVEL_8.default_style().attrs | Face::ITALIC
    );
    assert_eq!(
        styles[LINK.0 as usize],
        FaceStyle {
            fg: Some([0x7a, 0xa2, 0xf7]),
            bg: None,
            attrs: LINK.default_style().attrs | Face::UNDERLINE,
        }
    );
    // The bad fields are skipped; the face keeps its default.
    assert_eq!(styles[ORG_TAG.0 as usize], ORG_TAG.default_style());
    let joined = problems.join("\n");
    assert_eq!(problems.len(), 5, "{joined}");
    for expected in [
        "active: no theme named missing",
        "faces: unknown face org-levl-1",
        "faces: org-tag.fg: bad colour \"blue\"",
        "faces: org-tag.sparkle: unknown attribute",
        "faces: org-tag.bold: expected true or false",
    ] {
        assert!(joined.contains(expected), "{expected} in {joined}");
    }
    let (_, problems) = parse_faces_file("org-level-1 = ");
    assert!(problems[0].starts_with("not valid TOML"), "{problems:?}");
    let (_, problems) = parse_faces_file("org-level-1 = { fg = \"#fff\" }");
    assert!(problems[0].contains("unknown key"), "{problems:?}");
}

#[test]
fn the_topmost_theme_that_sets_a_syntax_theme_wins() {
    let text = r##"
[themes.cool]
syntax-theme = "Nord"
org-level-1 = { fg = "#88c0d0" }

[themes.warm]
syntax-theme = "gruvbox-dark"

[themes.faces-only]
org-tag = { fg = "#123456" }
"##;
    let (file, problems) = parse_faces_file(text);
    assert!(problems.is_empty(), "{problems:?}");
    let syntax_of = |base: Option<&str>, overlays: &[&str]| {
        let stack = ThemeStack {
            base: base.map(str::to_owned),
            overlays: overlays.iter().map(|name| (*name).to_owned()).collect(),
        };
        activate_stack(&file, &stack);
        settings().syntax_theme.map(SyntaxTheme::name)
    };
    assert_eq!(syntax_of(None, &[]), None, "the default keeps bat's own");
    assert_eq!(syntax_of(Some("cool"), &[]), Some("Nord"));
    let cool = generation();
    // An overlay without a syntax theme leaves the base's.
    assert_eq!(syntax_of(Some("cool"), &["faces-only"]), Some("Nord"));
    // The topmost that names one wins.
    assert_eq!(syntax_of(Some("cool"), &["warm"]), Some("gruvbox-dark"));
    assert_eq!(syntax_of(Some("warm"), &["cool"]), Some("Nord"));
    // Same faces, another syntax theme: its own table and generation.
    let (warm_base, _) = parse_faces_file(
        &text.replace("syntax-theme = \"Nord\"", "syntax-theme = \"gruvbox-dark\""),
    );
    activate_stack(&warm_base, &ThemeStack::default().with_base(Some("cool")));
    assert_ne!(generation(), cool);
    assert_eq!(
        settings().syntax_theme.map(SyntaxTheme::name),
        Some("gruvbox-dark")
    );
    // A theme loads once: both files share the one Nord.
    assert_eq!(
        file.themes["cool"].settings.syntax_theme,
        parse_faces_file(text).0.themes["cool"]
            .settings
            .syntax_theme
    );
}

/// The palette themes are rejected by name; loading every bat theme
/// shows the names are exactly the themes with palette colours.
#[test]
fn bats_palette_themes_are_the_ones_named() {
    let bat = bat::assets::HighlightingAssets::from_binary();
    let palette =
        |colour: Option<syntect::highlighting::Color>| colour.is_some_and(|colour| colour.a == 0);
    let found: Vec<&str> =
        bat.themes()
            .filter(|name| {
                let theme = bat.get_theme(name);
                palette(theme.settings.foreground)
                    || theme.scopes.iter().any(|item| {
                        palette(item.style.foreground) || palette(item.style.background)
                    })
            })
            .collect();
    assert_eq!(found, PALETTE_THEMES);
}

#[test]
fn a_bad_syntax_theme_is_reported_and_leaves_the_layer_below() {
    let text = r##"
[themes.typo]
syntax-theme = "Nordd"
org-level-1 = { fg = "#88c0d0" }

[themes.palette]
syntax-theme = "ansi"

[themes.number]
syntax-theme = 3
"##;
    let (file, problems) = parse_faces_file(text);
    let joined = problems.join("\n");
    assert_eq!(problems.len(), 3, "{joined}");
    for expected in [
        "typo: syntax-theme: no bat syntax theme named \"Nordd\" (bat has ",
        "palette: syntax-theme: \"ansi\" uses the terminal's palette",
        "number: syntax-theme: expected a bat theme name",
    ] {
        assert!(joined.contains(expected), "{expected} in {joined}");
    }
    // The list names the themes there are.
    assert!(joined.contains("Nord, "), "{joined}");
    // The rest of the theme still applies.
    let typo = &file.themes["typo"];
    assert_eq!(typo.settings.syntax_theme, None);
    assert_eq!(typo.faces.len(), 1);
}

#[test]
fn colours_parse_as_hex_or_default() {
    assert_eq!(parse_colour("#51afef"), Some(Some([0x51, 0xaf, 0xef])));
    assert_eq!(parse_colour("#fff"), Some(Some([255, 255, 255])));
    assert_eq!(parse_colour("default"), Some(None));
    for bad in ["51afef", "#51afe", "#ggg", "red", "#+1+2+3", ""] {
        assert_eq!(parse_colour(bad), None, "{bad}");
    }
}

/// Every colour is a face: production code outside this table names no
/// truecolour, 256-colour or basic SGR colour and no RGB triple.
#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "source scans require the build checkout"
)]
#[test]
fn only_the_face_table_names_colours() {
    let colour = regex::Regex::new(concat!(
        r"[34]8;[25];\d",
        r"|\\x1b\[(?:\d+;)*(?:3[0-7]|4[0-7]|9[0-7]|10[0-7])m",
        r"|\[\s*\d{1,3}\s*,\s*\d{1,3}\s*,\s*\d{1,3}\s*\]",
    ))
    .unwrap();
    let sources = crate::test_fixtures::sources();
    assert!(sources.len() > 10, "found {}", sources.len());
    let skipped = [
        // The table itself.
        "src/tui/faces.rs",
        // bat's syntax colours, which faces do not set.
        "src/tui/source_view/typed_syntax.rs",
    ];
    let mut found = Vec::new();
    for (path, text) in sources {
        if skipped.contains(path) || crate::test_fixtures::is_test_only_source(path) {
            continue;
        }
        let production = crate::test_fixtures::production_part(text);
        for (index, line) in production.lines().enumerate() {
            if colour.is_match(line) {
                found.push(format!("{path}:{}: {}", index + 1, line.trim()));
            }
        }
    }
    assert!(
        found.is_empty(),
        "colours outside src/tui/faces.rs; add a face instead:\n{}",
        found.join("\n")
    );
}

/// Every quarter millisecond from the budget to a 30fps frame.
fn slow_slots() -> impl Iterator<Item = u64> {
    (8000..=33_000).step_by(250)
}

#[test]
fn latency_gradient_blends_between_its_points() {
    activate(&[]);
    let theme = current();
    let colour = |face: FaceId| theme.specs[face.0 as usize].fg.unwrap();
    // The points keep their own named faces.
    for (us, face) in STATS_TABLE_SLOW.points {
        assert_eq!(stats_table_duration(u64::from(*us)), *face);
    }
    // Below the budget the green ramp is unchanged; at and above a
    // frame, the last point.
    assert_eq!(stats_table_duration(0), STATS_TABLE_FAST_00);
    assert_eq!(stats_table_duration(7999), STATS_TABLE_FAST_15);
    assert_eq!(stats_table_duration(1_000_000), STATS_TABLE_OVER_FRAME);
    assert_ne!(stats_table_duration(32_999), STATS_TABLE_OVER_FRAME);
    // A step's face holds until the next step.
    assert_eq!(stats_table_duration(16_600), stats_table_duration(16_500));
    let mut previous: Option<[u8; 3]> = None;
    for pair in STATS_TABLE_SLOW.points.windows(2) {
        let [(from, below), (to, above)] = [pair[0], pair[1]];
        let (start, end) = (to_oklab(colour(below)), to_oklab(colour(above)));
        let mut last = start;
        for us in (from..=to).step_by(250) {
            let face = stats_table_duration(u64::from(us));
            assert!(STATS_TABLE_SLOW.contains(face) && is_stats_table_duration(face));
            let rgb = colour(face);
            if us != from {
                assert_ne!(Some(rgb), previous, "{us} µs repeats the colour before");
            }
            previous = Some(rgb);
            // Each Oklab channel moves monotonically from the point
            // below to the one above, never past either (rounding to
            // sRGB allows a hair of slack).
            let here = to_oklab(rgb);
            for channel in 0..3 {
                let rising = end[channel] >= start[channel];
                let (low, high) = if rising {
                    (start[channel], end[channel])
                } else {
                    (end[channel], start[channel])
                };
                let value = here[channel];
                assert!(value > low - 2e-3 && value < high + 2e-3, "{us} µs");
                let moved = value - last[channel];
                assert!(if rising { moved > -2e-3 } else { moved < 2e-3 }, "{us} µs");
            }
            last = here;
        }
    }
    let distinct: std::collections::HashSet<_> = slow_slots().map(stats_table_duration).collect();
    assert_eq!(distinct.len(), slow_slots().count());
}

#[test]
fn a_theme_moves_the_latency_blend_with_its_point() {
    activate(&[]);
    let fg = |us: u64| stats_table_duration(us).fg.unwrap();
    let before: Vec<_> = slow_slots().map(fg).collect();
    let (file, problems) =
        parse_faces_file("[faces]\nstats-table-slow-17ms = { fg = \"#ff00ff\" }\n");
    assert!(problems.is_empty(), "{problems:?}");
    activate_stack(&file, &ThemeStack::default());
    let after: Vec<_> = slow_slots().map(fg).collect();
    assert_eq!(fg(17_000), [255, 0, 255]);
    for ((us, before), after) in slow_slots().zip(before).zip(after) {
        // The blend changes on both sides of the point; the curve's
        // slopes reach one point further each way, and no further.
        if us > 16_000 && us < 25_000 {
            assert_ne!(before, after, "{us} µs");
        } else if us <= 14_000 || us >= 33_000 {
            assert_eq!(before, after, "{us} µs");
        }
    }
    activate(&[]);
}

#[test]
fn latency_faces_resolve_without_allocating() {
    activate(&[]);
    let (sum, allocations) = crate::alloc_count::count_allocations(|| {
        (0..40_000u64)
            .step_by(7)
            .map(|us| {
                let face = stats_table_duration(std::hint::black_box(us));
                u64::from(face.fg.map_or_default(|[r, g, b]| r ^ g ^ b)) + face.ansi.len() as u64
            })
            .sum::<u64>()
    });
    assert!(sum > 0);
    assert_eq!(allocations, 0);
}

#[test]
fn inheriting_faces_declare_their_resolved_defaults() {
    let resolved = composite(&[]);
    for &(child, _, _) in INHERITS {
        assert_eq!(
            child.default_style(),
            resolved[child.0 as usize],
            "{}",
            child.name()
        );
    }
    let directory = resolved[DIRECTORY_ENTRY_DIRECTORY.id().0 as usize];
    assert_eq!(directory.attrs & Face::UNDERLINE, 0);
    assert_ne!(directory.attrs & Face::BOLD, 0);
}

#[test]
fn a_theme_restyles_listing_faces_through_their_parent_or_alone() {
    let red = FaceAttributes {
        fg: Some(Some([200, 30, 30])),
        ..SAME
    };
    let green = FaceAttributes {
        fg: Some(Some([30, 200, 30])),
        ..SAME
    };
    // A parent's colour reaches an entry that keeps the parent's colour.
    let parent = Theme {
        name: "parent".to_owned(),
        faces: vec![(MODELINE_ICON_RUST.id(), red)],
        settings: ThemeSettings::default(),
    };
    let styles = composite(&[&parent]);
    assert_eq!(
        styles[DIRECTORY_ENTRY_RUST.id().0 as usize].fg,
        Some([200, 30, 30])
    );
    // The listing face alone changes only the listing.
    let child = Theme {
        name: "child".to_owned(),
        faces: vec![(DIRECTORY_ENTRY_RUST.id(), green)],
        settings: ThemeSettings::default(),
    };
    let styles = composite(&[&parent, &child]);
    assert_eq!(
        styles[DIRECTORY_ENTRY_RUST.id().0 as usize].fg,
        Some([30, 200, 30])
    );
    assert_eq!(
        styles[MODELINE_ICON_RUST.id().0 as usize].fg,
        Some([200, 30, 30])
    );
}

#[test]
fn directory_matches_shade_names_and_follow_lazy_highlight() {
    let underline = FaceAttributes {
        attrs_mask: Face::UNDERLINE,
        attrs: Face::UNDERLINE,
        ..SAME
    };
    let theme = Theme {
        name: "underlined matches".to_owned(),
        faces: vec![(SEARCH_MATCH, underline)],
        settings: ThemeSettings::default(),
    };
    for styles in [composite(&[]), composite(&[&theme])] {
        let face = styles[DIRECTORY_SEARCH_MATCH.0 as usize];
        assert_eq!((face.fg, face.bg), (None, Some([60, 60, 60])));
        assert_eq!(face.attrs & Face::BOLD, 0);
    }
    // The parent's other attributes reach the directory face.
    let styles = composite(&[&theme]);
    assert_ne!(
        styles[DIRECTORY_SEARCH_MATCH.0 as usize].attrs & Face::UNDERLINE,
        0
    );
    // Contrast with every listing colour, as WCAG computes it.
    let luminance = |[r, g, b]: [u8; 3]| {
        let channel = |c: u8| {
            let c = f64::from(c) / 255.0;
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
    };
    let shade = luminance([60, 60, 60]);
    for face in [
        DIRECTORY_ENTRY_DIRECTORY,
        DIRECTORY_ENTRY_ORG,
        DIRECTORY_ENTRY_MARKDOWN,
        DIRECTORY_ENTRY_RUST,
        DIRECTORY_ENTRY_PYTHON,
        DIRECTORY_ENTRY_JAVASCRIPT,
        DIRECTORY_ENTRY_TYPESCRIPT,
        DIRECTORY_ENTRY_JSON,
        DIRECTORY_ENTRY_TOML,
        DIRECTORY_ENTRY_ELISP,
        DIRECTORY_ENTRY_OTHER,
        DIRECTORY_ENTRY_GO,
        DIRECTORY_ENTRY_C,
        DIRECTORY_ENTRY_BASH,
        DIRECTORY_ENTRY_NIX,
        DIRECTORY_ENTRY_MAKEFILE,
        DIRECTORY_ENTRY_LOCK,
        DIRECTORY_ENTRY_LICENSE,
        DIRECTORY_ENTRY_IMAGE,
        DIRECTORY_ENTRY_ARCHIVE,
        DIRECTORY_ENTRY_PDF,
        DIRECTORY_ENTRY_DOCKERFILE,
        DIRECTORY_ENTRY_CSS,
        DIRECTORY_ENTRY_HTML,
        DIRECTORY_ENTRY_CPP,
        DIRECTORY_ENTRY_XML,
        DIRECTORY_ENTRY_PERL,
        DIRECTORY_ENTRY_RUBY,
        DIRECTORY_ENTRY_LUA,
        DIRECTORY_ENTRY_PHP,
        DIRECTORY_ENTRY_JAVA,
        DIRECTORY_ENTRY_CSHARP,
        DIRECTORY_ENTRY_ELIXIR,
        DIRECTORY_ENTRY_ZIG,
        DIRECTORY_ENTRY_KOTLIN,
        DIRECTORY_ENTRY_SWIFT,
        DIRECTORY_ENTRY_SCALA,
        DIRECTORY_ENTRY_DART,
    ] {
        let face = face.id();
        let ratio = (luminance(styles[face.0 as usize].fg.unwrap()) + 0.05) / (shade + 0.05);
        assert!(ratio >= 3.0, "{} contrast {ratio:.2}", face.name());
    }
}

#[test]
fn listing_entries_stand_apart_from_directories() {
    let resolved = composite(&[]);
    let [r, g, b] = resolved[DIRECTORY_ENTRY_DIRECTORY.id().0 as usize]
        .fg
        .unwrap();
    for face in [
        DIRECTORY_ENTRY_MARKDOWN,
        DIRECTORY_ENTRY_PYTHON,
        DIRECTORY_ENTRY_TYPESCRIPT,
    ] {
        let face = face.id();
        let [fr, fg, fb] = resolved[face.0 as usize].fg.unwrap();
        let distance = (i32::from(fr) - i32::from(r)).abs()
            + (i32::from(fg) - i32::from(g)).abs()
            + (i32::from(fb) - i32::from(b)).abs();
        assert!(
            distance >= 90,
            "{} is {distance} from directories",
            face.name()
        );
    }
    let icon = crate::mode::listing_icon(std::path::Path::new("README.md"), false);
    assert_eq!(icon.face, DIRECTORY_ENTRY_MARKDOWN);
    let directory = crate::mode::listing_icon(std::path::Path::new("src"), true);
    assert_eq!(directory.face, DIRECTORY_ENTRY_DIRECTORY);
}

#[test]
fn the_readme_lists_every_face() {
    let (_, readme) = crate::test_fixtures::fixture!("README.md");
    let readme = std::str::from_utf8(readme).unwrap();
    for face in FaceId::all() {
        let (name, doc) = (face.name(), face.doc());
        let row = readme
            .lines()
            .find(|line| line.starts_with(&format!("| `{name}` ")))
            .unwrap_or_else(|| panic!("README has no row for face {name}"));
        assert!(
            row.contains(doc),
            "README row for {name} should say {doc:?}: {row}"
        );
    }
}

#[test]
fn resolved_face_dump_preserves_named_theme_overrides() {
    let (file, problems) = parse_faces_file(
        "[faces]\nmode-line-icon-rust = { fg = \"#123456\", bold = true }\n\
         directory-entry-python = { fg = \"#abcdef\" }\n",
    );
    assert!(problems.is_empty(), "{problems:?}");
    let mut dump = String::new();
    for (label, styles) in [
        ("default", composite(&[])),
        ("override", composite(&[&file.faces])),
    ] {
        let table = ResolvedTheme::build(
            current().layout.clone(),
            styles,
            ThemeSettings::default(),
            0,
        );
        let mut faces: Vec<_> = FaceId::all().collect();
        faces.sort_by_key(|face| face.name());
        for face in faces {
            use std::fmt::Write;
            let spec = table.face(face);
            writeln!(
                dump,
                "{label} {} {:?} {:?} {} {:?}",
                face.name(),
                spec.fg,
                spec.bg,
                spec.attrs,
                spec.ansi
            )
            .unwrap();
        }
    }
    assert_eq!(dump, include_str!("tests/resolved_faces.txt"));
}

#[test]
fn package_faces_follow_the_core_faces_in_catalog_package_order() {
    let catalog = &crate::test_fixtures::CATALOG;
    let layout = FaceLayout::of_catalog(catalog);
    let mut next = DEFAULTS.len() as u16;
    for faces in catalog.package_faces() {
        for (index, face) in faces.0.iter().enumerate() {
            let id = FaceRef::Package(faces, index as u16);
            assert_eq!(layout.package_face(faces, index as u16), FaceId(next));
            assert_eq!(layout.named(face.name), Some(FaceId(next)), "{}", face.name);
            assert_eq!(id.id(), FaceId(next), "{}", face.name);
            next += 1;
        }
    }
    assert_eq!(layout.named, next);
    // The gradients' generated faces follow every named face.
    assert_eq!(
        STATS_TABLE_SLOW.face(8250),
        Some(FaceId(next + 1)),
        "the first blended latency face"
    );
}

#[test]
fn a_package_face_outside_the_layout_is_plain_and_unnamed() {
    let core = FaceLayout::of([]);
    assert_eq!(core.named("mode-line-icon-rust"), None);
    let (file, problems) =
        parse_faces_file_in("[faces]\nmode-line-icon-rust = { bold = true }\n", &core);
    assert!(file.faces.faces.is_empty());
    assert_eq!(problems, ["faces: unknown face mode-line-icon-rust"]);
    let styles = composite_in(&core, &[]);
    let table = ResolvedTheme::build(core.clone(), styles, ThemeSettings::default(), 0);
    let rust = match MODELINE_ICON_RUST {
        FaceRef::Package(faces, index) => core.package_face(faces, index),
        FaceRef::Core(_) => unreachable!("a package face"),
    };
    assert_eq!(rust, core.absent());
    let spec = table.face(rust);
    assert_eq!(
        (spec.fg, spec.bg, spec.attrs, spec.ansi),
        (None, None, 0, "")
    );
}

#[test]
fn package_faces_inherit_only_earlier_faces() {
    // Composing walks each inheriting face's parent before the face itself.
    let layout = FaceLayout::of_catalog(&crate::test_fixtures::CATALOG);
    for (child, parent, _) in layout.package_inherits() {
        assert!(parent.0 < child.0, "{}", layout.name(child));
    }
}

#[test]
fn icon_faces_resolve_without_allocating() {
    activate(&[]);
    let icons: Vec<crate::mode::Icon> = crate::test_fixtures::CATALOG
        .modes()
        .map(|mode| mode.icon())
        .collect();
    let (sum, allocations) = crate::alloc_count::count_allocations(|| {
        icons
            .iter()
            .map(|icon| {
                let icon = std::hint::black_box(icon);
                icon.face.ansi.len()
                    + icon.listing.ansi.len()
                    + icon.in_listing().face.id().0 as usize
            })
            .sum::<usize>()
    });
    assert!(sum > 0);
    assert_eq!(allocations, 0);
}
