//! Bounded command contract. Guest execution and fault ownership stay in Host.
use super::{
    call::Policy,
    host::{Extension, Host},
};
use crate::worker::WorkerPermit;
use pere_ext::wasmtime::component::{ComponentType, Lift, Lower, WasmList};
use std::time::Duration;

pub(crate) const TEXT_LIMIT: usize = 1024 * 1024;
pub(crate) const NODE_LIMIT: usize = 4096;
pub(crate) const EFFECT_LIMIT: usize = 64;
pub(crate) const MESSAGE_LIMIT: usize = 16 * 1024;
pub(crate) const FOLD_LIMIT: usize = 4096;
pub(crate) const MAGIC: u32 = 0x50434d44;

#[derive(Clone, Copy, Debug, ComponentType, Lower)]
#[component(record)]
#[component(wasmtime_crate = pere_ext::wasmtime)]
pub(crate) struct Node {
    pub start: u32,
    pub end: u32,
    pub depth: u32,
}

#[derive(ComponentType, Lower)]
#[component(record)]
#[component(wasmtime_crate = pere_ext::wasmtime)]
pub(crate) struct Snapshot {
    pub window: u64,
    pub buffer: u64,
    pub generation: u64,
    #[component(name = "outline-generation")]
    pub outline_generation: u64,
    pub byte: u32,
    pub after: bool,
    pub prefix: i32,
    pub text: Vec<u8>,
    pub nodes: Vec<Node>,
}
impl Snapshot {
    /// One charged, byte-preserving sanitation path for every command source.
    pub(crate) fn with_text(mut self, source: &[u8]) -> Result<Self, String> {
        if source.len() > TEXT_LIMIT {
            return Err("Extension command snapshot exceeds its bound".into());
        }
        self.text
            .try_reserve_exact(source.len())
            .map_err(|_| "Text snapshot allocation refused")?;
        self.text.extend_from_slice(source);
        pere_text::sanitize_bytes(&mut self.text);
        self.validate().map_err(str::to_owned)?;
        Ok(self)
    }
    pub(crate) fn validate(&self) -> Result<&str, &'static str> {
        if self.text.len() > TEXT_LIMIT || self.nodes.len() > NODE_LIMIT {
            return Err("Extension command snapshot exceeds its bound");
        }
        let text = std::str::from_utf8(&self.text).map_err(|_| "Invalid snapshot UTF-8")?;
        if !text.is_char_boundary(self.byte as usize) {
            return Err("Invalid snapshot point");
        }
        for node in &self.nodes {
            if node.start > node.end
                || !text.is_char_boundary(node.start as usize)
                || !text.is_char_boundary(node.end as usize)
            {
                return Err("Invalid snapshot outline range");
            }
        }
        Ok(text)
    }
}

