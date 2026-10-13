# Pinned Lean 4 grammar

Parser, scanner, node schema and tree-sitter headers are copied unchanged from
[tree-sitter-lean4 0.3.0](https://crates.io/crates/tree-sitter-lean4/0.3.0),
crate SHA-256 `5e4754e1403ae141b9e66c49c0374f09f87122f6b03c41c624c84ab890966d8a`. The published archive records upstream revision
`7ab42b353b3b26cb1e58baf2b7b1d64ab4f4411f` with a dirty working tree;
the archive checksum, rather than that revision alone, identifies these files.

Upstream: https://github.com/wvhulle/tree-sitter-lean. Its Cargo metadata and
README declare the MIT license, but the published archive and upstream repository
supply no separate license file or copyright notice. The upstream package names
Willem Vanhulle as its author and describes its basis in Julian's Lean grammar.
These declarations are preserved here without inventing an upstream notice.

The local Rust binding exposes `LanguageFn` instead of upstream's tree-sitter
0.25 `Language`. It links the existing tree-sitter runtime once. The local build
compiles the pinned generated C sources; it never generates or downloads a
parser. Grammar ABI 15 is accepted by the viewer's tree-sitter 0.26 runtime.

Lean's extensible syntax is not fully represented by this grammar. This parser
provides syntactic navigation, not Lean elaboration or proof checking.
