//! Source identity for prepared text, including copied and generated portions.
use crate::resource::ResourceData;
use std::{ops::Range, path::PathBuf, sync::Arc};
#[derive(Clone)]
pub(crate) struct Snapshot {
    pub(crate) path: PathBuf,
    pub(crate) resource: Arc<ResourceData>,
}
#[derive(Clone)]
pub(crate) enum Mapping {
    /// Bytes copied unchanged from the snapshot.
    Copied { start: usize },
    /// Generated text names an explicit source position.
    Anchor { offset: usize },
}
#[derive(Clone)]
pub(crate) struct Run {
    pub(crate) prepared: Range<usize>,
    pub(crate) source: Arc<Snapshot>,
    pub(crate) mapping: Mapping,
}
#[derive(Clone, Default)]
pub(crate) struct Origins(Arc<Vec<Run>>);
pub(crate) struct Origin {
    pub(crate) source: Arc<Snapshot>,
    pub(crate) offset: usize,
}
impl Origin {
    pub(crate) fn line_column(&self) -> (usize, usize) {
        let text = self.source.resource.text().expect("validated source text");
        let line = self
            .source
            .resource
            .line_starts
            .partition_point(|offset| *offset <= self.offset)
            .max(1);
        let start = self
            .source
            .resource
            .line_starts
            .get(line - 1)
            .copied()
            .unwrap_or(0);
        (line, text[start..self.offset].chars().count() + 1)
    }
}
impl Origins {
    /// Malformed, overlapping or out-of-bounds provider runs are rejected.
    pub(crate) fn new(text: &str, runs: Vec<Run>) -> Result<Self, String> {
        let value = Self(Arc::new(runs));
        value.validate(text)?;
        Ok(value)
    }
    pub(crate) fn validate(&self, text: &str) -> Result<(), String> {
        let mut previous = 0;
        for run in self.0.iter() {
            if run.prepared.start < previous
                || run.prepared.start >= run.prepared.end
                || run.prepared.end > text.len()
                || !text.is_char_boundary(run.prepared.start)
                || !text.is_char_boundary(run.prepared.end)
            {
                return Err("invalid prepared source range".into());
            }
            let source = run
                .source
                .resource
                .text()
                .map_err(|error| error.to_string())?;
            let (start, end) = match run.mapping {
                Mapping::Copied { start } => (
                    start,
                    start
                        .checked_add(run.prepared.len())
                        .ok_or("source range overflow")?,
                ),
                Mapping::Anchor { offset } => (offset, offset),
            };
            if end > source.len()
                || !source.is_char_boundary(start)
                || !source.is_char_boundary(end)
            {
                return Err("invalid source range".into());
            }
            if matches!(run.mapping, Mapping::Copied { .. })
                && text[run.prepared.clone()] != source[start..end]
            {
                return Err("copied source range differs".into());
            }
            previous = run.prepared.end;
        }
        Ok(())
    }
    pub(crate) fn resolve(&self, offset: usize) -> Option<Origin> {
        let index = self
            .0
            .partition_point(|run| run.prepared.start <= offset)
            .checked_sub(1)?;
        let run = &self.0[index];
        if !run.prepared.contains(&offset) {
            return None;
        }
        let offset = match run.mapping {
            Mapping::Copied { start } => start + offset - run.prepared.start,
            Mapping::Anchor { offset } => offset,
        };
        let text = run.source.resource.text().ok()?;
        text.is_char_boundary(offset).then(|| Origin {
            source: run.source.clone(),
            offset,
        })
    }
    /// A cursor may stand just after the final copied character. This is a
    /// position boundary, not a glyph range; gaps and generated ends stay unknown.
    pub(crate) fn end_position(&self, prepared_end: usize) -> Option<Origin> {
        let run = self.0.last()?;
        if run.prepared.end != prepared_end {
            return None;
        }
        let Mapping::Copied { start } = run.mapping else {
            return None;
        };
        Some(Origin {
            source: run.source.clone(),
            offset: start + run.prepared.len(),
        })
    }
    pub(crate) fn rebase(
        &self,
        origin: &Origin,
        permit: &crate::worker::WorkerPermit,
    ) -> Result<Option<usize>, String> {
        let old_text = origin
            .source
            .resource
            .text()
            .map_err(|error| error.to_string())?;
        let (old_line, column) = origin.line_column();
        let old_value = old_text.lines().nth(old_line - 1).unwrap_or("");
        let old_unique = old_text.lines().filter(|line| *line == old_value).count() == 1;
        let mut sources = Vec::new();
        let mut found = None;
        for run in self.0.iter() {
            permit.check()?;
            if run.source.path != origin.source.path
                || run.source.resource.revision != origin.source.resource.revision
                || sources
                    .iter()
                    .any(|source| Arc::ptr_eq(source, &run.source))
            {
                continue;
            }
            sources.push(run.source.clone());
            let offset = if Arc::ptr_eq(&run.source.resource, &origin.source.resource) {
                Some(origin.offset)
            } else if old_unique {
                let text = run
                    .source
                    .resource
                    .text()
                    .map_err(|error| error.to_string())?;
                let mut matching = text
                    .split_inclusive('\n')
                    .scan(0, |offset, line| {
                        let start = *offset;
                        *offset += line.len();
                        Some((start, line))
                    })
                    .filter(|(_, line)| line.trim_end_matches(['\r', '\n']) == old_value);
                let next = matching.next();
                if matching.next().is_some() {
                    None
                } else {
                    next.map(|(start, line)| {
                        start
                            + line
                                .char_indices()
                                .nth(column - 1)
                                .map_or(line.trim_end_matches(['\r', '\n']).len(), |(byte, _)| byte)
                    })
                }
            } else {
                None
            };
            if let Some(offset) = offset {
                let candidate = self.locate(&Origin {
                    source: run.source.clone(),
                    offset,
                });
                if let Some(candidate) = candidate {
                    if found.replace(candidate).is_some() {
                        return Ok(None);
                    }
                }
            }
        }
        Ok(found)
    }
    /// Repeated occurrences are ambiguous and do not silently pick another include.
    pub(crate) fn locate(&self, origin: &Origin) -> Option<usize> {
        let mut found = None;
        for run in self.0.iter() {
            if run.source.path != origin.source.path
                || !Arc::ptr_eq(&run.source.resource, &origin.source.resource)
            {
                continue;
            }
            let offset = match run.mapping {
                Mapping::Copied { start }
                    if (start..start + run.prepared.len()).contains(&origin.offset) =>
                {
                    run.prepared.start + origin.offset - start
                }
                Mapping::Anchor { offset } if offset == origin.offset => run.prepared.start,
                _ => continue,
            };
            if found.replace(offset).is_some() {
                return None;
            }
        }
        found
    }
    pub(crate) fn identity(
        text: &str,
        path: &std::path::Path,
        resource: Arc<ResourceData>,
    ) -> Self {
        let source = Arc::new(Snapshot {
            path: path.to_owned(),
            resource,
        });
        let raw = source.resource.text().expect("source text");
        if text == raw {
            let runs = (!text.is_empty())
                .then_some(Run {
                    prepared: 0..text.len(),
                    source,
                    mapping: Mapping::Copied { start: 0 },
                })
                .into_iter()
                .collect();
            return Self::new(text, runs).expect("identity source ranges are valid");
        }
        // Ordinary projections preserve lines. Rewritten lines anchor their
        // source line; precise visible-cell columns belong to the cursor model.
        let mut raw_lines = raw.split_inclusive('\n');
        let mut raw_offset = 0;
        let mut prepared_offset = 0;
        let mut runs = Vec::new();
        for line in text.split_inclusive('\n') {
            let Some(raw_line) = raw_lines.next() else {
                break;
            };
            if line == raw_line {
                runs.push(Run {
                    prepared: prepared_offset..prepared_offset + line.len(),
                    source: source.clone(),
                    mapping: Mapping::Copied { start: raw_offset },
                });
            } else {
                // A rewritten prefix (such as a Markdown heading marker)
                // anchors to its source line; the unchanged suffix retains
                // precise byte/column identity, including Unicode characters.
                let common = line
                    .chars()
                    .rev()
                    .zip(raw_line.chars().rev())
                    .take_while(|(a, b)| a == b)
                    .map(|(character, _)| character.len_utf8())
                    .sum::<usize>();
                let prefix = line.len() - common;
                if prefix > 0 {
                    runs.push(Run {
                        prepared: prepared_offset..prepared_offset + prefix,
                        source: source.clone(),
                        mapping: Mapping::Anchor { offset: raw_offset },
                    });
                }
                if common > 0 {
                    runs.push(Run {
                        prepared: prepared_offset + prefix..prepared_offset + line.len(),
                        source: source.clone(),
                        mapping: Mapping::Copied {
                            start: raw_offset + raw_line.len() - common,
                        },
                    });
                }
            }
            raw_offset += raw_line.len();
            prepared_offset += line.len();
        }
        Self::new(text, runs).expect("line projection source ranges are valid")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rewritten_lines_share_one_snapshot_with_bounded_cold_allocations() {
        fn measured(lines: usize) -> (Origins, u64) {
            let raw = "# Heading α\n".repeat(lines);
            let text = "* Heading α\n".repeat(lines);
            let resource = ResourceData::new(raw.into_bytes(), None);
            crate::alloc_count::count_allocations(|| {
                Origins::identity(
                    &text,
                    std::path::Path::new("shared/long/member/path/document.md"),
                    resource,
                )
            })
        }
        let (small, small_allocations) = measured(16);
        let (large, large_allocations) = measured(1024);
        assert_eq!(large.0.len(), 2048);
        assert!(large
            .0
            .iter()
            .all(|run| Arc::ptr_eq(&run.source, &large.0[0].source)));
        assert!(
            large_allocations <= small_allocations + 6,
            "snapshot construction allocated per line: {small_allocations} -> {large_allocations}"
        );
        assert!(large_allocations <= 20);
        let (_, warm_allocations) = crate::alloc_count::count_allocations(|| {
            for run in large.0.iter() {
                let origin = large.resolve(run.prepared.start).unwrap();
                assert!(origin.line_column().0 > 0);
            }
            assert!(small.locate(&small.resolve(0).unwrap()).is_some());
        });
        assert_eq!(warm_allocations, 0);
        let raw = "ordinary identity line\n".repeat(1024);
        let resource = ResourceData::new(raw.as_bytes().to_vec(), None);
        let (identity, allocations) = crate::alloc_count::count_allocations(|| {
            Origins::identity(&raw, std::path::Path::new("identity.org"), resource)
        });
        assert_eq!(identity.0.len(), 1);
        assert!(allocations <= 4);
    }

    #[test]
    fn copied_and_generated_origins_reject_gaps_repeats_and_old_snapshots() {
        let resource = ResourceData::new("α first\nβ second\n".as_bytes().to_vec(), None);
        let source = Arc::new(Snapshot {
            path: "members/a.org".into(),
            resource: resource.clone(),
        });
        let text = "prefix\nα first\nβ second\n";
        let origins = Origins::new(
            text,
            vec![Run {
                prepared: 7..text.len(),
                source: source.clone(),
                mapping: Mapping::Copied { start: 0 },
            }],
        )
        .unwrap();
        assert!(origins.resolve(0).is_none());
        assert!(origins.resolve(text.len()).is_none());
        assert!(origins.resolve(8).is_none());
        let origin = origins.resolve(10).unwrap();
        assert_eq!(origin.line_column(), (1, 3));
        assert_eq!(origins.locate(&origin), Some(10));
        let changed = Origins::identity(
            resource.text().unwrap(),
            Path::new("members/a.org"),
            ResourceData::new(resource.bytes.to_vec(), None),
        );
        assert!(changed.locate(&origin).is_none());
        let repeated = Origins::new(
            "α first\nα first\n",
            vec![
                Run {
                    prepared: 0..9,
                    source: source.clone(),
                    mapping: Mapping::Copied { start: 0 },
                },
                Run {
                    prepared: 9..18,
                    source,
                    mapping: Mapping::Copied { start: 0 },
                },
            ],
        )
        .unwrap();
        assert!(repeated.locate(&origin).is_none());
        let empty = Arc::new(Snapshot {
            path: "empty.org".into(),
            resource: ResourceData::new(Vec::new(), None),
        });
        let anchor = Origins::new(
            "generated",
            vec![Run {
                prepared: 0..9,
                source: empty,
                mapping: Mapping::Anchor { offset: 0 },
            }],
        )
        .unwrap();
        assert_eq!(anchor.resolve(0).unwrap().line_column(), (1, 1));
        assert!(anchor.validate("short").is_err());
    }
    use std::path::Path;
}
