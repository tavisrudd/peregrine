//! Source identity for prepared text, including copied and generated portions.
use crate::resource::ResourceData;
use std::{
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};
#[derive(Clone)]
pub(crate) struct Snapshot {
    pub(crate) path: PathBuf,
    pub(crate) resource: Arc<ResourceData>,
}
impl Snapshot {
    /// Whether a window visiting `visit` shows this snapshot as `displayed`'s
    /// own text prepared under another spelling. Its relative links then
    /// resolve from the visit (window plan, =decision-resource-alias-identity=);
    /// included members and mounted origins keep their own authority.
    pub(crate) fn visited_elsewhere(&self, displayed: &Arc<ResourceData>, visit: &Path) -> bool {
        Arc::ptr_eq(&self.resource, displayed)
            && self.resource.origin.is_none()
            && self.path != visit
    }
    /// Re-anchor `target`'s relative authored base from this spelling's
    /// directory on the directory of `visit`.
    pub(crate) fn rebase_on_visit(&self, target: &mut crate::file_link::LinkTarget, visit: &Path) {
        if let (Some(from), Some(to)) = (self.path.parent(), visit.parent()) {
            target.rebase(from, to);
        }
    }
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
/// Runs in prepared order. Runs from the second field's index on map a
/// buffer's generated text ([`super::generated::Region`]): their origins are
/// metadata for editor handoff, so reverse lookups from a file position
/// never name them.
#[derive(Clone, Default)]
pub(crate) struct Origins(Arc<Vec<Run>>, Option<usize>);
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
        let [run] = self.body() else {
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
        let value = Self(Arc::new(runs), None);
        value.validate(text)?;
        Ok(value)
    }
    /// The runs of the file's own text, before any generated copies.
    fn body(&self) -> &[Run] {
        &self.0[..self.1.unwrap_or(self.0.len())]
    }
    /// These origins followed by `runs`, which map generated text after
    /// every existing run and are validated against `text`.
    pub(crate) fn with_generated(&self, text: &str, runs: Vec<Run>) -> Result<Self, String> {
        let body = self.body().len();
        let generated = Self(Arc::new(runs), None);
        generated.validate(text)?;
        if let (Some(last), Some(first)) = (self.0.last(), generated.0.first()) {
            if first.prepared.start < last.prepared.end {
                return Err("generated runs overlap prepared text".into());
            }
        }
        let mut all = Vec::with_capacity(self.0.len() + generated.0.len());
        all.extend(self.0.iter().cloned());
        all.extend(generated.0.iter().cloned());
        Ok(Self(Arc::new(all), Some(body)))
    }
    /// A run mapping `at..at + range.len()` to the bytes `range` of this
    /// prepared text copy, when `range` lies in one copied run.
    pub(crate) fn copied_run(&self, range: Range<usize>, at: usize) -> Option<Run> {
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
        Some(Run {
            prepared: at..at + range.len(),
            source: run.source.clone(),
            mapping: Mapping::Copied {
                start: start + range.start - run.prepared.start,
            },
        })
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
            let count = pere_text::unsafe_control(&bytes, index);
            if count == 0 {
                index += 1;
            } else {
                changes.push(index..index + count);
                pere_text::sanitize_bytes(&mut bytes[index..index + count]);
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
        let run = self.body().last()?;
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
        for run in self.body() {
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
        for run in self.body() {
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
mod tests;

#[cfg(test)]
mod whole_host_tests;
