use super::{Entry, WorkerPermit};
use std::{cmp::Ordering, collections::BTreeMap};

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Open,
    Close,
    Atom(String),
    Text(String),
}
fn tokens(text: &str, parens: bool) -> Result<Vec<Token>, String> {
    let mut chars = text.chars().peekable();
    let mut result = Vec::new();
    while let Some(ch) = chars.next() {
        if ch.is_whitespace() {
            continue;
        }
        let token =
            match ch {
                '(' if parens => Token::Open,
                ')' if parens => Token::Close,
                '"' => {
                    let mut value = String::new();
                    let mut closed = false;
                    while let Some(ch) = chars.next() {
                        match ch {
                            '"' => {
                                closed = true;
                                break;
                            }
                            '\\' => match chars.next() {
                                Some(ch @ ('"' | '\\')) => value.push(ch),
                                _ => return Err("invalid string escape".into()),
                            },
                            ch => value.push(ch),
                        }
                    }
                    if !closed {
                        return Err("unclosed string".into());
                    }
                    if chars.peek().is_some_and(|ch| {
                        !ch.is_whitespace() && (!parens || !matches!(ch, '(' | ')'))
                    }) {
                        return Err("string needs a separator".into());
                    }
                    Token::Text(value)
                }
                ch => {
                    let mut value = String::from(ch);
                    while chars.peek().is_some_and(|ch| {
                        !ch.is_whitespace() && (!parens || !matches!(ch, '(' | ')'))
                    }) {
                        value.push(chars.next().unwrap());
                    }
                    Token::Atom(value)
                }
            };
        result.push(token);
        if result.len() > 2048 {
            return Err("query exceeds token budget".into());
        }
    }
    Ok(result)
}
fn word(token: &Token) -> Result<&str, String> {
    match token {
        Token::Atom(value) | Token::Text(value) => Ok(value),
        _ => Err("expected option value".into()),
    }
}
fn field(text: &str) -> Result<String, String> {
    if matches!(text, "@title" | "@path" | "@line" | "@todo" | "@tags") {
        return Ok(text.into());
    }
    if !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        && text.as_bytes()[0].is_ascii_alphabetic()
    {
        Ok(text.to_ascii_uppercase())
    } else {
        Err(format!("invalid field {text:?}"))
    }
}
#[derive(Clone, Debug)]
pub(super) enum Value {
    Text(String),
    Variable(String),
}
#[derive(Clone, Debug)]
pub(super) enum Expr {
    Compare(String, Value, bool),
    Contains(String, Value),
    Exists(String),
    And(Vec<Self>),
    Or(Vec<Self>),
    Not(Box<Self>),
}
impl Expr {
    fn parse(tokens: &[Token], next: &mut usize, depth: usize) -> Result<Self, String> {
        if depth > 32 {
            return Err("query nesting exceeds 32".into());
        }
        if tokens.get(*next) != Some(&Token::Open) {
            return Err("expected query expression".into());
        }
        *next += 1;
        let Some(Token::Atom(operator)) = tokens.get(*next) else {
            return Err("expected query operator".into());
        };
        *next += 1;
        let expr = match operator.as_str() {
            "and" | "or" => {
                let mut operands = Vec::new();
                while tokens.get(*next) == Some(&Token::Open) {
                    operands.push(Self::parse(tokens, next, depth + 1)?);
                }
                if operands.len() < 2 {
                    return Err("and/or require at least two expressions".into());
                }
                if operator == "and" {
                    Self::And(operands)
                } else {
                    Self::Or(operands)
                }
            }
            "not" => Self::Not(Box::new(Self::parse(tokens, next, depth + 1)?)),
            "exists" | "=" | "!=" | "contains" => {
                let Some(Token::Atom(name)) = tokens.get(*next) else {
                    return Err("expected field".into());
                };
                *next += 1;
                let name = field(name)?;
                if operator == "exists" {
                    Self::Exists(name)
                } else {
                    let value = match tokens.get(*next) {
                        Some(Token::Text(text)) => Value::Text(text.clone()),
                        Some(Token::Atom(variable))
                            if variable.starts_with('$') && !variable.starts_with("$@") =>
                        {
                            Value::Variable(field(&variable[1..])?)
                        }
                        _ => return Err("value must be a string or $PROPERTY".into()),
                    };
                    *next += 1;
                    if operator == "contains" {
                        Self::Contains(name, value)
                    } else {
                        Self::Compare(name, value, operator == "!=")
                    }
                }
            }
            _ => return Err(format!("unknown query operator {operator:?}")),
        };
        if tokens.get(*next) != Some(&Token::Close) {
            return Err("expected end of query expression".into());
        }
        *next += 1;
        Ok(expr)
    }
    pub(super) fn bind(&self, fields: &BTreeMap<String, String>) -> Result<Self, String> {
        let bind = |value: &Value| match value {
            Value::Text(_) => Ok(value.clone()),
            Value::Variable(name) => fields
                .get(name)
                .cloned()
                .map(Value::Text)
                .ok_or_else(|| format!("missing containing-document property {name}")),
        };
        Ok(match self {
            Self::Compare(name, value, unequal) => {
                Self::Compare(name.clone(), bind(value)?, *unequal)
            }
            Self::Contains(name, value) => Self::Contains(name.clone(), bind(value)?),
            Self::And(expressions) => Self::And(
                expressions
                    .iter()
                    .map(|expr| expr.bind(fields))
                    .collect::<Result<_, _>>()?,
            ),
            Self::Or(expressions) => Self::Or(
                expressions
                    .iter()
                    .map(|expr| expr.bind(fields))
                    .collect::<Result<_, _>>()?,
            ),
            Self::Not(expr) => Self::Not(Box::new(expr.bind(fields)?)),
            Self::Exists(_) => self.clone(),
        })
    }
    pub(super) fn matches(&self, fields: &BTreeMap<String, String>) -> bool {
        match self {
            Self::Compare(name, Value::Text(value), unequal) => fields
                .get(name)
                .is_some_and(|found| (found == value) != *unequal),
            Self::Contains(name, Value::Text(value)) => fields
                .get(name)
                .is_some_and(|found| found.split_whitespace().any(|token| token == value)),
            Self::Exists(name) => fields.contains_key(name),
            Self::And(expressions) => expressions.iter().all(|expr| expr.matches(fields)),
            Self::Or(expressions) => expressions.iter().any(|expr| expr.matches(fields)),
            Self::Not(expr) => !expr.matches(fields),
            _ => false, // Unbound variables are rejected before evaluation.
        }
    }
}
#[derive(Debug)]
struct Sort {
    field: String,
    numeric: bool,
    descending: bool,
}
#[derive(Debug)]
pub(super) struct Spec {
    pub(super) scope: String,
    pub(super) files: bool,
    pub(super) metadata: bool,
    pub(super) expr: Expr,
    pub(super) format: String,
    pub(super) columns: Vec<String>,
    sort: Vec<Sort>,
    pub(super) group: Option<String>,
    pub(super) limit: usize,
}
impl Spec {
    pub(super) fn parse(header: &str) -> Result<Self, String> {
        if header.len() > 16 * 1024 {
            return Err("query header exceeds 16 KiB budget".into());
        }
        let tokens = tokens(header, false)?;
        if !word(tokens.first().ok_or("missing query name")?)?.eq_ignore_ascii_case("ov-query") {
            return Err("unknown query block".into());
        }
        let mut options = BTreeMap::new();
        for pair in tokens[1..].chunks(2) {
            if pair.len() != 2 {
                return Err("query option needs a value".into());
            }
            let name = word(&pair[0])?.to_ascii_lowercase();
            if !matches!(
                name.as_str(),
                ":scope"
                    | ":entries"
                    | ":metadata"
                    | ":query"
                    | ":format"
                    | ":columns"
                    | ":sort"
                    | ":group"
                    | ":limit"
            ) {
                return Err(format!("unknown query option {name}"));
            }
            if options
                .insert(name.clone(), word(&pair[1])?.to_owned())
                .is_some()
            {
                return Err(format!("duplicate query option {name}"));
            }
        }
        let get = |name, default: &str| {
            options
                .get(name)
                .map_or_else(|| default.to_owned(), Clone::clone)
        };
        let query = options.get(":query").ok_or("missing :query expression")?;
        let expr_tokens = self::tokens(query, true)?;
        let mut next = 0;
        let expr = Expr::parse(&expr_tokens, &mut next, 0)?;
        if next != expr_tokens.len() {
            return Err("trailing query input".into());
        }
        let entries = get(":entries", "headings");
        if !matches!(entries.as_str(), "files" | "headings") {
            return Err("entries must be files or headings".into());
        }
        let metadata = get(":metadata", "meta");
        if !matches!(metadata.as_str(), "meta" | "none") {
            return Err("metadata must be meta or none".into());
        }
        let format = get(":format", "table");
        if !matches!(format.as_str(), "table" | "list" | "include") {
            return Err("format must be table, list or include".into());
        }
        let scope = get(":scope", "file");
        if scope.is_empty()
            || (scope != "file" && scope != "project" && std::path::Path::new(&scope).is_absolute())
        {
            return Err("scope must be file, project or a relative directory".into());
        }
        let columns = get(":columns", "@title")
            .split(',')
            .map(|name| field(name.trim()))
            .collect::<Result<Vec<_>, _>>()?;
        if columns.len() > 32 {
            return Err("query columns exceed 32".into());
        }
        let mut sort = Vec::new();
        for key in get(":sort", "@path,@line:number").split(',') {
            let key = key.trim();
            let descending = key.starts_with('-');
            let key = key.trim_start_matches('-');
            let (name, kind) = key.split_once(':').unwrap_or((key, "text"));
            if !matches!(kind, "text" | "number") {
                return Err("sort type must be text or number".into());
            }
            sort.push(Sort {
                field: field(name)?,
                numeric: kind == "number",
                descending,
            });
        }
        let group = options.get(":group").map(|name| field(name)).transpose()?;
        let limit: usize = get(":limit", "100")
            .parse()
            .map_err(|_| "limit must be an integer")?;
        if !(1..=1000).contains(&limit) {
            return Err("limit must be between 1 and 1000".into());
        }
        Ok(Self {
            scope,
            files: entries == "files",
            metadata: metadata == "meta",
            expr,
            format,
            columns,
            sort,
            group,
            limit,
        })
    }
    pub(super) fn order(
        &self,
        records: &mut Vec<&Entry>,
        permit: &WorkerPermit,
    ) -> Result<(), String> {
        for key in &self.sort {
            if key.numeric {
                for record in records.iter() {
                    permit.check()?;
                    if let Some(value) = record.value(&key.field) {
                        value.parse::<i64>().map_err(|_| {
                            format!("non-number in sort field {}: {value:?}", key.field)
                        })?;
                    }
                }
            }
        }
        let cmp = |left: Option<&str>,
                   right: Option<&str>,
                   numeric: bool,
                   descending: bool|
         -> Result<Ordering, String> {
            permit.check()?;
            Ok(match (left, right) {
                (Some(left), Some(right)) => {
                    let order = if numeric {
                        left.parse::<i64>().unwrap().cmp(&right.parse().unwrap())
                    } else {
                        checked_text_order(left, right, permit)?
                    };
                    if descending {
                        order.reverse()
                    } else {
                        order
                    }
                }
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            })
        };
        stable_order(
            records,
            |left, right| {
                let mut result = match &self.group {
                    Some(field) => cmp(left.value(field), right.value(field), false, false)?,
                    None => Ordering::Equal,
                };
                for key in &self.sort {
                    if result != Ordering::Equal {
                        break;
                    }
                    result = cmp(
                        left.value(&key.field),
                        right.value(&key.field),
                        key.numeric,
                        key.descending,
                    )?;
                }
                Ok(result
                    .then_with(|| left.source.path.cmp(&right.source.path))
                    .then_with(|| left.start.cmp(&right.start)))
            },
            permit,
        )?;
        Ok(())
    }
}

