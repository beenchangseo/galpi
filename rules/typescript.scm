; Declarations that exist only in TypeScript.

(function_signature name: (identifier) @local.declaration)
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
(abstract_class_declaration) @static.inherited

; Inside a function that declares this's type as a parameter, this is that type and is not linked to the class's members. If written as a single name, it links to that type's members.
[
  (method_definition parameters: (formal_parameters (required_parameter pattern: (this))))
  (function_declaration parameters: (formal_parameters (required_parameter pattern: (this))))
  (function_expression parameters: (formal_parameters (required_parameter pattern: (this))))
] @this.typed
[
  (method_definition parameters: (formal_parameters (required_parameter pattern: (this) type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (function_declaration parameters: (formal_parameters (required_parameter pattern: (this) type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (function_expression parameters: (formal_parameters (required_parameter pattern: (this) type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
] @this.typed

; Functions of an object held directly in a variable are that variable's members, called directly on the variable name.
; If the variable has a written type, that type defines the members; they are not linked to the object's functions.
(variable_declarator !type value: (object) @members.static)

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
; A type alias naming several types (type A = B | C | null) is one of them: each named type is a row of rank EITHER, and a member is found only when all of them find the same one.
; null and undefined add no type. If any other alternative is written (string, { a: T }, B[]), no row is written.
(type_alias_declaration value: (union_type) @extends.either)
(union_type [(type_identifier) @either.type (generic_type name: (type_identifier) @either.type)] @either)
(union_type (literal_type [(null) (undefined)]) @either.none)

; Written types ("written types"). Only types written as a single name (T, T<..>) are read. Without a written type, it is the T of a value held from new T().
; T | null, T | undefined and T | null | undefined are read as T too: the only members callable on that value are T's. Every type position in this file works the same way.
; Other unions, arrays, function types and names through a namespace (ns.T) are not read.
; @typed is for variables and parameters, @field for class properties (fields, constructor parameter properties), @extends for a class or interface naming an ancestor.
; Properties record their name even when the type cannot be read, so members of that name are not looked up in ancestors.
; Interface properties are read only when directly in the interface body, and alias properties only when directly in the object type the alias names.
; Properties of object types written as a parameter or property type ({ a: T }) do not belong to that class, interface or alias.
(public_field_definition name: [(property_identifier) (private_property_identifier)] @field)
(interface_body (property_signature name: (property_identifier) @field))
(type_alias_declaration value: (object_type (property_signature name: (property_identifier) @field)))
(required_parameter [(accessibility_modifier) "readonly"] pattern: (identifier) @field)
((variable_declarator name: (identifier) @typed
  type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
  (#not-any-of? @type "Pick" "Omit" "Partial" "Required" "Readonly" "NonNullable"))
((variable_declarator name: (identifier) @typed
  type: (type_annotation (generic_type name: (type_identifier) @wrap type_arguments: (type_arguments . [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (#any-of? @wrap "Pick" "Omit" "Partial" "Required" "Readonly" "NonNullable"))
(variable_declarator name: (identifier) @typed !type value: (new_expression constructor: (identifier) @type))
; Properties and names written as arrays (T[], readonly T[]). The element type T is recorded. For a property it is recorded as the property name followed by []
; so it is not mixed with calls of the array's own members (push, map). this.x[i].f() and xs[i].f() call the element's members (javascript.scm).
(public_field_definition name: [(property_identifier) (private_property_identifier)] @element type: (type_annotation [(array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]) (readonly_type (array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)])) (union_type [(array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]) (readonly_type (array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]))] (literal_type [(null) (undefined)]))]))
(interface_body (property_signature name: (property_identifier) @element type: (type_annotation [(array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]) (readonly_type (array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)])) (union_type [(array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]) (readonly_type (array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]))] (literal_type [(null) (undefined)]))])))
(type_alias_declaration value: (object_type (property_signature name: (property_identifier) @element type: (type_annotation [(array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]) (readonly_type (array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)])) (union_type [(array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]) (readonly_type (array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]))] (literal_type [(null) (undefined)]))]))))
(variable_declarator name: (identifier) @element.typed type: (type_annotation [(array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]) (readonly_type (array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)])) (union_type [(array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]) (readonly_type (array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]))] (literal_type [(null) (undefined)]))]))
(required_parameter pattern: (identifier) @element.typed type: (type_annotation [(array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]) (readonly_type (array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)])) (union_type [(array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]) (readonly_type (array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]))] (literal_type [(null) (undefined)]))]))
(optional_parameter pattern: (identifier) @element.typed type: (type_annotation [(array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]) (readonly_type (array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)])) (union_type [(array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]) (readonly_type (array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]))] (literal_type [(null) (undefined)]))]))
; Calling a property written with a function type (page: () => T) gives T. It is recorded as the property name followed by () (src/query.rs).
(interface_body (property_signature name: (property_identifier) @field.call type: (type_annotation (function_type return_type: [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
(type_alias_declaration value: (object_type (property_signature name: (property_identifier) @field.call type: (type_annotation (function_type return_type: [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))])))))
(public_field_definition name: [(property_identifier) (private_property_identifier)] @field.call type: (type_annotation (function_type return_type: [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))])))
; A variable holding `x as T` has type T.
(variable_declarator name: (identifier) @typed !type
  value: (as_expression [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))] .))
