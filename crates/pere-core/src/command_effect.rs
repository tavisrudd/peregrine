//! The command effect contract: what a command body returns for the viewer
//! to apply. Extension commands decode it from a guest's packed answer; a
//! native body writes it directly. One applier in the viewer publishes it.
//!
//! An effect names positions as source bytes and folds as indexes into the
//! outline the command saw, so a body needs no viewer type.

/// One effect, in the order the body produced it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Effect {
    /// Echo `count` bytes of [`Effects::messages`] from `first`; `level` 1
    /// is a warning and 2 an error.
    Message { first: u32, count: u32, level: u32 },
    /// Put point on the source byte, optionally pushing a mark first.
    MovePoint {
        byte: u32,
        after: bool,
        push_mark: bool,
    },
    /// Apply `count` of [`Effects::folds`] from `first`.
    SetFolds { first: u32, count: u32 },
}

/// Fold (`true`) or unfold an outline node by its index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FoldAssignment {
    pub node: u32,
    pub folded: bool,
}

/// A command's whole answer: its effects and the arenas they index.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Effects {
    pub effects: Vec<Effect>,
    pub messages: String,
    pub folds: Vec<FoldAssignment>,
    pub dropped_messages: u32,
}

impl Effects {
    /// Empty the answer, keeping its capacity for the next command.
    pub fn clear(&mut self) {
        self.effects.clear();
        self.messages.clear();
        self.folds.clear();
        self.dropped_messages = 0;
    }

    /// Echo `text` at `level` (0 a message, 1 a warning, 2 an error).
    pub fn message(&mut self, text: &str, level: u32) {
        let first = self.messages.len() as u32;
        self.messages.push_str(text);
        self.effects.push(Effect::Message {
            first,
            count: text.len() as u32,
            level,
        });
    }

    /// Put point on `byte`.
    pub fn move_point(&mut self, byte: usize, after: bool, push_mark: bool) {
        self.effects.push(Effect::MovePoint {
            byte: byte as u32,
            after,
            push_mark,
        });
    }

    /// The text of a [`Effect::Message`].
    pub fn message_text(&self, first: u32, count: u32) -> &str {
        &self.messages[first as usize..(first + count) as usize]
    }
}

#[cfg(test)]
mod tests;
