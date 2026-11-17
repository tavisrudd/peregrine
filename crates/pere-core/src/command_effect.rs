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

/// What a native command body reads: the buffer's source text and point,
/// borrowed for the call, the numeric prefix, and the text a prompt read
/// for the command ([`NativeAnswer::prompt`]), if it asked for one.
#[derive(Clone, Copy, Debug)]
pub struct CommandInput<'a> {
    pub text: &'a str,
    pub byte: usize,
    pub after: bool,
    pub prefix: i32,
    pub argument: Option<&'a str>,
}

/// One replacement of a [`FileEdit`]: `range` of the input text becomes
/// `text`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replacement {
    pub range: std::ops::Range<usize>,
    pub text: String,
}

/// Replace parts of the file the buffer shows, then land on `landing`, a
/// byte of the edited text, and echo `saved` once the buffer shows it.
/// Only native bodies can answer with one (window plan,
/// `decision-effect-file-edit-prompt`); the viewer's guarded file writer
/// applies it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileEdit {
    pub replacements: Vec<Replacement>,
    pub landing: usize,
    pub saved: String,
}

impl FileEdit {
    /// Whether the replacements are parts of `text`: each in bounds, on
    /// character boundaries and overlapping no other. Reads the ranges
    /// alone, so the applier checks an edit without building the edited
    /// text.
    pub fn valid(&self, text: &str) -> bool {
        let fits = |range: &std::ops::Range<usize>| {
            range.start <= range.end
                && text.is_char_boundary(range.start)
                && text.is_char_boundary(range.end)
        };
        self.replacements.iter().enumerate().all(|(index, one)| {
            fits(&one.range)
                && self.replacements[index + 1..].iter().all(|other| {
                    one.range.end <= other.range.start || other.range.end <= one.range.start
                })
        })
    }

    /// `text` with the replacements applied. The caller has checked that
    /// they are [`valid`](Self::valid) for `text`, or for a prefix of it;
    /// on any other text this panics.
    pub fn apply_valid(&self, text: &str) -> String {
        let mut ranges: Vec<_> = self.replacements.iter().collect();
        // An insertion before a replacement that starts at the same byte.
        ranges.sort_by_key(|replacement| (replacement.range.start, replacement.range.end));
        let mut edited = String::with_capacity(text.len());
        let mut copied = 0;
        for replacement in ranges {
            edited.push_str(&text[copied..replacement.range.start]);
            edited.push_str(&replacement.text);
            copied = replacement.range.end;
        }
        edited.push_str(&text[copied..]);
        edited
    }
}

/// Read one line in the minibuffer under `label`, starting from `initial`,
/// then run the same command again at `byte` with the text as its
/// [`CommandInput::argument`]. Native bodies only, like [`FileEdit`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    pub label: &'static str,
    pub initial: String,
    pub byte: usize,
}

/// A native body's whole answer: the [`Effects`] every command can return,
/// and the file edit and prompt only native bodies can. An extension's
/// answer decodes to [`Effects`] alone, so it cannot express either.
#[derive(Debug, Default)]
pub struct NativeAnswer {
    pub effects: Effects,
    edit: Option<FileEdit>,
    prompt: Option<Prompt>,
}

impl NativeAnswer {
    /// Empty the answer, keeping the effects' capacity.
    pub fn clear(&mut self) {
        self.effects.clear();
        self.edit = None;
        self.prompt = None;
    }

    /// Edit the buffer's file ([`FileEdit`]); a later call replaces it.
    pub fn edit_file(&mut self, edit: FileEdit) {
        self.edit = Some(edit);
    }

    /// Ask for the command's argument ([`Prompt`]); a later call replaces it.
    pub fn prompt(&mut self, label: &'static str, initial: String, byte: usize) {
        self.prompt = Some(Prompt {
            label,
            initial,
            byte,
        });
    }

    /// The file edit, taken for its writer.
    pub fn take_edit(&mut self) -> Option<FileEdit> {
        self.edit.take()
    }

    /// The prompt, taken for the minibuffer.
    pub fn take_prompt(&mut self) -> Option<Prompt> {
        self.prompt.take()
    }
}

impl std::ops::Deref for NativeAnswer {
    type Target = Effects;
    fn deref(&self) -> &Effects {
        &self.effects
    }
}

impl std::ops::DerefMut for NativeAnswer {
    fn deref_mut(&mut self) -> &mut Effects {
        &mut self.effects
    }
}

/// A native command body: it reads the input and appends its answer.
pub type NativeBody = fn(&CommandInput<'_>, &mut NativeAnswer);

/// A command a package defines with a native body, registered under the
/// package's namespace like an extension's command. The mode that owns it
/// names it in its descriptor's commands, and its keys bind it by name.
pub struct NativeCommand {
    pub namespace: &'static [&'static str],
    pub local: &'static str,
    /// The minor mode the command belongs to, as data: its name is then
    /// `<ns>/<mode>-<local>`, and it runs only while the mode is on.
    pub owner: Option<&'static crate::mode::MinorMode>,
    pub doc: &'static str,
    pub requires: &'static [crate::command_name::Requirement],
    /// The command reads the text a pending file edit replaces: while the
    /// file writer has an edit, prompt or queue for the window, the command
    /// waits in the writer's queue and runs in order after it.
    pub waits_for_edits: bool,
    pub body: NativeBody,
}

impl std::fmt::Debug for NativeCommand {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}/{}", self.namespace.join("/"), self.local)
    }
}

#[cfg(test)]
mod tests;
