; Haskell declarations; expression and local binding contexts are excluded.
(header module: (module) @name) @definition.module
[(data_type name: (name) @name)
 (newtype name: (name) @name)
 (type_synonym name: (name) @name)] @definition.type
(class name: (name) @name) @definition.class

(declarations (decl/signature name: (variable) @name) @definition.function)
(declarations (decl/signature names: (binding_list name: (variable) @name)) @definition.function)
(declarations (decl/function name: (variable) @name) @definition.function)
(declarations (decl/function (infix operator: (infix_id (variable) @name))) @definition.function)
(declarations (decl/bind name: (variable) @name) @definition.variable)
(class_declarations (decl/signature name: (variable) @name) @definition.function)
(class_declarations (decl/signature names: (binding_list name: (variable) @name)) @definition.function)
(class_declarations (decl/function name: (variable) @name) @definition.function)
(class_declarations (decl/function (infix operator: (infix_id (variable) @name))) @definition.function)
(class_declarations (decl/bind name: (variable) @name) @definition.variable)
(instance_declarations (decl/function name: (variable) @name) @definition.function)
(instance_declarations (decl/function (infix operator: (infix_id (variable) @name))) @definition.function)
(instance_declarations (decl/bind name: (variable) @name) @definition.variable)

(data_constructor constructor: (prefix name: (constructor) @name)) @definition.variant
(data_constructor constructor: (infix operator: (infix_id (constructor) @name))) @definition.variant
(data_constructor constructor: (record name: (constructor) @name)) @definition.variant
(newtype_constructor name: (constructor) @name) @definition.variant
(gadt_constructor name: (constructor) @name) @definition.variant
(gadt_constructor names: (binding_list name: (constructor) @name)) @definition.variant
(field name: (field_name (variable) @name)) @definition.field
