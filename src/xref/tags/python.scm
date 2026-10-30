; Authored for peregrine. Assignments are structural, not call-site text.
(function_definition name: (identifier) @name) @definition.function
(class_definition name: (identifier) @name) @definition.type
(assignment left: (identifier) @name) @definition.variable
((assignment left: (attribute object: (identifier) @guard attribute: (identifier) @name))
  @definition.field
  (#eq? @guard "self"))
