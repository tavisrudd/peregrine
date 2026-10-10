; Locals for Python: see src/xref/locals.rs for the capture names.

[
  (module)
  (class_definition)
  (function_definition)
  (lambda)
  (list_comprehension)
  (set_comprehension)
  (dictionary_comprehension)
  (generator_expression)
] @local.scope

(function_definition name: (identifier) @local.definition.outer)
(class_definition name: (identifier) @local.definition.outer)
(parameters (_) @local.definition)
(lambda_parameters (_) @local.definition)
(assignment left: (_) @local.definition) @local.declaration
(for_statement left: (_) @local.definition)
(for_in_clause left: (_) @local.definition)
(as_pattern alias: (as_pattern_target) @local.definition)
(named_expression name: (identifier) @local.definition)
(global_statement (identifier) @local.definition)
