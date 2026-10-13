# Pinned Nushell grammar

Generated parser, external scanner, node schema, tree-sitter headers and MIT license are copied
unchanged from [nushell/tree-sitter-nu](https://github.com/nushell/tree-sitter-nu)
at revision `4f577aaa735154f934594b598a69ed7b1b707cf6`.
The source revision and license remain
independent of the local crate version, which upstream declares as 0.0.1.

The local Rust binding exposes the same `LanguageFn` as upstream. The local
build compiles only the pinned generated C sources, without runtime downloads,
parser generation or an additional tree-sitter runtime. Grammar ABI 15 is
accepted by the viewer's tree-sitter 0.26 runtime.
