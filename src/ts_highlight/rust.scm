; Prepended to tree-sitter-rust's highlight query: when two patterns capture
; the same node, the earlier pattern wins. The crate query lumps every keyword
; under `keyword`; these split storage keywords and modifiers the way bat's
; Rust grammar does, mark definition names, and fix four crate-query gaps:
; all-caps constants (the crate's pattern has a stray quote and never
; matches), method calls (the crate's earlier `property` pattern wins over its
; own `function.method`), closure parameters, and comparison and assignment
; operators.

["fn" "struct" "enum" "trait" "type" "impl" "mod" "let" "const" "static" "union" "macro_rules!"] @keyword.storage
["pub" "unsafe" "extern" "async" "move" "ref" "dyn" "default"] @keyword.modifier
(mutable_specifier) @keyword.modifier
(crate) @keyword.modifier
(self) @variable.builtin
(function_item name: (identifier) @function.definition)
(function_signature_item name: (identifier) @function.definition)
(struct_item name: (type_identifier) @type.definition)
(enum_item name: (type_identifier) @type.definition)
(trait_item name: (type_identifier) @type.definition)
((identifier) @constant (#match? @constant "^[A-Z][A-Z\\d_]+$"))
(call_expression function: (field_expression field: (field_identifier) @function.method))
(closure_parameters (identifier) @variable.parameter)
["=" "==" "!=" "<=" ">=" "&&" "||" "+" "-" "+=" "-=" "=>" "?"] @operator
(unary_expression "!" @operator)