#[derive(ComponentType, Lift)]
#[component(record)]
#[component(wasmtime_crate = pere_ext::wasmtime)]
struct Packed {
    words: WasmList<u32>,
    heap: WasmList<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct FoldAssignment {
    pub node: u32,
    pub folded: bool,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum Effect {
    Message {
        first: u32,
        count: u32,
        level: u32,
    },
    MovePoint {
        byte: u32,
        after: bool,
        push_mark: bool,
    },
    SetFolds {
        first: u32,
        count: u32,
    },
}
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct Effects {
    pub effects: Vec<Effect>,
    pub messages: String,
    pub folds: Vec<FoldAssignment>,
    pub dropped_messages: u32,
}

fn reserve<T>(values: &mut Vec<T>, count: usize) -> Result<(), &'static str> {
    values
        .try_reserve_exact(count)
        .map_err(|_| "Extension command allocation refused")
}
fn range(first: u32, count: u32, len: usize) -> Result<std::ops::Range<usize>, &'static str> {
    let first = first as usize;
    let end = first
        .checked_add(count as usize)
        .filter(|end| *end <= len)
        .ok_or("Extension command range outside arena")?;
    Ok(first..end)
}
fn decode(
    words: &[u32],
    heap: &[u8],
    snapshot: &Snapshot,
    permit: &WorkerPermit,
) -> Result<Effects, &'static str> {
    decode_with_message_capacity(words, heap, snapshot, permit, MESSAGE_LIMIT)
}
fn decode_with_message_capacity(
    words: &[u32],
    heap: &[u8],
    snapshot: &Snapshot,
    permit: &WorkerPermit,
    message_capacity: usize,
) -> Result<Effects, &'static str> {
    let source = snapshot.validate()?;
    if words.len() < 4 || words[0] != MAGIC || words[1] != 1 {
        return Err("Invalid command effect header");
    }
    let count = words[2] as usize;
    let assignments = words[3] as usize;
    if count > EFFECT_LIMIT || assignments > FOLD_LIMIT || heap.len() > MESSAGE_LIMIT {
        return Err("Extension command answer exceeds its bound");
    }
    if words.len() != 4 + 8 * count + 2 * assignments {
        return Err("Invalid command effect framing");
    }
    let messages = std::str::from_utf8(heap).map_err(|_| "Invalid message UTF-8")?;
    // Complete validation precedes every allocation and all adoption.
    for record in words[4..4 + 8 * count].as_chunks::<8>().0 {
        if permit.cancelled() {
            return Err("Command decoding cancelled");
        }
        let owner = record[1] as u64 | (record[2] as u64) << 32;
        let generation = record[3] as u64 | (record[4] as u64) << 32;
        let (first, size, flags) = (record[5], record[6], record[7]);
        match record[0] {
            0 if owner == 0 && generation == 0 && flags <= 2 => {
                let bytes = range(first, size, heap.len())?;
                if !messages.is_char_boundary(bytes.start)
                    || !messages.is_char_boundary(bytes.end)
                    || messages[bytes].chars().any(char::is_control)
                {
                    return Err("Invalid command message");
                }
            }
            1 if owner == snapshot.window
                && generation == snapshot.generation
                && size == 0
                && flags & !3 == 0 =>
            {
                if !source.is_char_boundary(first as usize) {
                    return Err("Invalid effect point");
                }
            }
            2 if owner == snapshot.buffer
                && generation == snapshot.outline_generation
                && flags == 0 =>
            {
                range(first, size, assignments)?;
            }
            _ => return Err("Invalid command effect or stale reference"),
        }
    }
    for pair in words[4 + 8 * count..].as_chunks::<2>().0.iter() {
        if pair[0] as usize >= snapshot.nodes.len() || pair[1] > 1 {
            return Err("Invalid fold assignment");
        }
    }
    let mut result = Effects {
        effects: Vec::new(),
        messages: String::new(),
        folds: Vec::new(),
        dropped_messages: 0,
    };
    reserve(&mut result.effects, count)?;
    reserve(&mut result.folds, assignments)?;
    let messages_fit =
        heap.len() <= message_capacity && result.messages.try_reserve_exact(heap.len()).is_ok();
    if messages_fit {
        result.messages.push_str(messages);
    }
    for record in words[4..4 + 8 * count].as_chunks::<8>().0 {
        if record[0] == 0 && !messages_fit {
            result.dropped_messages += 1;
            continue;
        }
        result.effects.push(match record[0] {
            0 => Effect::Message {
                first: record[5],
                count: record[6],
                level: record[7],
            },
            1 => Effect::MovePoint {
                byte: record[5],
                after: record[7] & 1 != 0,
                push_mark: record[7] & 2 != 0,
            },
            2 => Effect::SetFolds {
                first: record[5],
                count: record[6],
            },
            _ => unreachable!("validated tag"),
        });
    }
    result.folds.extend(
        words[4 + 8 * count..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| FoldAssignment {
                node: pair[0],
                folded: pair[1] != 0,
            }),
    );
    Ok(result)
}

pub(crate) fn run(
    host: &Host,
    extension: &Extension,
    name: &'static str,
    snapshot: &Snapshot,
    budget: Duration,
    permit: &WorkerPermit,
) -> Result<Effects, super::call::GuestError> {
    host.call(
        permit,
        extension,
        name,
        Policy::Budget(budget),
        |store, instance| {
            snapshot
                .validate()
                .map_err(pere_ext::wasmtime::Error::msg)?;
            let (_, interface) = instance
                .get_export(&mut *store, None, "peregrine:ext/command@0.1.0")
                .ok_or_else(|| pere_ext::wasmtime::Error::msg("Missing command interface"))?;
            let (_, function) = instance
                .get_export(&mut *store, Some(&interface), "run")
                .ok_or_else(|| pere_ext::wasmtime::Error::msg("Missing command run"))?;
            let function = instance
                .get_typed_func::<(&str, &Snapshot), (Result<Packed, WasmList<u8>>,)>(
                    &mut *store,
                    function,
                )?;
            let (answer,) = function.call(&mut *store, (name, snapshot))?;
            match answer {
                Ok(answer) => decode(
                    answer.words.as_le_slice(&*store),
                    answer.heap.as_le_slice(&*store),
                    snapshot,
                    permit,
                )
                .map_err(pere_ext::wasmtime::Error::msg),
                Err(error) => {
                    let bytes = error.as_le_slice(&*store);
                    let text = if bytes.len() <= MESSAGE_LIMIT {
                        std::str::from_utf8(bytes).unwrap_or("Guest command refused")
                    } else {
                        "Guest command error exceeds its bound"
                    };
                    Err(pere_ext::wasmtime::Error::msg(text.to_owned()))
                }
            }
        },
    )
}

#[cfg(test)]
pub(crate) mod tests;
