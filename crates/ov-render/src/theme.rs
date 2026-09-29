use std::collections::HashMap;

use crate::Face;

/// Stable name-to-ID assignment, used only while registering faces or color
/// roles. Render cells and overlays store the numeric IDs it issues.
#[derive(Default)]
pub struct NameCatalog {
    names: Vec<String>,
    ids: HashMap<String, u16>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThemeError {
    TooManyNames,
    MissingFaceSlot { needed: usize, available: usize },
    MissingColorTableSlot { needed: usize, available: usize },
    MissingColorSlot { face: usize, color: u16 },
}

impl NameCatalog {
    pub fn intern(&mut self, name: &str) -> Result<u16, ThemeError> {
        if let Some(&id) = self.ids.get(name) {
            return Ok(id);
        }
        let id = u16::try_from(self.names.len()).map_err(|_| ThemeError::TooManyNames)?;
        let owned = name.to_owned();
        self.names.push(owned.clone());
        self.ids.insert(owned, id);
        Ok(id)
    }

    pub fn id(&self, name: &str) -> Option<u16> {
        self.ids.get(name).copied()
    }

    pub fn name(&self, id: u16) -> Option<&str> {
        self.names.get(id as usize).map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(C)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// A completely resolved theme snapshot. Inheritance and user customization
/// are compiled into these flat tables outside the paint path. Face and color
/// IDs retain their meaning across theme generations via `NameCatalog`.
pub struct ThemePalette {
    generation: u64,
    faces: Vec<Face>,
    colors: Vec<Rgb>,
}

impl ThemePalette {
    pub fn new(
        generation: u64,
        face_names: &NameCatalog,
        color_names: &NameCatalog,
        faces: Vec<Face>,
        colors: Vec<Rgb>,
    ) -> Result<Self, ThemeError> {
        if faces.len() < face_names.len() {
            return Err(ThemeError::MissingFaceSlot {
                needed: face_names.len(),
                available: faces.len(),
            });
        }
        if colors.len() < color_names.len() {
            return Err(ThemeError::MissingColorTableSlot {
                needed: color_names.len(),
                available: colors.len(),
            });
        }
        for (index, face) in faces.iter().enumerate() {
            for color in [face.fg, face.bg] {
                if color != Face::DEFAULT_COLOR && color as usize >= colors.len() {
                    return Err(ThemeError::MissingColorSlot { face: index, color });
                }
            }
        }
        Ok(Self {
            generation,
            faces,
            colors,
        })
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn faces(&self) -> &[Face] {
        &self.faces
    }
    pub fn colors(&self) -> &[Rgb] {
        &self.colors
    }
}

#[cfg(test)]
mod tests {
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
}
