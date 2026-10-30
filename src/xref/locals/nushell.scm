; Original peregrine locals query for nushell/tree-sitter-nu 4f577aaa735154f934594b598a69ed7b1b707cf6.
; Capture semantics belong to the shared resolver in src/xref/locals.rs.

[(nu_script)
 (decl_def)
 (decl_module)
 (block)
 (val_closure)
 (ctrl_for)] @local.scope

(decl_def unquoted_name: (cmd_identifier) @local.definition.outer)
(decl_module unquoted_name: (cmd_identifier) @local.definition.outer)
(parameter param_name: (identifier) @local.definition)
; The pinned parser emits var_name/dollar_name fields through a hidden rule;
; direct children are reliable when its field-query metadata rejects them.
[(stmt_let (identifier) @local.definition)
 (stmt_let (val_variable name: (identifier) @local.definition))
 (stmt_mut (identifier) @local.definition)
 (stmt_mut (val_variable name: (identifier) @local.definition))
 (stmt_const (identifier) @local.definition)
 (stmt_const (val_variable name: (identifier) @local.definition))] @local.declaration
[(ctrl_for . (identifier) @local.definition iterable: (_) @local.declaration)
 (ctrl_for . (val_variable name: (identifier) @local.definition)
           iterable: (_) @local.declaration)]
