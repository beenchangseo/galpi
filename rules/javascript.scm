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
; Operand chain. The operand of a.b.c.f() is the value reached from a through properties b and c in turn; a[i] is an element of a.
; A chain starts with this, super, a single name, new T(), or a function's result ("value-producing calls" below). Any other expression cannot be known without types.
; Property types, element types and ancestors are followed by their written names ("written types" in typescript.scm).
(member_expression object: (_) @hop.of property: (_) @hop.key) @hop
(subscript_expression object: (_) @hop.of) @hop
(_ object: (this) @base.this)
(_ object: (super) @base.super)
(_ object: (identifier) @base.name)
(_ object: (new_expression constructor: (identifier) @base.new) @base.at)
; Elements of built-in methods that return the array as is (xs.slice(), xs.sort()) are xs's elements. Read that way only where an element is read.
; The element type is looked up only for things written as arrays (T[]), so other types with same-named methods do not link.
; filter is not included: if the passed function narrows the type (x is Sub, x instanceof Sub) the element becomes Sub, which is wrong if Sub redefines a same-named member.
((call_expression function: (member_expression object: (_) @keep.of property: (property_identifier) @_keep)) @keep
  (#any-of? @_keep "slice" "reverse" "sort" "toSorted" "toReversed"))
; When a chain starts right at a value-holding position (const x = y, for (const x of xs), (x).f()).
(variable_declarator value: (identifier) @base.name)
(variable_declarator value: (this) @base.this)
(for_in_statement right: (identifier) @base.name)
(parenthesized_expression (identifier) @base.name)
(await_expression (identifier) @base.name)

; Returned values. A function without a written return type returns T if its body has exactly one return and that value is new T() or a variable of known type.
; Returning this gives an instance of the class (@type is "this"). Returning another call's value gives the return type of the definition that call links to (@returned.call).
; If an arrow function's body is a single expression, that expression is its one return. Written return types are read by typescript.scm.
[
  (function_declaration)
  (function_expression)
  (arrow_function)
  (method_definition)
  (generator_function)
  (generator_function_declaration)
] @returns.scope
(return_statement) @return
(return_statement (new_expression constructor: (identifier) @type)) @return
(return_statement (identifier) @returned) @return
(arrow_function body: (new_expression constructor: (identifier) @type) @return)
(arrow_function body: (identifier) @returned @return)
(return_statement (this) @type) @return
(return_statement [(call_expression) (await_expression)] @returned.call) @return
(arrow_function body: [(call_expression) (await_expression)] @returned.call @return)
; If a property of an object a function returns is a definition (return { f, k() {} }), that definition is a member of the returned value. For functions with a written return type, that type comes first.
; Calls through that value in the same file (const { f } = make(); f(), make().k()) link straight to that definition.
; A property with a separate value (k: v) is a definition if the value is a function. Any other value is followed as that value (make().k is v), unless another return holds something else in that property.
; If a spread (...rest) follows the property, it may overwrite the same name, so that property is not linked.
(return_statement (object [
  (shorthand_property_identifier) @handed
  (pair key: (property_identifier) @handed.own value: (_) @handed.value)
  (method_definition name: (property_identifier) @handed.own)
  (spread_element) @handed.spread
]) @handed.in)
(arrow_function body: (parenthesized_expression (object [
  (shorthand_property_identifier) @handed
  (pair key: (property_identifier) @handed.own value: (_) @handed.value)
  (method_definition name: (property_identifier) @handed.own)
  (spread_element) @handed.spread
]) @handed.in))

; Destructured names (const { a, b: c } = x; const { o: { a, b: c } } = x). The name is x's property (or x.o's property). x is read by the "operand chain".
(variable_declarator name: (object_pattern (shorthand_property_identifier_pattern) @split) value: (_) @split.from)
(variable_declarator name: (object_pattern (pair_pattern key: (property_identifier) @split.key value: (identifier) @split)) value: (_) @split.from)
(variable_declarator name: (object_pattern (pair_pattern key: (property_identifier) @split.hop value: (object_pattern (shorthand_property_identifier_pattern) @split))) value: (_) @split.from)
(variable_declarator name: (object_pattern (pair_pattern key: (property_identifier) @split.hop value: (object_pattern (pair_pattern key: (property_identifier) @split.key value: (identifier) @split)))) value: (_) @split.from)
; In for (const x of xs), x is an element of xs. Names holding values (const x = a.b) are written per language (javascript-only.scm, typescript.scm).
(for_in_statement kind: _ left: (identifier) @valued.element operator: "of" right: (_) @value)

; First-argument type: new T() gives T; a single name gives the type written on that name. It becomes the type of the value of calling a function that returns its first argument's type (typescript.scm).
(call_expression arguments: (arguments . (new_expression constructor: (identifier) @arg.new))) @arg
(call_expression arguments: (arguments . (identifier) @arg.name)) @arg

; Value-producing calls: the call node and the call's name. await and parentheses equal the value inside.
; An awaited value is the T of Promise<T>. Written return types read Promise<T> as T, so it is the same type.
(call_expression function: [(identifier) @chain.name (member_expression property: (_) @chain.name)]) @chain.call
(await_expression (_) @chain.of) @chain.same
(parenthesized_expression (_) @chain.of) @chain.same
; A conditional with null or undefined in one branch equals the other branch, as T | null reads as T.
(ternary_expression consequence: (_) @chain.of alternative: [(null) (undefined)]) @chain.same
(ternary_expression consequence: [(null) (undefined)] alternative: (_) @chain.of) @chain.same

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
; The value of export default new T() is an instance of T ("written types" in typescript.scm).
(export_statement "default" @typed value: (new_expression constructor: (identifier) @type))

; Definitions directly under this node are members. The owner is the definition that has this node as its body or value (classes, variables holding objects).
; Variables holding objects are written per language (javascript-only.scm, typescript.scm).
(class_body) @members
; A property written as a name alone in such an object (const factory = { asset }) is what that name is: factory.asset() calls asset. A value spread in the object gives it that value's members.
(variable_declarator value: (object (shorthand_property_identifier) @member.named))
(variable_declarator value: (object (spread_element (identifier) @member.from)))
(object (spread_element) @member.over)
; An object written in a property of such an object (const factory = { errors: { invalid() {} } }) is a type of its own, named by its path: factory.errors.invalid() calls the member invalid of factory.errors.
(object (pair key: (property_identifier) @nested.key value: (object) @nested)) @nested.in
; Members marked static are called directly on the class name, not on instances. this inside them is the class.
[(method_definition "static") (class_static_block)] @static
; Static members are inherited: a subclass's name reaches its ancestors' static members, and so does this inside a static member.
[(class_declaration) (class)] @static.inherited
