//! Cold chart appearance for the frozen interaction-statistics buffer.
use super::{faces, FaceId, RowAppearance, RowFace};

pub(super) struct InteractionStatsAppearance;

fn latency_us(label: &str) -> Option<f64> {
    let (number, scale) = if let Some(number) = label.strip_suffix("µs") {
        (number, 1.0)
    } else if let Some(number) = label.strip_suffix("ms") {
        (number, 1000.0)
    } else {
        (label.strip_suffix('s')?, 1_000_000.0)
    };
    let number = number.trim();
    if number.is_empty()
        || !number
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.')
    {
        return None;
    }
    // Accounting uses whole microseconds. Round the converted label to that
    // resolution so decimal seconds do not cross a boundary through FP noise.
    let value = (number.parse::<f64>().ok()? * scale).round();
    (value.is_finite() && value >= 0.0).then_some(value)
}

fn latency_face(us: f64) -> FaceId {
    if us <= 1000.0 {
        faces::LATENCY_FAST
    } else if us <= 8333.0 {
        faces::LATENCY_RESPONSIVE
    } else if us <= 16667.0 {
        faces::LATENCY_MODERATE
    } else if us <= 33333.0 {
        faces::LATENCY_SLOW
    } else {
        faces::LATENCY_VERY_SLOW
    }
}

fn ink_face(character: char, latency: FaceId) -> Option<FaceId> {
    match character {
        '█' | '\u{2801}'..='\u{28ff}' => Some(latency),
        '─' | '┈' | '╌' | '┄' => Some(faces::LATENCY_GUIDE),
        _ => None,
    }
}

fn legend_faces(row: &str, spans: &mut Vec<RowFace>) -> bool {
    let content = row.trim().trim_matches('│').trim();
    let first = spans.len();
    let mut offset = row.find(content).unwrap_or(0);
    for part in content.split('·') {
        let label = part.trim();
        let face = match label {
            "fast ≤1ms" => faces::LATENCY_FAST,
            "responsive ≤8.33ms" => faces::LATENCY_RESPONSIVE,
            "moderate ≤16.67ms" => faces::LATENCY_MODERATE,
            "slow ≤33.33ms" => faces::LATENCY_SLOW,
            "very slow >33.33ms" => faces::LATENCY_VERY_SLOW,
            _ => {
                spans.truncate(first);
                return false;
            }
        };
        let byte = offset + part.len() - part.trim_start().len();
        let start = row[..byte].chars().count();
        spans.push(RowFace {
            start,
            end: start + label.chars().count(),
            face,
        });
        offset += part.len() + '·'.len_utf8();
    }
    spans.len() > first
}

impl RowAppearance for InteractionStatsAppearance {
    fn faces(&self, plain_row: &str, spans: &mut Vec<RowFace>) {
        if legend_faces(plain_row, spans) {
            return;
        }
        let mut label_start = 0;
        for (delimiter, character) in plain_row.char_indices() {
            if character != '│' {
                continue;
            }
            let label = plain_row[label_start..delimiter].trim();
            if let Some(us) = latency_us(label) {
                // A renderer may surround the literal chart with its example
                // box. No arbitrary prose or table columns may precede it.
                if !plain_row[..label_start]
                    .chars()
                    .all(|character| character.is_whitespace() || character == '│')
                {
                    return;
                }
                let tail = &plain_row[delimiter + character.len_utf8()..];
                if !tail.chars().all(|character| {
                    character.is_whitespace()
                        || character.is_ascii_digit()
                        || character == '│'
                        || character == '\u{2800}'
                        || ink_face(character, faces::LATENCY_FAST).is_some()
                }) {
                    return;
                }
                if !tail
                    .trim_matches(|character: char| character.is_whitespace() || character == '│')
                    .is_empty()
                    && !tail
                        .chars()
                        .any(|character| ink_face(character, faces::LATENCY_FAST).is_some())
                {
                    return;
                }
                let face = latency_face(us);
                let leading = plain_row[label_start..delimiter]
                    .chars()
                    .take_while(|character| character.is_whitespace())
                    .count();
                let start = plain_row[..label_start].chars().count() + leading;
                spans.push(RowFace {
                    start,
                    end: start + label.chars().count(),
                    face,
                });
                let origin = plain_row[..delimiter + character.len_utf8()]
                    .chars()
                    .count();
                let mut run: Option<RowFace> = None;
                for (column, character) in tail.chars().enumerate() {
                    let next = ink_face(character, face);
                    if run.as_ref().map(|span| span.face) != next {
                        if let Some(span) = run.take() {
                            spans.push(span);
                        }
                        run = next.map(|face| RowFace {
                            start: origin + column,
                            end: origin + column,
                            face,
                        });
                    }
                    if let Some(span) = &mut run {
                        span.end = origin + column + 1;
                    }
                }
                if let Some(span) = run {
                    spans.push(span);
                }
                return;
            }
            label_start = delimiter + character.len_utf8();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latency_units_and_thresholds_are_explicit() {
        for (label, face) in [
            ("1000 µs", faces::LATENCY_FAST),
            ("1.001 ms", faces::LATENCY_RESPONSIVE),
            ("8.333 ms", faces::LATENCY_RESPONSIVE),
            ("8.334 ms", faces::LATENCY_MODERATE),
            ("16.667 ms", faces::LATENCY_MODERATE),
            ("16.668 ms", faces::LATENCY_SLOW),
            ("0.033333 s", faces::LATENCY_SLOW),
            ("50 ms", faces::LATENCY_VERY_SLOW),
        ] {
            assert_eq!(latency_face(latency_us(label).unwrap()), face, "{label}");
        }
        for label in ["NaN ms", "-1 ms", "inf s", "1.2.3 µs", "12", "12 ns"] {
            assert!(latency_us(label).is_none());
        }
    }

    #[test]
    fn only_literal_chart_rows_receive_ordered_character_spans() {
        let mut spans = Vec::new();
        InteractionStatsAppearance.faces("│  50 µs │⣷┄╌ ⠀│", &mut spans);
        assert_eq!(
            spans,
            vec![
                RowFace {
                    start: 3,
                    end: 8,
                    face: faces::LATENCY_FAST
                },
                RowFace {
                    start: 10,
                    end: 11,
                    face: faces::LATENCY_FAST
                },
                RowFace {
                    start: 11,
                    end: 13,
                    face: faces::LATENCY_GUIDE
                }
            ]
        );
        spans.clear();
        InteractionStatsAppearance.faces("  50 ms │████ 12", &mut spans);
        assert_eq!(spans[0].face, faces::LATENCY_VERY_SLOW);
        assert_eq!(spans[1].end - spans[1].start, 4);
        for row in [
            "1 ms is fast",
            "| 1 ms | Count |",
            "│ 1 ms │ 5 │",
            "prose │ 1 ms │█",
            "│ Min │ 1 ms │",
            "│ 1 ms │ unexpected █",
        ] {
            spans.clear();
            InteractionStatsAppearance.faces(row, &mut spans);
            assert!(spans.is_empty(), "{row}");
        }
    }

    #[test]
    fn exact_legend_rows_receive_semantic_palette_faces() {
        let mut spans = Vec::new();
        InteractionStatsAppearance.faces("│ fast ≤1ms · responsive ≤8.33ms │", &mut spans);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].face, faces::LATENCY_FAST);
        assert_eq!(spans[1].face, faces::LATENCY_RESPONSIVE);
        assert!(spans[0].end < spans[1].start);
        spans.clear();
        InteractionStatsAppearance.faces("fast ≤1ms · arbitrary prose", &mut spans);
        assert!(spans.is_empty());
    }
}
