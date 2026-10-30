; Original peregrine definition query for tree-sitter-lean4 0.3.0.
; Names and full declaration extents feed the shared navigation facts.

(definition kind: ["def" "abbrev" "lemma"] name: [(identifier) (escaped_identifier)] @name.dotted) @definition.function
(definition kind: "theorem" name: [(identifier) (escaped_identifier)] @name.dotted) @definition.theorem
(opaque name: [(identifier) (escaped_identifier)] @name.dotted) @definition.function
(axiom name: [(identifier) (escaped_identifier)] @name.dotted) @definition.variable
[(structure name: (identifier) @name)
 (inductive name: (identifier) @name)
 (class_inductive name: (identifier) @name)] @definition.type
(namespace name: [(identifier) (escaped_identifier)] @name.dotted) @definition.module
(structure_field name: (identifier) @name) @definition.field
