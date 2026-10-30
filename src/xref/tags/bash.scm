; Original peregrine definition query for tree-sitter-bash 0.25.1.
; Names and full declaration extents feed the shared navigation facts.

(function_definition name: (word) @name) @definition.function
(variable_assignment name: (variable_name) @name) @definition.variable
