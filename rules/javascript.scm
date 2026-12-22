; Rules added to those shipped with the grammar library (tags.scm, locals.scm). Shared by JavaScript and TypeScript.

; A declared name is bound to the scope around its declaration.
(function_declaration name: (identifier) @local.declaration)
(generator_function_declaration name: (identifier) @local.declaration)
(class_declaration name: (_) @local.declaration)

; Names the grammar package's scope rules miss. Missing one would wrongly link calls of a name rebound inside to the outer definition.
; const { f } = x and function g({ f }) {}
(shorthand_property_identifier_pattern) @local.definition
; f => f()
(arrow_function parameter: (identifier) @local.definition)
; (...fs) => and [a, ...rest]
(rest_pattern (identifier) @local.definition)
(catch_clause parameter: (identifier) @local.definition)
; for (const f of fs) f()
(for_in_statement left: (identifier) @local.definition)

; The name of a named function expression refers to itself inside that function.
(function_expression name: (identifier) @local.definition)

; Names bound in loops and catch apply only inside them.
[(for_statement) (for_in_statement) (catch_clause)] @local.scope

; Top-level variables are definitions. Used to link calls of variables wrapping a function (memo(F), styled.div`..`) and calls of functions held in objects.
(program [
  (lexical_declaration (variable_declarator name: (identifier) @name) @definition.variable)
  (variable_declaration (variable_declarator name: (identifier) @name) @definition.variable)
  (export_statement declaration: [
    (lexical_declaration (variable_declarator name: (identifier) @name) @definition.variable)
    (variable_declaration (variable_declarator name: (identifier) @name) @definition.variable)
  ])
])
; Destructured exported top-level variables (`export const { a, b: c } = x`, `export const [d] = y`).
; Captured on the binding node itself so each exported name keeps its own line range and does not enclose RHS bodies.
(program (export_statement declaration: [
  (lexical_declaration (variable_declarator name: (object_pattern [
    (shorthand_property_identifier_pattern) @name @local.definition @definition.variable
    (pair_pattern value: (identifier) @name @local.definition) @definition.variable
    (object_assignment_pattern left: (shorthand_property_identifier_pattern) @name @local.definition) @definition.variable
    (pair_pattern value: (assignment_pattern left: (identifier) @name @local.definition)) @definition.variable
    (rest_pattern (identifier) @name @local.definition) @definition.variable
  ])))
  (variable_declaration (variable_declarator name: (object_pattern [
    (shorthand_property_identifier_pattern) @name @local.definition @definition.variable
    (pair_pattern value: (identifier) @name @local.definition) @definition.variable
    (object_assignment_pattern left: (shorthand_property_identifier_pattern) @name @local.definition) @definition.variable
    (pair_pattern value: (assignment_pattern left: (identifier) @name @local.definition)) @definition.variable
    (rest_pattern (identifier) @name @local.definition) @definition.variable
  ])))
  (lexical_declaration (variable_declarator name: (array_pattern [
    (identifier) @name @local.definition @definition.variable
    (assignment_pattern left: (identifier) @name @local.definition) @definition.variable
    (rest_pattern (identifier) @name @local.definition) @definition.variable
  ])))
  (variable_declaration (variable_declarator name: (array_pattern [
    (identifier) @name @local.definition @definition.variable
    (assignment_pattern left: (identifier) @name @local.definition) @definition.variable
    (rest_pattern (identifier) @name @local.definition) @definition.variable
  ])))
]))

; Calls through an operand. The operand (a in a.f()) is read by the "operand chain" below.
(call_expression
  function: (member_expression object: (_) @receiver property: (_) @name)
  arguments: (_) @reference.call)
(new_expression
  constructor: (member_expression object: (identifier) @receiver) @name) @reference.class
; Members of the class around (this.f()) and of a name of this file (C.f() with a static f, o.f() with an object o holding f) are linked where they are read, and a name not bound here is noted for the imports.
; Every other object is worked out from the types and values the code writes (src/ts_read.rs, src/ts_types.rs).
(_ object: (this) @base.this)
(_ object: (identifier) @base.name)

; Places where this is newly bound. Arrow functions keep the outer this.
[
  (function_declaration)
  (function_expression)
  (generator_function)
  (generator_function_declaration)
  (method_definition)
  (class_static_block)
] @this.scope

; A value written without a name after export default is a definition named default. A named value (export default F) links to that name's definition.
(export_statement "default" @name @local.declaration
  value: [(arrow_function) (function_expression) (generator_function)]) @definition.function
(export_statement "default" @name @local.declaration value: (class)) @definition.class
(export_statement "default" @name @local.declaration value: [(call_expression) (new_expression) (object) (binary_expression) (parenthesized_expression) (member_expression)]) @definition.variable

; Definitions directly under this node are members. The owner is the definition that has this node as its body or value (classes, variables holding objects).
; Variables holding objects are written per language (javascript-only.scm, typescript.scm).
(class_body) @members
; An object written in a property of such an object (const factory = { errors: { invalid() {} } }) is a type of its own, named by its path: factory.errors.invalid() calls the member invalid of factory.errors.
(pair key: (property_identifier) @nested.key value: (object) @nested) @nested.pair
; Members marked static are called directly on the class name, not on instances. this inside them is the class.
[(method_definition "static") (class_static_block)] @static
