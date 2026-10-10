; Locals for JavaScript, and the base of TypeScript's: see
; src/xref/locals.rs for the capture names.

[
  (program)
  (statement_block)
  (function_declaration)
  (generator_function_declaration)
  (function_expression)
  (arrow_function)
  (method_definition)
  (for_statement)
  (for_in_statement)
  (catch_clause)
] @local.scope

(variable_declarator name: (_) @local.definition) @local.declaration
; `var` is visible throughout its function.
(variable_declaration (variable_declarator name: (_) @local.definition.hoisted))
(formal_parameters (_) @local.definition)
(arrow_function parameter: (identifier) @local.definition)
(for_in_statement left: (_) @local.definition)
(catch_clause parameter: (_) @local.definition)
(function_declaration name: (identifier) @local.definition.outer)
(generator_function_declaration name: (identifier) @local.definition.outer)
(class_declaration name: (_) @local.definition)
