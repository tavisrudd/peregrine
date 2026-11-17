; Locals for Python: see src/xref/locals.rs for the capture names.

; A class body's names are not visible inside its methods.
(class_definition) @local.scope.shallow

[
  (module)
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
; Module-level names are visible in functions defined before them.
(module (expression_statement (assignment left: (_) @local.definition.hoisted)))
(for_statement left: (_) @local.definition)
; A comprehension's variables are visible in the expression before them.
(for_in_clause left: (_) @local.definition.hoisted)
(as_pattern alias: (as_pattern_target) @local.definition)
(named_expression name: (identifier) @local.definition)
