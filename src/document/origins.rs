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
        self.source
            .resource
            .line_column(self.offset)
            .expect("validated source origin")
    }
}
/// Worker-only unique-line lookup uses cached boundaries and checks cancellation
/// during both long documents and very long individual line comparisons.
fn unique_line<'a>(
    resource: &'a ResourceData,
    value: &str,
    repeated_endings: bool,
    permit: &crate::worker::WorkerPermit,
) -> Result<Option<(usize, &'a str)>, String> {
    let text = resource.text().map_err(|error| error.to_string())?;
    let mut found = None;
    for (index, start) in resource.line_starts.iter().copied().enumerate() {
        permit.check()?;
        let end = resource
            .line_starts
            .get(index + 1)
            .copied()
            .unwrap_or(text.len());
        let mut line = &text[start..end];
        if !repeated_endings {
            line = line.strip_suffix('\n').unwrap_or(line);
            line = line.strip_suffix('\r').unwrap_or(line);
        }
        while repeated_endings && line.ends_with(['\r', '\n']) {
            if (end - start - line.len()) % 65536 == 0 {
                permit.check()?;
            }
            line = &line[..line.len() - 1];
        }
        if line.len() != value.len() {
            continue;
        }
        let mut equal = true;
        for (left, right) in line
            .as_bytes()
            .chunks(65536)
            .zip(value.as_bytes().chunks(65536))
        {
            permit.check()?;
            if left != right {
                equal = false;
                break;
            }
        }
        if equal && found.replace((start, line)).is_some() {
            return Ok(None);
        }
    }
    Ok(found)
}
impl Origins {
    /// A constant-time proof that all prepared bytes copy this whole snapshot.
    /// The run was validated when prepared; querying it never compares text.
    pub(crate) fn copies_whole(&self, resource: &Arc<ResourceData>, length: usize) -> bool {
        let [run] = self.0.as_slice() else {
            return false;
        };
        run.prepared.start == 0
            && run.prepared.end == length
            && length == resource.bytes.len()
            && matches!(run.mapping, Mapping::Copied { start: 0 })
            && Arc::ptr_eq(&run.source.resource, resource)
    }

