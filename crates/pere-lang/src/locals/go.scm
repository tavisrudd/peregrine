; Locals for Go: see src/xref/locals.rs for the capture names.

[
  (source_file)
  (function_declaration)
  (method_declaration)
  (func_literal)
  (block)
  (if_statement)
  (for_statement)
  (expression_switch_statement)
  (type_switch_statement)
  (expression_case)
  (type_case)
  (communication_case)
] @local.scope

(function_declaration name: (identifier) @local.definition.outer)
(parameter_declaration name: (identifier) @local.definition)
(variadic_parameter_declaration name: (identifier) @local.definition)
(short_var_declaration left: (expression_list) @local.definition) @local.declaration
(var_spec name: (identifier) @local.definition)
(const_spec name: (identifier) @local.definition)
(range_clause left: (expression_list) @local.definition)
(type_switch_statement alias: (expression_list) @local.definition)
(receive_statement left: (expression_list) @local.definition)

; Package-level names are visible throughout the file.
(source_file (var_declaration (var_spec name: (identifier) @local.definition.hoisted)))
(source_file (var_declaration (var_spec_list (var_spec name: (identifier) @local.definition.hoisted))))
(source_file (const_declaration (const_spec name: (identifier) @local.definition.hoisted)))
