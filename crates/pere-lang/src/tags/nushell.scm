; Original peregrine definition query for nushell/tree-sitter-nu 4f577aaa735154f934594b598a69ed7b1b707cf6.
; Names and full declaration extents feed the shared navigation facts.

[(decl_def unquoted_name: (cmd_identifier) @name)
 (decl_extern unquoted_name: (cmd_identifier) @name)] @definition.function
[(decl_def quoted_name: (val_string (string_content) @name))
 (decl_extern quoted_name: (val_string (string_content) @name))] @definition.function
[(decl_module unquoted_name: (cmd_identifier) @name)
 (decl_module quoted_name: (val_string (string_content) @name))] @definition.module
[(decl_alias unquoted_name: (cmd_identifier) @name)
 (decl_alias quoted_name: (val_string (string_content) @name))] @definition.variable
[(stmt_const (identifier) @name)
 (stmt_const (val_variable name: (identifier) @name))] @definition.variable