/// Stable serial merge order permits immediate cancellation between comparisons.
/// Pointer scratch is bounded by the evaluator's record budget.
fn stable_order<T: Copy>(
    records: &mut Vec<T>,
    mut compare: impl FnMut(&T, &T) -> Result<Ordering, String>,
    permit: &WorkerPermit,
) -> Result<(), String> {
    let len = records.len();
    let mut scratch = records.clone();
    let mut width = 1;
    while width < len {
        for start in (0..len).step_by(width * 2) {
            let middle = (start + width).min(len);
            let end = (middle + width).min(len);
            let (mut left, mut right) = (start, middle);
            for target in &mut scratch[start..end] {
                permit.check()?;
                let from_left = right == end
                    || (left < middle
                        && compare(&records[left], &records[right])? != Ordering::Greater);
                if from_left {
                    *target = records[left];
                    left += 1;
                } else {
                    *target = records[right];
                    right += 1;
                }
            }
        }
        std::mem::swap(records, &mut scratch);
        width *= 2;
    }
    Ok(())
}
fn checked_text_order(left: &str, right: &str, permit: &WorkerPermit) -> Result<Ordering, String> {
    for (left, right) in left
        .as_bytes()
        .chunks(65536)
        .zip(right.as_bytes().chunks(65536))
    {
        permit.check()?;
        let order = left.cmp(right);
        if order != Ordering::Equal {
            return Ok(order);
        }
    }
    Ok(left.len().cmp(&right.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn serial_query_order_preserves_stability_and_unicode_order() {
        let mut records = vec![(2, 0), (1, 1), (2, 2), (1, 3)];
        stable_order(
            &mut records,
            |left, right| Ok(left.0.cmp(&right.0)),
            &WorkerPermit::for_test(),
        )
        .unwrap();
        assert_eq!(records, [(1, 1), (1, 3), (2, 0), (2, 2)]);
        let prefix = "λ".repeat(32768);
        assert_eq!(
            checked_text_order(
                &format!("{prefix}a"),
                &format!("{prefix}β"),
                &WorkerPermit::for_test()
            )
            .unwrap(),
            Ordering::Less
        );
    }
    #[test]
    fn serial_query_order_stops_after_worker_cancellation() {
        use crate::worker::WorkerJob;
        let (ready, entered) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let (finished, result) = std::sync::mpsc::channel();
        let job = WorkerJob::spawn("query ordering cancellation fixture", move |permit| {
            let mut records = (0..8192).rev().collect::<Vec<_>>();
            let mut comparisons = 0;
            let outcome = stable_order(
                &mut records,
                |left, right| {
                    comparisons += 1;
                    if comparisons == 1 {
                        ready.send(()).unwrap();
                        wait.recv().unwrap();
                    }
                    Ok(left.cmp(right))
                },
                permit,
            );
            finished.send((outcome, comparisons)).unwrap();
            Ok(())
        });
        entered.recv().unwrap();
        drop(job);
        release.send(()).unwrap();
        let (outcome, comparisons) = result.recv().unwrap();
        assert!(outcome.unwrap_err().contains("cancelled"));
        assert_eq!(comparisons, 1);
    }
}
