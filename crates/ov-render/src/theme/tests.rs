use super::*;
use crate::{BaseCell, PaintPlan, PaintScratch};

#[test]
fn theme_swap_keeps_named_ids_and_changes_resolved_style() {
    let mut face_names = NameCatalog::default();
    let heading = face_names.intern("org-level-1").unwrap();
    assert_eq!(face_names.intern("org-level-1"), Ok(heading));
    let mut color_names = NameCatalog::default();
    let ink = color_names.intern("heading-ink").unwrap();
    let paper = color_names.intern("paper").unwrap();
    let cell = [BaseCell {
        face: heading,
        ..BaseCell::default()
    }];
    let first = ThemePalette::new(
        1,
        &face_names,
        &color_names,
        vec![Face {
            fg: ink,
            bg: paper,
            attrs: 0,
        }],
        vec![
            Rgb {
                r: 180,
                g: 120,
                b: 90,
            },
            Rgb::default(),
        ],
    )
    .unwrap();
    let second = ThemePalette::new(
        2,
        &face_names,
        &color_names,
        vec![Face {
            fg: paper,
            bg: ink,
            attrs: 0,
        }],
        vec![
            Rgb {
                r: 100,
                g: 80,
                b: 60,
            },
            Rgb {
                r: 10,
                g: 10,
                b: 10,
            },
        ],
    )
    .unwrap();
    let mut scratch = PaintScratch::with_capacity(1, 0);
    let before = scratch
        .paint(&PaintPlan::new(&cell, first.faces(), &[]).unwrap(), 0..1)
        .unwrap()[0];
    let after = scratch
        .paint(&PaintPlan::new(&cell, second.faces(), &[]).unwrap(), 0..1)
        .unwrap()[0];
    assert_eq!(before.fg, ink);
    assert_eq!(after.fg, paper);
    assert_eq!(second.colors()[ink as usize].r, 100);
}

#[test]
fn terminal_default_colour_is_a_valid_channel() {
    let mut face_names = NameCatalog::default();
    face_names.intern("default").unwrap();
    let palette = ThemePalette::new(
        1,
        &face_names,
        &NameCatalog::default(),
        vec![Face {
            fg: Face::DEFAULT_COLOR,
            bg: Face::DEFAULT_COLOR,
            attrs: Face::BOLD,
        }],
        Vec::new(),
    )
    .unwrap();
    assert_eq!(palette.faces()[0].fg, Face::DEFAULT_COLOR);
    let missing = ThemePalette::new(
        1,
        &face_names,
        &NameCatalog::default(),
        vec![Face {
            fg: 0,
            bg: Face::DEFAULT_COLOR,
            attrs: 0,
        }],
        Vec::new(),
    );
    assert_eq!(
        missing.err(),
        Some(ThemeError::MissingColorSlot { face: 0, color: 0 })
    );
}
