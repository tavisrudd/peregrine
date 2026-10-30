; Original peregrine locals query for tree-sitter-lean4 0.3.0.
; Capture semantics belong to the shared resolver in src/xref/locals.rs.

[(module)
 (definition)
 (opaque)
 (where_decl)
 (fun)
 (let)
 (do)
 (for_in)] @local.scope

(where_decl name: (identifier) @local.definition.outer)

; Only binder names are definitions; their types and default values are skipped.
(definition binders: (_) @local.definition)
(opaque binders: (_) @local.definition)
(where_decl binders: (_) @local.definition)
(fun binders: (_) @local.definition)

; The value finishes before the new let binding becomes visible in its body.
(let name: (identifier) @local.definition value: (_) @local.declaration)
(let pattern: (tuple_pattern) @local.definition value: (_) @local.declaration)
(let parameters: (_) @local.definition)
[(let_mut name: (identifier) @local.definition)
 (let_bind name: (_) @local.definition)
 (do_let pattern: (_) @local.definition)] @local.declaration
(for_in var: (_) @local.definition iterable: (_) @local.declaration)
