; Authored for peregrine. Generic list forms use their defining head symbol.
(function_definition name: (symbol) @name) @definition.function
(macro_definition name: (symbol) @name) @definition.macro
; The grammar parses these heads as special_form, not list symbols.
(special_form "defvar" (symbol) @name) @definition.variable
(special_form "defconst" (symbol) @name) @definition.variable
((list (symbol) @guard (symbol) @name)
  @definition.variable
  (#match? @guard "^(defvar|defvar-local|defconst|defcustom|defface|defgroup)$"))
((list (symbol) @guard (symbol) @name)
  @definition.type
  (#match? @guard "^(cl-defstruct|defclass)$"))
((list (symbol) @guard (symbol) @name)
  @definition.module
  (#match? @guard "^(use-package|provide)$"))
