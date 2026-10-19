//! C641 spike, test-only: the runtime a generated highlight matcher calls.
//!
//! [`run`] walks the nodes of a tree that intersect a byte range, keeping the
//! chain of ancestors with each one's field in its parent, and calls the
//! generated `visit` for every node. `visit` dispatches on the node's kind
//! and checks each pattern that can capture a node of that kind: ancestor
//! kinds and fields through [`Walk::kind`] and [`Walk::field`], ordered
//! sibling and child steps through [`children_match`], and text predicates
//! through [`Walk::text`] and [`Re`]. Nothing here knows a grammar.

use std::{ops::Range, sync::OnceLock};

use tree_sitter::{Node, TreeCursor};

/// A node and its field in its parent (zero for none).
#[derive(Clone, Copy, Debug)]
pub(super) struct Frame<'t> {
    pub(super) node: Node<'t>,
    pub(super) field: u16,
}

/// Where a capture goes: the captured node, its pattern index and its
/// capture index, numbered as `Query` numbers them.
pub(super) type Emit<'e, 't> = dyn FnMut(Node<'t>, u32, u32) + 'e;

/// A generated check of one query step against one child.
pub(super) type StepFn = for<'t> fn(&mut Walk<'t>, Frame<'t>) -> bool;

/// The walk's state as `visit` sees it.
pub(super) struct Walk<'t> {
    text: &'t [u8],
    /// The visited node's ancestors, root first; the last is the node itself.
    stack: Vec<Frame<'t>>,
    /// Child lists in use by nested [`children_match`] calls, recycled.
    pool: Vec<Vec<Frame<'t>>>,
    /// Lists a node's children with their fields.
    scratch: TreeCursor<'t>,
}

impl<'t> Walk<'t> {
    /// The visited node.
    pub(super) fn node(&self) -> Node<'t> {
        self.stack[self.stack.len() - 1].node
    }

    /// The ancestor `up` levels above the visited node (zero is the node).
    pub(super) fn up(&self, up: usize) -> Option<Node<'t>> {
        let len = self.stack.len();
        (up < len).then(|| self.stack[len - 1 - up].node)
    }

    /// The ancestor `up` levels above the visited node, which exists.
    pub(super) fn ancestor(&self, up: usize) -> Node<'t> {
        self.stack[self.stack.len() - 1 - up].node
    }

    /// The kind of the ancestor `up` levels above the visited node, or zero
    /// (no node has kind zero) above the root.
    pub(super) fn kind(&self, up: usize) -> u16 {
        self.up(up).map_or(0, |node| node.kind_id())
    }

    /// The field of the ancestor `up` levels above the visited node in its
    /// own parent, or zero.
    pub(super) fn field(&self, up: usize) -> u16 {
        let len = self.stack.len();
        if up < len {
            self.stack[len - 1 - up].field
        } else {
            0
        }
    }

    /// The source text of `node`.
    pub(super) fn text(&self, node: Node<'t>) -> &'t [u8] {
        &self.text[node.start_byte()..node.end_byte()]
    }

    fn children(&mut self, node: Node<'t>) -> Vec<Frame<'t>> {
        let mut kids = self.pool.pop().unwrap_or_default();
        kids.clear();
        self.scratch.reset(node);
        if self.scratch.goto_first_child() {
            loop {
                kids.push(Frame {
                    node: self.scratch.node(),
                    field: self.scratch.field_id().map_or(0, |id| id.get()),
                });
                if !self.scratch.goto_next_sibling() {
                    break;
                }
            }
        }
        kids
    }
}

/// Whether the steps `steps` (indices, tested by `test`) match `kids` in
/// order, not necessarily adjacent, as tree-sitter matches a node's child
/// patterns. Leftmost-first is enough: each step tests one child on its own.
fn subsequence<'t>(
    walk: &mut Walk<'t>,
    kids: &[Frame<'t>],
    steps: Range<usize>,
    test: &mut dyn FnMut(&mut Walk<'t>, usize, Frame<'t>) -> bool,
) -> bool {
    let mut at = 0;
    'steps: for step in steps {
        while at < kids.len() {
            at += 1;
            if test(walk, step, kids[at - 1]) {
                continue 'steps;
            }
        }
        return false;
    }
    true
}

/// Whether the child `steps` of a pattern step match the children of
/// `node`. With `fixed = Some((index, child))`, step `index` is already
/// matched by `child` (the path to the captured node), so the steps before
/// it must match children before `child` and the rest children after it.
pub(super) fn children_match<'t>(
    walk: &mut Walk<'t>,
    node: Node<'t>,
    steps: &[StepFn],
    fixed: Option<(usize, Node<'t>)>,
) -> bool {
    children_match_by(walk, node, steps.len(), fixed, &mut |walk, step, kid| {
        steps[step](walk, kid)
    })
}

