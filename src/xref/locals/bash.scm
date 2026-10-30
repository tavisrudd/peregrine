; Original peregrine locals query for tree-sitter-bash 0.25.1.
; Capture semantics belong to the shared resolver in src/xref/locals.rs.

[(program)
 (function_definition)
 (subshell)] @local.scope

; Ordinary file-level assignments bind ordered names. Shell brace groups do not
; introduce a scope. Assignments inside functions are not invented local bindings.
(program (variable_assignment name: (variable_name) @local.definition) @local.declaration)
(program (declaration_command (variable_assignment name: (variable_name) @local.definition)) @local.declaration)
(program (declaration_command (variable_name) @local.definition) @local.declaration)

; Only the explicit local builtin introduces a function-local variable here.
(declaration_command "local" (variable_assignment name: (variable_name) @local.definition)) @local.declaration
(declaration_command "local" (variable_name) @local.definition) @local.declaration
