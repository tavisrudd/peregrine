; Original peregrine definition query for tree-sitter-c 0.24.2.
; Names and full declaration extents feed the shared navigation facts.

(function_definition declarator: (function_declarator declarator: (identifier) @name)) @definition.function
(function_definition declarator: (pointer_declarator declarator: (function_declarator declarator: (identifier) @name))) @definition.function
(declaration declarator: (function_declarator declarator: (identifier) @name)) @definition.function
[(struct_specifier name: (type_identifier) @name body: (field_declaration_list))
 (union_specifier name: (type_identifier) @name body: (field_declaration_list))
 (enum_specifier name: (type_identifier) @name body: (enumerator_list))
 (type_definition declarator: (type_identifier) @name)] @definition.type
[(preproc_def name: (identifier) @name)
 (preproc_function_def name: (identifier) @name)] @definition.macro
(enumerator name: (identifier) @name) @definition.variant
(field_declaration declarator: (field_identifier) @name) @definition.field
(field_declaration declarator: (pointer_declarator declarator: (field_identifier) @name)) @definition.field
(translation_unit (declaration declarator: (identifier) @name) @definition.variable)
(translation_unit (declaration declarator: (init_declarator declarator: (identifier) @name)) @definition.variable)
(translation_unit (declaration declarator: (pointer_declarator declarator: (identifier) @name)) @definition.variable)
