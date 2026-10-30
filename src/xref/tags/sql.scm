; Original peregrine definition query for tree-sitter-sequel 0.3.11.
; Names and full declaration extents feed the shared navigation facts.

[(create_table (object_reference name: (identifier) @name))
 (create_view (object_reference name: (identifier) @name))
 (create_materialized_view (object_reference name: (identifier) @name))
 (create_type name: (identifier) @name)] @definition.type
(create_function (keyword_function) . (object_reference name: (identifier) @name)) @definition.function
(create_index column: (identifier) @name) @definition.variable
(create_sequence (keyword_sequence) . (object_reference name: (identifier) @name)) @definition.variable
(create_database name: (identifier) @name) @definition.module
(column_definition name: (identifier) @name) @definition.field