/// [`children_match`] for `count` steps tested by `test` (step index and
/// child), as the generator's interpreting oracle calls it.
pub(super) fn children_match_by<'t>(
    walk: &mut Walk<'t>,
    node: Node<'t>,
    count: usize,
    fixed: Option<(usize, Node<'t>)>,
    test: &mut dyn FnMut(&mut Walk<'t>, usize, Frame<'t>) -> bool,
) -> bool {
    let kids = walk.children(node);
    let found = match fixed {
        None => subsequence(walk, &kids, 0..count, test),
        Some((index, child)) => kids
            .iter()
            .position(|kid| kid.node == child)
            .is_some_and(|at| {
                subsequence(walk, &kids[..at], 0..index, test)
                    && subsequence(walk, &kids[at + 1..], index + 1..count, test)
            }),
    };
    walk.pool.push(kids);
    found
}

/// Calls `visit` for every node of the tree under `root` that intersects
/// `range` (byte offsets into `text`), parents before children.
pub(super) fn run<'t>(
    root: Node<'t>,
    text: &'t [u8],
    range: Range<usize>,
    mut visit: impl FnMut(&mut Walk<'t>, &mut Emit<'_, 't>),
    emit: &mut Emit<'_, 't>,
) {
    let mut walk = Walk {
        text,
        stack: Vec::with_capacity(64),
        pool: Vec::new(),
        scratch: root.walk(),
    };
    let mut cursor = root.walk();
    let frame = |cursor: &TreeCursor<'t>| Frame {
        node: cursor.node(),
        field: cursor.field_id().map_or(0, |id| id.get()),
    };
    walk.stack.push(frame(&cursor));
    visit(&mut walk, emit);
    loop {
        let node = cursor.node();
        let down = if range.start > node.start_byte() {
            cursor.goto_first_child_for_byte(range.start).is_some()
        } else {
            cursor.goto_first_child()
        };
        if down {
            if cursor.node().start_byte() < range.end {
                walk.stack.push(frame(&cursor));
                visit(&mut walk, emit);
                continue;
            }
            cursor.goto_parent();
        }
        // Next: the nearest following sibling of this node or an ancestor.
        loop {
            if walk.stack.len() == 1 {
                return;
            }
            walk.stack.pop();
            if cursor.goto_next_sibling() && cursor.node().start_byte() < range.end {
                walk.stack.push(frame(&cursor));
                visit(&mut walk, emit);
                break;
            }
            cursor.goto_parent();
        }
    }
}

/// One step of a translated `#match?` regex.
#[derive(Debug)]
pub(super) enum Atom {
    /// `^`: the start of the text.
    Start,
    /// `$`: the end of the text.
    End,
    /// An ASCII byte set (bit `b` for byte `b`), repeated `min..=max` times.
    Set { bits: u128, min: u32, max: u32 },
}

/// A `#match?` regex translated at generation time into byte steps, so the
/// first frame compiles no regex. The steps decide exactly for ASCII text;
/// when the regex can match non-ASCII characters (`\d`, `\w`, case folding)
/// and the text is not ASCII, the regex itself is compiled on first use.
pub(super) struct Re {
    pub(super) pattern: &'static str,
    pub(super) atoms: &'static [Atom],
    /// The steps also decide non-ASCII text: every set is pure ASCII.
    pub(super) ascii_only: bool,
    /// The regex fits the steps at all; if not, it is always compiled.
    pub(super) translated: bool,
    pub(super) fallback: OnceLock<regex::bytes::Regex>,
}

impl Re {
    pub(super) fn is_match(&self, text: &[u8]) -> bool {
        if !self.translated || !self.ascii_only && !text.is_ascii() {
            return self
                .fallback
                .get_or_init(|| regex::bytes::Regex::new(self.pattern).expect("regex compiles"))
                .is_match(text);
        }
        (0..=text.len()).any(|start| matches_at(self.atoms, text, start))
    }
}

fn matches_at(atoms: &[Atom], text: &[u8], at: usize) -> bool {
    let Some((atom, rest)) = atoms.split_first() else {
        return true;
    };
    match atom {
        Atom::Start => at == 0 && matches_at(rest, text, at),
        Atom::End => at == text.len() && matches_at(rest, text, at),
        Atom::Set { bits, min, max } => {
            let mut count = 0;
            let mut end = at;
            while count < *max && end < text.len() && text[end] < 128 && bits >> text[end] & 1 == 1
            {
                count += 1;
                end += 1;
            }
            // Greedy, backing off to `min`.
            (*min..=count)
                .rev()
                .any(|taken| matches_at(rest, text, at + taken as usize))
        }
    }
}
