; Locals for Emacs Lisp: see src/xref/locals.rs for the capture names.

(source_file) @local.scope

(function_definition
  name: (symbol) @local.definition.outer) @local.scope
(function_definition parameters: (list (symbol) @local.definition))
(macro_definition
  name: (symbol) @local.definition.outer) @local.scope
(macro_definition parameters: (list (symbol) @local.definition))

; (let ((name value) name) body), let* and lambda's argument list.
(special_form ["let" "let*" "lambda" "condition-case"]) @local.scope
; A let binding is visible after the whole binding list, a let* binding
; after its own binding.
(special_form "let" . (list (list . (symbol) @local.definition)) @local.declaration)
(special_form "let" . (list (symbol) @local.definition) @local.declaration)
(special_form "let*" . (list (list . (symbol) @local.definition) @local.declaration))
(special_form "let*" . (list (symbol) @local.definition @local.declaration))
(special_form "lambda" . (list (symbol) @local.definition))
(special_form ["defvar" "defconst" "condition-case"] . (symbol) @local.definition)

; Binding macros: (dolist (name list) body), (when-let ((name value)) body).
((list . (symbol) @_form . (list . (symbol) @local.definition)) @local.scope
  (#any-of? @_form "dolist" "dotimes" "cl-dolist" "cl-dotimes"))
((list . (symbol) @_form . (list (list . (symbol) @local.definition))) @local.scope
  (#any-of? @_form "when-let" "when-let*" "if-let" "if-let*" "and-let*"
    "pcase-let" "pcase-let*" "cl-letf" "letrec"))
((list . (symbol) @_form . (symbol) @local.definition.outer) @local.scope
  (#any-of? @_form "defcustom" "defvar-local" "cl-defun" "cl-defmacro"
    "cl-defgeneric" "cl-defmethod" "defsubst"))
((list . (symbol) @_form . (symbol) . (list (symbol) @local.definition))
  (#any-of? @_form "cl-defun" "cl-defmacro" "cl-defmethod" "defsubst"))

; Top-level variables are visible throughout the file.
(source_file (special_form ["defvar" "defconst"] . (symbol) @local.definition.hoisted))