    /// A borrowed proof that this entire prepared range was copied from one resource.
    pub(crate) fn copied_range(
        &self,
        range: Range<usize>,
    ) -> Option<(&Arc<ResourceData>, Range<usize>)> {
        let index = self
            .0
            .partition_point(|run| run.prepared.end <= range.start);
        let run = self.0.get(index)?;
        if range.is_empty() || range.start < run.prepared.start || range.end > run.prepared.end {
            return None;
        }
        let Mapping::Copied { start } = run.mapping else {
            return None;
        };
        Some((
            &run.source.resource,
            start + range.start - run.prepared.start..start + range.end - run.prepared.start,
        ))
    }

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
    /// Sanitize mapped display bytes without changing the immutable source.
    /// Replaced controls name their original start; unchanged copied spans
    /// retain exact provenance. Unmapped gaps remain unmapped.
    pub(crate) fn sanitize(
        &self,
        text: String,
        permit: &crate::worker::WorkerPermit,
    ) -> Result<(String, Self), String> {
        self.validate(&text)?;
        let mut changes = Vec::new();
        let mut bytes = text.into_bytes();
        let mut index = 0;
        let mut checkpoint = 0;
        while index < bytes.len() {
            if index >= checkpoint {
                permit.check()?;
                checkpoint = index.saturating_add(65536);
            }
            let count = ov_text::unsafe_control(&bytes, index);
            if count == 0 {
                index += 1;
            } else {
                changes.push(index..index + count);
                ov_text::sanitize_bytes(&mut bytes[index..index + count]);
                index += count;
            }
        }
        let text = String::from_utf8(bytes).map_err(|error| error.to_string())?;
        if changes.is_empty() {
            return Ok((text, self.clone()));
        }
        let mut runs = Vec::new();
        let mut change_index = 0;
        for run in self.0.iter() {
            permit.check()?;
            while change_index < changes.len() && changes[change_index].end <= run.prepared.start {
                permit.check()?;
                change_index += 1;
            }
            let Mapping::Copied { start } = run.mapping else {
                runs.push(run.clone());
                continue;
            };
            let mut cursor = run.prepared.start;
            for change in changes[change_index..]
                .iter()
                .take_while(|change| change.start < run.prepared.end)
            {
                permit.check()?;
                if cursor < change.start {
                    runs.push(Run {
                        prepared: cursor..change.start,
                        source: run.source.clone(),
                        mapping: Mapping::Copied {
                            start: start + cursor - run.prepared.start,
                        },
                    });
                }
                runs.push(Run {
                    prepared: change.clone(),
                    source: run.source.clone(),
                    mapping: Mapping::Anchor {
                        offset: start + change.start - run.prepared.start,
                    },
                });
                cursor = change.end;
            }
            if cursor < run.prepared.end {
                runs.push(Run {
                    prepared: cursor..run.prepared.end,
                    source: run.source.clone(),
                    mapping: Mapping::Copied {
                        start: start + cursor - run.prepared.start,
                    },
                });
            }
        }
        let origins = Self::new(&text, runs)?;
        Ok((text, origins))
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
    /// Whether [`Self::resolve`] (or, with `after`, the boundary rules of
    /// `PreparedPosition::origin`) names bytes copied unchanged, not a
    /// generated run's anchor.
    pub(crate) fn is_copied(&self, offset: usize, after: bool) -> bool {
        let in_copied_run = self
            .0
            .partition_point(|run| run.prepared.start <= offset)
            .checked_sub(1)
            .map(|index| &self.0[index])
            .is_some_and(|run| {
                run.prepared.contains(&offset) && matches!(run.mapping, Mapping::Copied { .. })
            });
        in_copied_run
            || (after && self.before_boundary(offset).is_some())
            || self.end_position(offset).is_some()
    }
    /// Resolve the left side of an exact copied-run boundary. Gaps remain
    /// unresolved, and this never turns an arbitrary offset into an anchor.
    pub(crate) fn before_boundary(&self, offset: usize) -> Option<Origin> {
        let index = self
            .0
            .partition_point(|run| run.prepared.start < offset)
            .checked_sub(1)?;
        let run = &self.0[index];
        if run.prepared.end != offset {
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
        let old_line = origin
            .source
            .resource
            .line_starts
            .partition_point(|start| *start <= origin.offset)
            .max(1)
            - 1;
        let old_start = origin
            .source
            .resource
            .line_starts
            .get(old_line)
            .copied()
            .unwrap_or(0);
        let old_end = origin
            .source
            .resource
            .line_starts
            .get(old_line + 1)
            .copied()
            .unwrap_or(old_text.len());
        let old_value = old_text[old_start..old_end]
            .strip_suffix('\n')
            .unwrap_or(&old_text[old_start..old_end]);
        let old_value = old_value.strip_suffix('\r').unwrap_or(old_value);
        let mut changed_anchor = None;
        let mut sources = std::collections::HashSet::new();
        let mut found = None;
        for run in self.0.iter() {
            permit.check()?;
            if run.source.path != origin.source.path
                || run.source.resource.revision != origin.source.resource.revision
                || !sources.insert(Arc::as_ptr(&run.source))
            {
                continue;
            }
            let offset = if Arc::ptr_eq(&run.source.resource, &origin.source.resource) {
                Some(origin.offset)
            } else {
                let (unique, column) = if let Some(anchor) = changed_anchor {
                    anchor
                } else {
                    let unique =
                        unique_line(&origin.source.resource, old_value, false, permit)?.is_some();
                    let mut column = 0;
                    for (index, _) in old_text[old_start..origin.offset].chars().enumerate() {
                        if index % 1024 == 0 {
                            permit.check()?;
                        }
                        column += 1;
                    }
                    changed_anchor = Some((unique, column));
                    (unique, column)
                };
                if unique {
                    if let Some((start, line)) =
                        unique_line(&run.source.resource, old_value, true, permit)?
                    {
                        let mut offset = line.len();
                        for (index, (byte, _)) in line.char_indices().enumerate() {
                            if index % 1024 == 0 {
                                permit.check()?;
                            }
                            if index == column {
                                offset = byte;
                                break;
                            }
                        }
                        Some(start + offset)
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            if let Some(offset) = offset {
                let candidate = self.locate_with(
                    &Origin {
                        source: run.source.clone(),
                        offset,
                    },
                    || permit.check(),
                )?;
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
    // Production rebasing uses checked lookup; this adapter pins the warm
    // allocation contract without leaving an unused production entry point.
    #[cfg(test)]
    pub(crate) fn locate(&self, origin: &Origin) -> Option<usize> {
        self.locate_with(origin, || Ok(()))
            .expect("unchecked source lookup cannot fail")
    }
    fn locate_with(
        &self,
        origin: &Origin,
        mut check: impl FnMut() -> Result<(), String>,
    ) -> Result<Option<usize>, String> {
        let mut found = None;
        for run in self.0.iter() {
            check()?;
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
                return Ok(None);
            }
        }
        Ok(found)
    }
    pub(crate) fn identity(
        text: &str,
        path: &std::path::Path,
        resource: Arc<ResourceData>,
    ) -> Self {
        if resource.authority.is_some() && resource.origin.is_none() {
            return Self::default();
        }
        let path = resource
            .origin
            .as_ref()
            .map_or(path, |origin| origin.path.as_path());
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
                let mut common = line
                    .as_bytes()
                    .iter()
                    .rev()
                    .zip(raw_line.as_bytes().iter().rev())
                    .take_while(|(a, b)| a == b)
                    .count();
                // Equal continuation bytes can belong to different characters.
                while !line.is_char_boundary(line.len() - common)
                    || !raw_line.is_char_boundary(raw_line.len() - common)
                {
                    common -= 1;
                }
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
    fn eof_origin_coordinates_match_resource_coordinates() {
        for text in ["* H\n", "* H\r\n", "λ\n", ""] {
            let resource = ResourceData::new(text.as_bytes().to_vec(), None);
            let origins = Origins::new(
                "x",
                vec![Run {
                    prepared: 0..1,
                    source: Arc::new(Snapshot {
                        path: "eof.org".into(),
                        resource: resource.clone(),
                    }),
                    mapping: Mapping::Anchor { offset: text.len() },
                }],
            )
            .unwrap();
            let origin = origins.resolve(0).unwrap();
            assert_eq!(
                origin.line_column(),
                resource.line_column(text.len()).unwrap()
            );
        }
    }

    #[test]
    fn changed_source_rebase_preserves_unique_unicode_anchors_and_ambiguity() {
        let path = std::path::Path::new("member.org");
        let original = "same\nunique αβ line\nsame\n";
        let source = ResourceData::new(original.as_bytes().to_vec(), None);
        let old = Origins::identity(original, path, source);
        let origin = old.resolve(original.find('β').unwrap()).unwrap();
        let changed = "inserted\nsame\nunique αβ line\nsame\n";
        let new = Origins::identity(
            changed,
            path,
            ResourceData::new(changed.as_bytes().to_vec(), None),
        );
        let permit = crate::worker::WorkerPermit::for_test();
        let (_, scan_allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                assert!(
                    unique_line(&new.0[0].source.resource, "unique αβ line", true, &permit)
                        .unwrap()
                        .is_some()
                );
            }
        });
        assert_eq!(scan_allocations, 0);
        assert_eq!(
            new.rebase(&origin, &permit).unwrap(),
            Some(changed.find('β').unwrap())
        );
        let repeated = "unique αβ line\nunique αβ line\n";
        let ambiguous = Origins::identity(
            repeated,
            path,
            ResourceData::new(repeated.as_bytes().to_vec(), None),
        );
        assert!(ambiguous.rebase(&origin, &permit).unwrap().is_none());
        assert!(new
            .rebase(&old.resolve(0).unwrap(), &permit)
            .unwrap()
            .is_none());
        // Different characters sharing a final UTF-8 continuation byte must
        // never produce a copied suffix starting inside either character.
        let raw = ResourceData::new("é\n".as_bytes().to_vec(), None);
        let rewritten = Origins::identity("Ω\n", path, raw);
        assert!(matches!(rewritten.0[0].mapping, Mapping::Anchor { .. }));
        assert_eq!(rewritten.0[1].prepared, "Ω".len().."Ω\n".len());
    }

    #[test]
    fn large_run_lookup_checks_cancellation_without_changing_warm_lookup() {
        let text = "x".repeat(4096);
        let source = Arc::new(Snapshot {
            path: "many-runs.org".into(),
            resource: ResourceData::new(text.as_bytes().to_vec(), None),
        });
        let origins = Origins::new(
            &text,
            (0..text.len())
                .map(|offset| Run {
                    prepared: offset..offset + 1,
                    source: source.clone(),
                    mapping: Mapping::Copied { start: offset },
                })
                .collect(),
        )
        .unwrap();
        let origin = origins.resolve(text.len() - 1).unwrap();
        let mut checkpoints = 0;
        let result = origins.locate_with(&origin, || {
            checkpoints += 1;
            if checkpoints == 512 {
                Err("cancelled".to_owned())
            } else {
                Ok(())
            }
        });
        assert_eq!(result.unwrap_err(), "cancelled");
        assert_eq!(checkpoints, 512);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            assert_eq!(origins.locate(&origin), Some(text.len() - 1));
        });
        assert_eq!(allocations, 0);
        assert_eq!(
            origins
                .rebase(&origin, &crate::worker::WorkerPermit::for_test())
                .unwrap(),
            Some(text.len() - 1)
        );
    }

    #[test]
    fn worker_line_scans_stop_after_cancellation_even_with_long_equal_lines() {
        use std::sync::mpsc;
        let value = "α".repeat(4 * 1024 * 1024);
        let resource = ResourceData::new(value.as_bytes().to_vec(), None);
        let (started, start_rx) = mpsc::channel();
        let (completed, complete_rx) = mpsc::channel();
        let job = crate::worker::WorkerJob::spawn("Origin cancellation", move |permit| {
            // First finish one real long-line scan; cancellation then races the
            // next scan's bounded byte checks, never input construction.
            assert!(unique_line(&resource, &value, true, permit)?.is_some());
            started.send(()).unwrap();
            let outcome = loop {
                if let Err(error) = unique_line(&resource, &value, true, permit) {
                    break error;
                }
            };
            completed.send(outcome.clone()).unwrap();
            Err::<(), _>(outcome)
        });
        start_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        drop(job);
        assert_eq!(
            complete_rx
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap(),
            "cancelled"
        );
    }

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

#[cfg(test)]
mod whole_host_tests {
    use super::*;
    #[test]
    fn whole_host_proof_accepts_owned_identity_and_rejects_sections_or_other_snapshots() {
        let resource = ResourceData::new(b"* Question\n- [ ] Answer\n".to_vec(), None);
        let owned = resource.text().unwrap().to_owned();
        assert_ne!(owned.as_ptr(), resource.text().unwrap().as_ptr());
        let proof = Origins::identity(&owned, std::path::Path::new("survey.org"), resource.clone());
        let (whole, allocations) =
            crate::alloc_count::count_allocations(|| proof.copies_whole(&resource, owned.len()));
        assert!(whole);
        assert_eq!(allocations, 0);
        assert!(!proof.copies_whole(&resource, 4));
        let replacement = ResourceData::new(owned.into_bytes(), None);
        assert!(!proof.copies_whole(&replacement, replacement.bytes.len()));
    }
}