; Parameters of a function held in a variable with a function type (const t: F = (a, b) => ..) have, when not written, the type of F's parameter at the same position.
; Parameter types of a function type alias are recorded like the alias's properties, named by position (0, 1, ..).
(variable_declarator
  type: (type_annotation [(type_identifier) @context (generic_type name: (type_identifier) @context)])
  value: [(arrow_function parameters: (formal_parameters [(required_parameter pattern: (identifier) @context.param !type) (optional_parameter pattern: (identifier) @context.param !type)]))
          (arrow_function parameter: (identifier) @context.param)
          (function_expression parameters: (formal_parameters [(required_parameter pattern: (identifier) @context.param !type) (optional_parameter pattern: (identifier) @context.param !type)]))])
(type_alias_declaration
  value: (function_type parameters: (formal_parameters
    [(required_parameter type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))])) (optional_parameter type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))] @parameter))) @parameters
; A function type alias (type F = (..) => R) records the function's return type R like an ancestor. No code calls members on values typed F;
; the only lookup through F is on the value of calling the function (createApp(App).mount()). An alias that merely renames (type F = T) is T as well.
(type_alias_declaration
  value: [(type_identifier) @type (generic_type name: (type_identifier) @type)
          (function_type return_type: [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))])]) @extends
; Variables holding a value without a written type. The name equals the value it holds ("operand chain" in javascript.scm).
; If the value is a function's result, the type is the called function's return type ("returned values" in javascript.scm).
(variable_declarator name: (identifier) @valued !type value: (_) @value)
; Other files reach a top-level one through the call that made its value (export const serializer = manager.serializer()).
(program (lexical_declaration (variable_declarator name: (identifier) @valued.held !type value: [(call_expression) (await_expression)])))
(program (export_statement declaration: (lexical_declaration (variable_declarator name: (identifier) @valued.held !type value: [(call_expression) (await_expression)]))))
; Properties holding a value without a written type. this.x.f() in the same class goes through that value.
(public_field_definition name: [(property_identifier) (private_property_identifier)] @valued !type value: (_) @value)
(public_field_definition value: (identifier) @base.name)
; The first parameter of a function passed to a built-in method that receives array elements one by one is, if untyped, that array's element.
; The element type is looked up only for things written as arrays (T[]), so other types with same-named methods (Map, Set) do not link.
(call_expression
  function: (member_expression object: (_) @value property: (property_identifier) @_each)
  arguments: (arguments . [
    (arrow_function parameters: (formal_parameters . (required_parameter pattern: (identifier) @valued.element !type)))
    (arrow_function parameter: (identifier) @valued.element)
    (function_expression parameters: (formal_parameters . (required_parameter pattern: (identifier) @valued.element !type)))])
  (#any-of? @_each "forEach" "map" "filter" "find" "findLast" "some" "every" "flatMap" "findIndex" "findLastIndex"))
; Return types written on functions and methods. Promise<T> reads as T. Built-in types that take their members straight from the first type argument (Pick<T, K>, Readonly<T> and so on) also read as T.
; If a return type is written, return statements in the body are not looked at, even if the type is not a single name.
; Node kinds are written out. An unconstrained pattern ((_ ..)) made the first index about 9% slower (outline, nest).
[
  (function_declaration return_type: (_))
  (function_expression return_type: (_))
  (arrow_function return_type: (_))
  (method_definition return_type: (_))
  (generator_function return_type: (_))
  (generator_function_declaration return_type: (_))
  (function_signature return_type: (_))
  (method_signature return_type: (_))
  (abstract_method_signature return_type: (_))
] @returns.written
([
  (function_declaration return_type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
  (function_expression return_type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
  (arrow_function return_type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
  (method_definition return_type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
  (generator_function return_type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
  (generator_function_declaration return_type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
  (function_signature return_type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
  (method_signature return_type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
  (abstract_method_signature return_type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
] @returns
  (#not-any-of? @type "Promise" "Pick" "Omit" "Partial" "Required" "Readonly" "NonNullable" "Awaited"))
([
  (function_declaration return_type: (type_annotation (generic_type name: (type_identifier) @wrap type_arguments: (type_arguments . [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (function_expression return_type: (type_annotation (generic_type name: (type_identifier) @wrap type_arguments: (type_arguments . [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (arrow_function return_type: (type_annotation (generic_type name: (type_identifier) @wrap type_arguments: (type_arguments . [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (method_definition return_type: (type_annotation (generic_type name: (type_identifier) @wrap type_arguments: (type_arguments . [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (generator_function return_type: (type_annotation (generic_type name: (type_identifier) @wrap type_arguments: (type_arguments . [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (generator_function_declaration return_type: (type_annotation (generic_type name: (type_identifier) @wrap type_arguments: (type_arguments . [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (function_signature return_type: (type_annotation (generic_type name: (type_identifier) @wrap type_arguments: (type_arguments . [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (method_signature return_type: (type_annotation (generic_type name: (type_identifier) @wrap type_arguments: (type_arguments . [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (abstract_method_signature return_type: (type_annotation (generic_type name: (type_identifier) @wrap type_arguments: (type_arguments . [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
] @returns
  (#any-of? @wrap "Promise" "Pick" "Omit" "Partial" "Required" "Readonly" "NonNullable" "Awaited"))
; A return type written as this is an instance of the class (same as return this in javascript.scm).
[
  (function_declaration return_type: (type_annotation (this_type) @type))
  (function_expression return_type: (type_annotation (this_type) @type))
  (arrow_function return_type: (type_annotation (this_type) @type))
  (method_definition return_type: (type_annotation (this_type) @type))
  (generator_function return_type: (type_annotation (this_type) @type))
  (generator_function_declaration return_type: (type_annotation (this_type) @type))
  (function_signature return_type: (type_annotation (this_type) @type))
  (method_signature return_type: (type_annotation (this_type) @type))
  (abstract_method_signature return_type: (type_annotation (this_type) @type))
] @returns
; Functions returning the type of their first argument (add<T>(o: T): T), or an instance of the class it is (get<T>(key: T): InstanceType<T>). The returned type is set by the first argument at the call site ("first-argument type" in javascript.scm).
([
  (function_declaration type_parameters: (type_parameters (type_parameter name: (type_identifier) @passes.of))
    parameters: (formal_parameters . (required_parameter type: (type_annotation (type_identifier) @passes.first)))
    return_type: (type_annotation [(type_identifier) @passes.gives (generic_type name: (type_identifier) @passes.instance type_arguments: (type_arguments . (type_identifier) @passes.gives .))]))
  (function_expression type_parameters: (type_parameters (type_parameter name: (type_identifier) @passes.of))
    parameters: (formal_parameters . (required_parameter type: (type_annotation (type_identifier) @passes.first)))
    return_type: (type_annotation [(type_identifier) @passes.gives (generic_type name: (type_identifier) @passes.instance type_arguments: (type_arguments . (type_identifier) @passes.gives .))]))
  (arrow_function type_parameters: (type_parameters (type_parameter name: (type_identifier) @passes.of))
    parameters: (formal_parameters . (required_parameter type: (type_annotation (type_identifier) @passes.first)))
    return_type: (type_annotation [(type_identifier) @passes.gives (generic_type name: (type_identifier) @passes.instance type_arguments: (type_arguments . (type_identifier) @passes.gives .))]))
  (method_definition type_parameters: (type_parameters (type_parameter name: (type_identifier) @passes.of))
    parameters: (formal_parameters . (required_parameter type: (type_annotation (type_identifier) @passes.first)))
    return_type: (type_annotation [(type_identifier) @passes.gives (generic_type name: (type_identifier) @passes.instance type_arguments: (type_arguments . (type_identifier) @passes.gives .))]))
  (function_signature type_parameters: (type_parameters (type_parameter name: (type_identifier) @passes.of))
    parameters: (formal_parameters . (required_parameter type: (type_annotation (type_identifier) @passes.first)))
    return_type: (type_annotation [(type_identifier) @passes.gives (generic_type name: (type_identifier) @passes.instance type_arguments: (type_arguments . (type_identifier) @passes.gives .))]))
  (method_signature type_parameters: (type_parameters (type_parameter name: (type_identifier) @passes.of))
    parameters: (formal_parameters . (required_parameter type: (type_annotation (type_identifier) @passes.first)))
    return_type: (type_annotation [(type_identifier) @passes.gives (generic_type name: (type_identifier) @passes.instance type_arguments: (type_arguments . (type_identifier) @passes.gives .))]))
  (abstract_method_signature type_parameters: (type_parameters (type_parameter name: (type_identifier) @passes.of))
    parameters: (formal_parameters . (required_parameter type: (type_annotation (type_identifier) @passes.first)))
    return_type: (type_annotation [(type_identifier) @passes.gives (generic_type name: (type_identifier) @passes.instance type_arguments: (type_arguments . (type_identifier) @passes.gives .))]))
] @passes
  (#eq? @passes.of @passes.first) (#eq? @passes.first @passes.gives) (#eq? @passes.instance "InstanceType"))
; The parser reads await f<T>(x) and !f<T>(x) as (await f)<T>(x). With type arguments attached, it is a call of f.
(call_expression
  function: [(await_expression (identifier) @name) (unary_expression argument: (identifier) @name)] @reference.call
  type_arguments: (_))
(call_expression
  function: [
    (await_expression (member_expression object: (_) @receiver property: (_) @name))
    (unary_expression argument: (member_expression object: (_) @receiver property: (_) @name))
  ]
  type_arguments: (_)
  arguments: (_) @reference.call)
(call_expression
  function: (await_expression [(identifier) @chain.name (member_expression property: (_) @chain.name)])
  type_arguments: (_)) @chain.call
; The value of x as T is an instance of T, and the value of x as typeof C is C itself (the start of the "operand chain" in javascript.scm).
(as_expression [(type_identifier) @base.type (generic_type name: (type_identifier) @base.type)] .) @base.at
(as_expression (type_query (identifier) @base.name) .) @base.at
; The ! in x! and f()! does not change the value ("value-producing calls" and "operand chain" in javascript.scm).
(non_null_expression (_) @chain.of) @chain.same
(non_null_expression (this) @base.this)
(non_null_expression (identifier) @base.name)
; The grammar library reads a && b!.f() as (a && b)!.f(). In TypeScript it is b!.f(). Parenthesized expressions are parenthesized_expression nodes and do not match.
(non_null_expression (binary_expression right: (identifier) @base.name) @base.at)
; Type parameters. A function returning that name has a different type at each call site, so it is not followed.
[
  (class_declaration type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (abstract_class_declaration type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (class type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (interface_declaration type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (type_alias_declaration type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (function_declaration type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (function_expression type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (arrow_function type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (method_definition type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (generator_function type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (generator_function_declaration type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (function_signature type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (method_signature type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (abstract_method_signature type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
] @generic.scope
; A type parameter's default type, or without one its bound (make<T extends B = D>(): T). A function returning its own parameter returns the type argument the call writes, and without one that type when no argument sets it.
(type_parameter name: (type_identifier) @spare value: (default_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]))
(type_parameter name: (type_identifier) @spare constraint: (constraint [(type_identifier) @type (generic_type name: (type_identifier) @type)]) !value)
; Overloads: the parameters a call must give an argument for are those not optional, not rest and not this.
(method_signature parameters: (formal_parameters) @signature)
(function_signature parameters: (formal_parameters) @signature)
(method_signature parameters: (formal_parameters [(optional_parameter) (required_parameter pattern: [(rest_pattern) (this)])] @arity.skip))
(function_signature parameters: (formal_parameters [(optional_parameter) (required_parameter pattern: [(rest_pattern) (this)])] @arity.skip))
(spread_element) @arity.rest
(call_expression type_arguments: (type_arguments . [(type_identifier) @arg.type (generic_type name: (type_identifier) @arg.type) (_)] @arg.written)) @arg
; An interface at the file's top level is one type with a class or another interface of that name there (declaration merging).
(program [
  (interface_declaration name: (type_identifier) @top.type)
  (export_statement declaration: (interface_declaration name: (type_identifier) @top.type))
])
; Names destructured from a typed parameter (function f({ a }: Props), function f({ o: { a } }: Props)). The name is that type's property (or one nested property deeper) ("destructured names" in javascript.scm).
; Names destructured from a parameter whose type is written in place (function f({ a }: { a: T })) have the type written on that property.
((required_parameter pattern: (object_pattern (shorthand_property_identifier_pattern) @typed) type: (type_annotation (object_type (property_signature name: (property_identifier) @_key type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))])))))
  (#eq? @typed @_key))
((required_parameter pattern: (object_pattern (pair_pattern key: (property_identifier) @_name value: (identifier) @typed)) type: (type_annotation (object_type (property_signature name: (property_identifier) @_key type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))])))))
  (#eq? @_name @_key))
; Utility types that keep the first type argument's members (Pick<T, K>, Partial<T> and so on) are read as T on parameters and variables, as on return types.
((required_parameter pattern: (object_pattern (shorthand_property_identifier_pattern) @split) type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
  (#not-any-of? @type "Pick" "Omit" "Partial" "Required" "Readonly" "NonNullable"))
((required_parameter pattern: (object_pattern (shorthand_property_identifier_pattern) @split) type: (type_annotation (generic_type name: (type_identifier) @wrap type_arguments: (type_arguments . [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (#any-of? @wrap "Pick" "Omit" "Partial" "Required" "Readonly" "NonNullable"))
((required_parameter pattern: (object_pattern (pair_pattern key: (property_identifier) @split.key value: (identifier) @split)) type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
  (#not-any-of? @type "Pick" "Omit" "Partial" "Required" "Readonly" "NonNullable"))
((required_parameter pattern: (object_pattern (pair_pattern key: (property_identifier) @split.key value: (identifier) @split)) type: (type_annotation (generic_type name: (type_identifier) @wrap type_arguments: (type_arguments . [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (#any-of? @wrap "Pick" "Omit" "Partial" "Required" "Readonly" "NonNullable"))
(required_parameter pattern: (object_pattern (pair_pattern key: (property_identifier) @split.hop value: (object_pattern (shorthand_property_identifier_pattern) @split))) type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
(required_parameter pattern: (object_pattern (pair_pattern key: (property_identifier) @split.hop value: (object_pattern (pair_pattern key: (property_identifier) @split.key value: (identifier) @split)))) type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
((required_parameter pattern: (identifier) @typed
  type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
  (#not-any-of? @type "Pick" "Omit" "Partial" "Required" "Readonly" "NonNullable"))
((required_parameter pattern: (identifier) @typed
  type: (type_annotation (generic_type name: (type_identifier) @wrap type_arguments: (type_arguments . [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (#any-of? @wrap "Pick" "Omit" "Partial" "Required" "Readonly" "NonNullable"))
((optional_parameter pattern: (identifier) @typed
  type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
  (#not-any-of? @type "Pick" "Omit" "Partial" "Required" "Readonly" "NonNullable"))
((optional_parameter pattern: (identifier) @typed
  type: (type_annotation (generic_type name: (type_identifier) @wrap type_arguments: (type_arguments . [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (#any-of? @wrap "Pick" "Omit" "Partial" "Required" "Readonly" "NonNullable"))
(public_field_definition name: [(property_identifier) (private_property_identifier)] @field
  type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
(public_field_definition name: [(property_identifier) (private_property_identifier)] @field !type value: (new_expression constructor: (identifier) @type))
; A getter with a written return type reads like a property of that type (this.view.f() through get view(): View).
; A static getter, like a static property (@static), is the class's own: C.p.f() reads it, this.p and instances do not.
(method_definition "get" name: [(property_identifier) (private_property_identifier)] @field return_type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
(method_definition "get" name: [(property_identifier) (private_property_identifier)] @element return_type: (type_annotation [(array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]) (readonly_type (array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)])) (union_type [(array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]) (readonly_type (array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]))] (literal_type [(null) (undefined)]))]))
(interface_body (property_signature name: (property_identifier) @field
  type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))])))
(type_alias_declaration value: (object_type (property_signature name: (property_identifier) @field
  type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
(required_parameter [(accessibility_modifier) "readonly"] pattern: (identifier) @field
  type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
[
  (class_declaration (class_heritage (extends_clause value: (identifier) @type)))
  (abstract_class_declaration (class_heritage (extends_clause value: (identifier) @type)))
  (class (class_heritage (extends_clause value: (identifier) @type)))
] @extends
; Type arguments a class passes to the class it extends (class C<T> extends B<X, T>). A member of B returning B's type parameter returns, called through C, what C passes there.
(class_heritage (extends_clause type_arguments: (type_arguments [(type_identifier) @extends.arg (generic_type name: (type_identifier) @extends.arg)]) @extends.args))
; class C extends B<typeof X>: the argument is the class X itself.
(class_heritage (extends_clause type_arguments: (type_arguments (type_query (identifier) @extends.arg @extends.arg.class)) @extends.args))
; A field holding an instance of the class its own class is given (held: InstanceType<S> in class B<S>), and the type of the first argument that class is made with (constructor(made: S)).
(public_field_definition
  name: [(property_identifier) (private_property_identifier)] @field.instance
  type: (type_annotation (generic_type name: (type_identifier) @_instance type_arguments: (type_arguments . (type_identifier) @field.instance.of .)))
  (#eq? @_instance "InstanceType"))
((method_definition
  name: (property_identifier) @_made
  parameters: (formal_parameters . (required_parameter type: (type_annotation (type_identifier) @made.first)))) @made.with
  (#eq? @_made "constructor"))
; new (mix(..))(): when mix is written to return X<Y> and the interface X<T> makes a T (new (..): T), it is a Y.
(new_expression constructor: (parenthesized_expression (call_expression) @hop.of)) @hop.made
(interface_body (construct_signature type: (type_annotation (type_identifier) @makes)))
([
  (function_declaration return_type: (type_annotation (generic_type name: (type_identifier) @_wrap type_arguments: (type_arguments . (type_identifier) @returns.made .))))
  (arrow_function return_type: (type_annotation (generic_type name: (type_identifier) @_wrap type_arguments: (type_arguments . (type_identifier) @returns.made .))))
] @returns.made.by
  (#not-any-of? @_wrap "Promise" "Array" "ReadonlyArray" "Set" "Map" "Iterable" "Iterator" "Generator" "AsyncGenerator" "Pick" "Omit" "Partial" "Required" "Readonly" "NonNullable" "Awaited" "InstanceType"))
(interface_declaration
  (extends_type_clause type: [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))])) @extends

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
