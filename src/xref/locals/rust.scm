; Locals for Rust: see src/xref/locals.rs for the capture names.

[
  (source_file)
  (mod_item)
  (impl_item)
  (trait_item)
  (function_item)
  (closure_expression)
  (block)
  (if_expression)
  (while_expression)
  (for_expression)
  (match_arm)
] @local.scope

(let_declaration pattern: (_) @local.definition) @local.declaration
(let_condition pattern: (_) @local.definition) @local.declaration
(parameter pattern: (_) @local.definition)
(closure_parameters (_) @local.definition)
(for_expression pattern: (_) @local.definition)
(match_arm pattern: (match_pattern) @local.definition)

(function_item name: (identifier) @local.definition.outer)
(const_item name: (identifier) @local.definition.hoisted)
(static_item name: (identifier) @local.definition.hoisted)
(macro_definition name: (identifier) @local.definition.hoisted)
