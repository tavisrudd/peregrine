use super::*;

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
fn inheriting_faces_declare_their_resolved_defaults() {
    let resolved = composite(&[]);
    for &(child, _, _) in INHERITS {
        assert_eq!(
            child.default_style(),
            resolved[child.index()],
            "{}",
            child.name()
        );
    }
}
