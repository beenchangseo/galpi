; Declarations that exist only in TypeScript.

(function_signature name: (identifier) @local.declaration)
; The default value of a parameter is a use of a name, not a name being bound.
(required_parameter value: (identifier) @local.not)
(abstract_class_declaration name: (type_identifier) @local.declaration)

(type_alias_declaration name: (type_identifier) @name) @definition.type
; A variable declared without a value (declare const x: T) is a top-level variable too ("top-level variables" in javascript.scm).
(program [
  (ambient_declaration [
    (lexical_declaration (variable_declarator name: (identifier) @name) @definition.variable)
    (variable_declaration (variable_declarator name: (identifier) @name) @definition.variable)
  ])
  (export_statement declaration: (ambient_declaration [
    (lexical_declaration (variable_declarator name: (identifier) @name) @definition.variable)
    (variable_declaration (variable_declarator name: (identifier) @name) @definition.variable)
  ]))
])
(enum_declaration name: (identifier) @name) @definition.enum

; Functions held in class properties are read as methods. The JavaScript grammar names the same node differently (javascript-only.scm).
(public_field_definition
  name: (property_identifier) @name
  value: [(arrow_function) (function_expression)]) @definition.method

(public_field_definition) @this.scope
(public_field_definition "static") @static
; Overload declarations (methods without a body) are called on the class name too if static.
(method_signature "static") @static

; Inside a function that declares this's type as a parameter, this is that type and is not linked to the class's members.
(_ parameters: (formal_parameters (required_parameter pattern: (this)))) @this.typed

; Functions of an object held directly in a variable are that variable's members, called directly on the variable name.
; If the variable has a written type, that type defines the members; they are not linked to the object's functions.
(variable_declarator !type value: (object) @members.static)

; Functions a top-level namespace exports are called on its name (Event.once()), like static methods. Functions it does not export stay local, and nested namespaces are not read.
(program [
  (export_statement declaration: (internal_module name: (identifier) @member.of body: (statement_block (export_statement declaration: [
    (function_declaration name: (identifier) @name)
    (generator_function_declaration name: (identifier) @name)
  ] @definition.function @static))))
  (expression_statement (internal_module name: (identifier) @member.of body: (statement_block (export_statement declaration: [
    (function_declaration name: (identifier) @name)
    (generator_function_declaration name: (identifier) @name)
  ] @definition.function @static))))
])

; Parameter names written in a type are bound only inside that type. Without a scope they would bind outside and shadow same-named calls.
[
  (function_type)
  (constructor_type)
  (function_signature)
  (method_signature)
  (abstract_method_signature)
  (call_signature)
  (construct_signature)
] @local.scope

; Methods written in an interface are that interface's members.
(interface_body) @members
; An object type alias (type Props = { a: T, f(): R }) is read like an interface body: its properties and methods are that alias's.
(type_alias_declaration value: (object_type) @members)

; The parser reads await f<T>(x), !f<T>(x) and 1 + f<T>(x) as (await f)<T>(x). With type arguments attached, it is a call of f.
(call_expression
  function: [
    (await_expression (identifier) @name) @reference.call
    (unary_expression argument: (identifier) @name) @reference.call
    (unary_expression argument: (unary_expression argument: (identifier) @name) @reference.call)
    (unary_expression argument: (await_expression (identifier) @name) @reference.call)
    (binary_expression right: (identifier) @name) @reference.call
    (binary_expression right: (await_expression (identifier) @name) @reference.call)
  ]
  type_arguments: (_))
(call_expression
  function: [
    (await_expression (member_expression object: (_) @receiver property: (_) @name))
    (unary_expression argument: (member_expression object: (_) @receiver property: (_) @name))
    (unary_expression argument: (unary_expression argument: (member_expression object: (_) @receiver property: (_) @name)))
    (unary_expression argument: (await_expression (member_expression object: (_) @receiver property: (_) @name)))
    (binary_expression right: (member_expression object: (_) @receiver property: (_) @name))
    (binary_expression right: (await_expression (member_expression object: (_) @receiver property: (_) @name)))
  ]
  type_arguments: (_)
  arguments: (_) @reference.call)

; An interface at the file's top level is one type with a class or another interface of that name there (declaration merging).
((interface_declaration name: (type_identifier) @top.type) @_in (#has-parent? @_in "program"))
((export_statement declaration: (interface_declaration name: (type_identifier) @top.type)) @_in (#has-parent? @_in "program"))

; TypeScript-only anonymous default exports (`export default x as T`, `export default x satisfies T`).
(export_statement "default" @name @local.declaration value: [(as_expression) (satisfies_expression)]) @definition.variable

; TypeScript CommonJS import (`import x = require("./mod")`), namespace re-export alias (`export import a = ns.b`),
; and `export = x` assignments (including exported members of a same-named `namespace x`).
(import_statement (import_require_clause (identifier) @import.alias source: (string (string_fragment) @import.module)))
(program (export_statement declaration: (import_alias . (identifier) @export.alias (nested_identifier object: (identifier) @export.from property: (property_identifier) @export.member))))
(program (export_statement "=" (identifier) @export.equals))
(program [
  (internal_module name: (identifier) @export.ns body: (statement_block (export_statement declaration: [
    (class_declaration name: (type_identifier) @export.ns.member)
    (abstract_class_declaration name: (type_identifier) @export.ns.member)
    (function_declaration name: (identifier) @export.ns.member)
    (enum_declaration name: (identifier) @export.ns.member)
    (lexical_declaration (variable_declarator name: (identifier) @export.ns.member))
    (variable_declaration (variable_declarator name: (identifier) @export.ns.member))
  ])))
  (expression_statement (internal_module name: (identifier) @export.ns body: (statement_block (export_statement declaration: [
    (class_declaration name: (type_identifier) @export.ns.member)
    (abstract_class_declaration name: (type_identifier) @export.ns.member)
    (function_declaration name: (identifier) @export.ns.member)
    (enum_declaration name: (identifier) @export.ns.member)
    (lexical_declaration (variable_declarator name: (identifier) @export.ns.member))
    (variable_declaration (variable_declarator name: (identifier) @export.ns.member))
  ]))))
])
; using x = y, which the grammar reads as an assignment.
(assignment_expression "using" left: (identifier) @local.definition)
