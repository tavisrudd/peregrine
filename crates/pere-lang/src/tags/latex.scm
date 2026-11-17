; Original peregrine definition query for codebook-tree-sitter-latex 0.6.1.
; Names and complete section/declaration extents feed shared navigation facts.

[(part text: (curly_group) @name)
 (chapter text: (curly_group) @name)
 (section text: (curly_group) @name)
 (subsection text: (curly_group) @name)
 (subsubsection text: (curly_group) @name)
 (paragraph text: (curly_group) @name)
 (subparagraph text: (curly_group) @name)] @definition.section

(label_definition name: (curly_group_label label: (label) @name)) @definition.label

[(new_command_definition declaration: (command_name) @name)
 (new_command_definition declaration: (curly_group_command_name command: (command_name) @name))
 (old_command_definition declaration: (command_name) @name)
 (let_command_definition declaration: (command_name) @name)] @definition.macro

(environment_definition name: (curly_group_text text: (text) @name)) @definition.environment
