; Original peregrine locals query for tree-sitter-c 0.24.2.
; Capture semantics belong to the shared resolver in src/xref/locals.rs.

[(translation_unit)
 (function_definition)
 (compound_statement)
 (for_statement)] @local.scope

(function_definition declarator: (function_declarator declarator: (identifier) @local.definition.outer))
(function_definition declarator: (pointer_declarator declarator: (function_declarator declarator: (identifier) @local.definition.outer)))
(parameter_declaration declarator: (_) @local.definition)
; C introduces a name after its declarator, before its initializer. Array sizes
; remain part of the declarator and therefore still see an outer binding.
(declaration declarator: [(identifier) (pointer_declarator) (array_declarator)
                         (function_declarator) (parenthesized_declarator)]
             @local.definition @local.declaration)
(declaration declarator: (init_declarator declarator: (_)
                         @local.definition @local.declaration))
