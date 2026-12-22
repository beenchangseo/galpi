; Nodes that exist only in the JavaScript grammar. The TypeScript grammar names the same things differently (typescript.scm).

; Functions held in class properties are read as methods.
(field_definition
  property: (property_identifier) @name
  value: [(arrow_function) (function_expression)]) @definition.method

(field_definition) @this.scope
(field_definition "static") @static

; Functions of an object held directly in a variable are that variable's members, called directly on the variable name.
(variable_declarator value: (object) @members.static)
