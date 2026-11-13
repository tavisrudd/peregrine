//! JSON fixture: the viewer's traversal, compiled for the guest linkage.
mod alloc;
wit_bindgen::generate!({ world: "outline-mode", path: "../../wit" });
use exports::peregrine::ext::outline::{Guest, Packed};

/// Semantic label ranges supplied by the mode, independent of a tree or picker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelRole {
    Keyword,
    Name,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabelSpan {
    pub bytes: std::ops::Range<usize>,
    pub role: LabelRole,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Symbol {
    /// A buffer preamble, rather than a declaration from its parser.
    pub preamble: bool,
    pub line: usize,
    pub end_line: usize,
    pub depth: usize,
    pub label: String,
    pub qualified: String,
    pub label_spans: Vec<LabelSpan>,
    pub qualified_spans: Vec<LabelSpan>,
    /// Bare name that a `symbol:` path segment matches, without the kind
    /// word, generics or receiver: `fmt`, `Foo`, `Display for Foo`.
    pub name: String,
    /// Other names the same segment answers to, such as the self type of a
    /// trait impl or the entry name of a TOML array table.
    pub aliases: Vec<String>,
    /// A logical parent that is not an enclosing declaration, such as a Go
    /// method's receiver type. Paths treat it as one extra segment.
    pub scope: Option<String>,
}

const QUALIFIED_MAX: usize = 256;
#[path = "../../../src/outline/qualify.rs"]
mod qualification;
use qualification::qualify;
// The shared file also contains the built-in TOML linkage, unused by this
// JSON-only fixture; retaining it avoids a second traversal implementation.
#[allow(dead_code)]
#[path = "../../../../../src/source_outline/data.rs"]
mod data;

fn range(value: &str, source: &[u8], node: tree_sitter::Node<'_>, heap: &mut Vec<u8>) -> [u32; 3] {
    // Source ranges are an encoding optimization only. Bound the probe;
    // non-verbatim or later names use the heap with identical semantics.
    let start = node.start_byte();
    let end = node.end_byte().min(start.saturating_add(1024));
    if !value.is_empty() {
        if let Some(at) = source[start..end]
            .windows(value.len())
            .position(|w| w == value.as_bytes())
        {
            return [0, (start + at) as u32, value.len() as u32];
        }
    }
    let at = heap.len();
    heap.extend_from_slice(value.as_bytes());
    [1, at as u32, value.len() as u32]
}
struct Outline;
impl Guest for Outline {
    fn symbols(source: Vec<u8>) -> Packed {
        // A test input reaches an actual Wasm trap through the normal export.
        assert!(
            !source.starts_with(b"__pere_trap_outline__"),
            "outline fixture trap"
        );
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_json::LANGUAGE.into())
            .unwrap();
        let tree = parser.parse(&source, None).unwrap();
        let mut heap = b" / ".to_vec();
        let mut words = vec![0x504f5554, 1, 0, 0, 3, 0];
        let mut count = 0;
        data::json_emit(tree.root_node(), &source, |node, depth, entry, _parent| {
            let name = range(&entry.name, &source, node, &mut heap);
            let label = if entry.label == entry.name {
                [2, 0, 0]
            } else {
                range(&entry.label, &source, node, &mut heap)
            };
            let end = node.end_position();
            words.extend_from_slice(&[
                16 + 3 * entry.aliases.len() as u32,
                node.start_position().row as u32 + 1,
                (end.row + usize::from(end.column > 0)) as u32,
                depth as u32,
                0,
                name[0],
                name[1],
                name[2],
                label[0],
                label[1],
                label[2],
                2,
                0,
                0,
                entry.aliases.len() as u32,
                0,
            ]);
            for alias in entry.aliases {
                words.extend_from_slice(&range(&alias, &source, node, &mut heap));
            }
            let index = count;
            count += 1;
            index
        });
        words[2] = count as u32;
        alloc::keep(words.as_ptr(), heap.as_ptr());
        Packed { words, heap }
    }
}
export!(Outline);
