; Nodes that exist only in the JavaScript grammar. The TypeScript grammar names the same things differently (typescript.scm).

; Functions held in class properties are read as methods.
(field_definition
  property: (property_identifier) @name
  value: [(arrow_function) (function_expression)]) @definition.method

(field_definition) @this.scope
(field_definition "static") @static

; Functions of an object held directly in a variable are that variable's members, called directly on the variable name.
(variable_declarator value: (object) @members.static)

; Written types. JavaScript has no place to write types; only the T of a value held from new T() and names written after extends are read (typescript.scm).
(variable_declarator name: (identifier) @typed value: (new_expression constructor: (identifier) @type))
; Variables holding a function's result. The type is the called function's return type ("returned values" in javascript.scm).
(variable_declarator name: (identifier) @valued value: (_) @value)
; Other files reach a top-level one through the call that made its value (export const serializer = manager.serializer()).
(program (lexical_declaration (variable_declarator name: (identifier) @valued.held value: [(call_expression) (await_expression)])))
(program (export_statement declaration: (lexical_declaration (variable_declarator name: (identifier) @valued.held value: [(call_expression) (await_expression)]))))
; Properties record their name even when the type cannot be read, so members of that name are not looked up in ancestors.
(field_definition property: (property_identifier) @field)
(field_definition property: (property_identifier) @field value: (new_expression constructor: (identifier) @type))
; Properties holding a function's result. this.x.f() in the same class goes through the call that produced it.
(field_definition property: (property_identifier) @valued value: (_) @value)
(field_definition value: (identifier) @base.name)
; The first parameter of a function passed to a built-in method that receives array elements one by one is that array's element (same as typescript.scm).
(call_expression
  function: (member_expression object: (_) @value property: (property_identifier) @_each)
  arguments: (arguments . [
    (arrow_function parameters: (formal_parameters . (identifier) @valued.element))
    (arrow_function parameter: (identifier) @valued.element)
    (function_expression parameters: (formal_parameters . (identifier) @valued.element))])
  (#any-of? @_each "forEach" "map" "filter" "find" "findLast" "some" "every" "flatMap" "findIndex" "findLastIndex"))
[(class_declaration (class_heritage (identifier) @type)) (class (class_heritage (identifier) @type))] @extends
