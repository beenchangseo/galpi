; Rules that read Python definitions, calls, scopes, written types and imports. The rules shipped with the grammar library are not used.

; Definitions. A decorated function (@d def f) includes its decorators. A decorated class is still defined by its class node, where members look up their owner.
(module (function_definition name: (identifier) @name) @definition.function)
(block (function_definition name: (identifier) @name) @definition.function)
(decorated_definition definition: (function_definition name: (identifier) @name)) @definition.function
(class_definition name: (identifier) @name) @definition.class
; Functions directly under a class body are methods.
(class_definition body: (block [
  (function_definition name: (identifier) @name) @definition.method
  (decorated_definition definition: (function_definition name: (identifier) @name)) @definition.method
]))
; Functions written inside a conditional in a class body are methods too (declarations under if TYPE_CHECKING:).
(class_definition body: (block (if_statement [
  (block [
    (function_definition name: (identifier) @name) @definition.method
    (decorated_definition definition: (function_definition name: (identifier) @name)) @definition.method
  ])
  (_ (block [
    (function_definition name: (identifier) @name) @definition.method
    (decorated_definition definition: (function_definition name: (identifier) @name)) @definition.method
  ]))
])))
; Scopes. Functions, lambdas and comprehensions are scopes. Conditionals and loops are not.
[(function_definition) (lambda) (list_comprehension) (set_comprehension) (dictionary_comprehension) (generator_expression)] @local.scope
; Names bound in a class body are not visible in its functions. open() inside a method is not the same class's method open.
(class_definition) @local.scope.own

; A declared name is bound to the scope around its declaration.
(function_definition name: (identifier) @local.declaration)
(class_definition name: (identifier) @local.declaration)
; Names bound by holding values. Missing one would wrongly link calls of a name rebound inside to the outer definition.
(parameters [
  (identifier) @local.definition
  (typed_parameter (identifier) @local.definition)
  (default_parameter name: (identifier) @local.definition)
  (typed_default_parameter name: (identifier) @local.definition)
  (list_splat_pattern (identifier) @local.definition)
  (dictionary_splat_pattern (identifier) @local.definition)
  (typed_parameter (list_splat_pattern (identifier) @local.definition))
  (typed_parameter (dictionary_splat_pattern (identifier) @local.definition))
])
(lambda_parameters [
  (identifier) @local.definition
  (default_parameter name: (identifier) @local.definition)
  (list_splat_pattern (identifier) @local.definition)
  (dictionary_splat_pattern (identifier) @local.definition)
])
; What an assignment binds at the file's top level is a definition: x = v, x: T = v, each name of x = y = v and of x, y = v. Inside conditionals, try, with and loops too.
(assignment left: (identifier) @local.definition) @local.defines.variable
; A name assigned again means the new value for the rest of that block, and a name after `as` for that with statement.
(expression_statement (assignment left: [(identifier) @local.definition (pattern_list (identifier) @local.definition) (tuple_pattern (identifier) @local.definition)] right: (_)) @local.defines.variable) @local.hides
(with_statement (with_clause (with_item value: (as_pattern alias: (as_pattern_target (identifier) @local.definition))))) @local.hides.inside
(augmented_assignment left: (identifier) @local.definition)
(named_expression name: (identifier) @local.definition)
(for_statement left: (identifier) @local.definition)
(for_in_clause left: (identifier) @local.definition)
; a, b = x and for a, (b, c) in xs and [a, *rest] = x
[(pattern_list (identifier) @local.definition) (tuple_pattern (identifier) @local.definition) (list_pattern (identifier) @local.definition)]
[(pattern_list (list_splat_pattern (identifier) @local.definition)) (tuple_pattern (list_splat_pattern (identifier) @local.definition)) (list_pattern (list_splat_pattern (identifier) @local.definition))]
; with f() as x and except E as x
(as_pattern alias: (as_pattern_target (identifier) @local.definition))
; Names bound by match cases. A single name without a dot is a capture, not a value comparison.
(case_pattern (dotted_name . (identifier) @local.definition .))
(keyword_pattern (dotted_name . (identifier) @local.definition .))
(splat_pattern (identifier) @local.definition)
(as_pattern (case_pattern) (identifier) @local.definition)

; Calls: by bare name and through an operand. Decorators without parentheses (@f) are not calls.
(call function: (identifier) @name) @reference.call
(call function: (attribute object: (_) @receiver attribute: (identifier) @name)) @reference.call

; Operand chain. The operand of a.b.c.f() is the value reached from a through attributes b and c in turn; a[i] is an element of a.
; A chain starts with a single name, super(), or a function's result. A method's first parameter (self, cls) is read as its class by the "methods" rule below.
(attribute object: (_) @hop.of attribute: (identifier) @hop.key) @hop
(subscript value: (_) @hop.of) @hop
(attribute object: (identifier) @base.name)
(subscript value: (identifier) @base.name)
; super() looks in the ancestors of the enclosing class in C3 order; super(T, obj) looks after T.
((call function: (identifier) @base.super arguments: (argument_list "(" . ")")) @base.at (#eq? @base.super "super"))
((call function: (identifier) @_sup arguments: (argument_list "(" . (identifier) @base.super "," (_) . ")")) @base.at (#eq? @_sup "super"))
; self.__class__(...) builds an instance of self's class.
((call function: (attribute object: (identifier) @base.this attribute: (identifier) @_cls)) @base.at (#eq? @base.this "self") (#eq? @_cls "__class__"))
; typing.cast(T, x) and cast("T", x) give a T. Only typing's: a library may have its own cast(value, type).
((call function: [(identifier) @_cast @base.from.typing (attribute object: (identifier) @base.from.typing attribute: (identifier) @_cast)] arguments: (argument_list . [
  (identifier) @base.type
  (attribute) @base.type
  (subscript value: [(identifier) (attribute)] @base.type)
  (string (string_content) @base.quoted)
] . (_) .)) @base.at (#eq? @_cast "cast") (#match? @base.type "^([A-Za-z_][A-Za-z0-9_]*[.])*_*[A-Z][A-Za-z0-9_]*$"))
; When a chain starts right at a value-holding position (x = y, for x in xs, with y as x, (x).f(), await x).
(assignment right: (identifier) @base.name)
(with_item value: (as_pattern . (identifier) @base.name))
(for_statement right: (identifier) @base.name)
(parenthesized_expression (identifier) @base.name)
(await (identifier) @base.name)

; Value-producing calls: the call node and the call's name. await and parentheses equal the value inside.
(call function: [(identifier) @chain.name (attribute attribute: (identifier) @chain.name)]) @chain.call
(await (_) @chain.of) @chain.same
(parenthesized_expression (_) @chain.of) @chain.same
; x = y = f() gives x the value y is given.
(assignment right: (assignment right: (_) @chain.of) @chain.same)

; Methods. Definitions directly under a class body are members, called both on instances (self.f()) and on the class name (C.f()).
(class_definition body: (block) @members.shared)
(class_definition body: (block (if_statement [(block) @members.through (_ (block) @members.through)])))
; A method's first parameter is an instance of the class (self) or the class (cls). A decorated method may be a @staticmethod, so this holds only for the conventional names.
(class_definition body: (block (function_definition parameters: (parameters . (identifier) @this.name)) @this.scope))
((class_definition body: (block (decorated_definition definition: (function_definition parameters: (parameters . (identifier) @this.name))) @this.scope))
  (#any-of? @this.name "self" "cls" "mcs" "mcls" "metacls" "klass"))
((class_definition body: (block (if_statement [
  (block [
    (function_definition parameters: (parameters . (identifier) @this.name)) @this.scope
    (decorated_definition definition: (function_definition parameters: (parameters . (identifier) @this.name))) @this.scope
  ])
  (_ (block [
    (function_definition parameters: (parameters . (identifier) @this.name)) @this.scope
    (decorated_definition definition: (function_definition parameters: (parameters . (identifier) @this.name))) @this.scope
  ]))
]))) (#any-of? @this.name "self" "cls" "mcs" "mcls" "metacls" "klass"))

; Written types. Shapes read as a single name: T, m.T, "T", T | None, None | T, T[...] | None, Optional[T], T[...].
; Wrappers that keep the inner type as is, such as Optional (@_wrap), read as the inner type. So does Type[T]: a member of the class T is called on it. "T[...]" in quotes is T. Dotted names (m.T) are resolved by the engine through imports.
(typed_parameter (identifier) @typed type: (type [
  (identifier) @type
  (attribute) @type
  (string (string_content) @type.quoted)
  (binary_operator left: [(identifier) (attribute)] @type right: (none))
  (binary_operator left: (none) right: [(identifier) (attribute)] @type)
  (binary_operator left: (subscript value: [(identifier) (attribute)] @type) right: (none))
  (binary_operator left: (none) right: (subscript value: [(identifier) (attribute)] @type))
  (union_type . (type [(identifier) @type (attribute) @type (generic_type . (identifier) @type) (subscript value: [(identifier) (attribute)] @type)]) . (type (none)) .)
  (union_type . (type (none)) . (type [(identifier) @type (attribute) @type (generic_type . (identifier) @type) (subscript value: [(identifier) (attribute)] @type)]) .)
  (generic_type (identifier) @_wrap (type_parameter . (type [(identifier) (attribute)] @type)))
  (subscript value: (attribute attribute: (identifier) @_wrap) subscript: [(identifier) (attribute)] @type)
  (generic_type . (identifier) @type)
  (subscript value: (attribute) @type)
]) (#any-of? @_wrap "Optional" "ClassVar" "Final" "Annotated" "Required" "NotRequired" "ReadOnly" "InitVar" "Type" "type")
  (#match? @type "^[A-Za-z_][A-Za-z0-9_]*([.][A-Za-z_][A-Za-z0-9_]*)*$") (#not-match? @type "(^|[.])(Optional|ClassVar|Final|Annotated|Required|NotRequired|ReadOnly|InitVar|Type|type)$"))
(typed_default_parameter name: (identifier) @typed type: (type [
  (identifier) @type
  (attribute) @type
  (string (string_content) @type.quoted)
  (binary_operator left: [(identifier) (attribute)] @type right: (none))
  (binary_operator left: (none) right: [(identifier) (attribute)] @type)
  (binary_operator left: (subscript value: [(identifier) (attribute)] @type) right: (none))
  (binary_operator left: (none) right: (subscript value: [(identifier) (attribute)] @type))
  (union_type . (type [(identifier) @type (attribute) @type (generic_type . (identifier) @type) (subscript value: [(identifier) (attribute)] @type)]) . (type (none)) .)
  (union_type . (type (none)) . (type [(identifier) @type (attribute) @type (generic_type . (identifier) @type) (subscript value: [(identifier) (attribute)] @type)]) .)
  (generic_type (identifier) @_wrap (type_parameter . (type [(identifier) (attribute)] @type)))
  (subscript value: (attribute attribute: (identifier) @_wrap) subscript: [(identifier) (attribute)] @type)
  (generic_type . (identifier) @type)
  (subscript value: (attribute) @type)
]) (#any-of? @_wrap "Optional" "ClassVar" "Final" "Annotated" "Required" "NotRequired" "ReadOnly" "InitVar" "Type" "type")
  (#match? @type "^[A-Za-z_][A-Za-z0-9_]*([.][A-Za-z_][A-Za-z0-9_]*)*$") (#not-match? @type "(^|[.])(Optional|ClassVar|Final|Annotated|Required|NotRequired|ReadOnly|InitVar|Type|type)$"))
(assignment left: (identifier) @typed type: (type [
  (identifier) @type
  (attribute) @type
  (string (string_content) @type.quoted)
  (binary_operator left: [(identifier) (attribute)] @type right: (none))
  (binary_operator left: (none) right: [(identifier) (attribute)] @type)
  (binary_operator left: (subscript value: [(identifier) (attribute)] @type) right: (none))
  (binary_operator left: (none) right: (subscript value: [(identifier) (attribute)] @type))
  (union_type . (type [(identifier) @type (attribute) @type (generic_type . (identifier) @type) (subscript value: [(identifier) (attribute)] @type)]) . (type (none)) .)
  (union_type . (type (none)) . (type [(identifier) @type (attribute) @type (generic_type . (identifier) @type) (subscript value: [(identifier) (attribute)] @type)]) .)
  (generic_type (identifier) @_wrap (type_parameter . (type [(identifier) (attribute)] @type)))
  (subscript value: (attribute attribute: (identifier) @_wrap) subscript: [(identifier) (attribute)] @type)
  (generic_type . (identifier) @type)
  (subscript value: (attribute) @type)
]) (#any-of? @_wrap "Optional" "ClassVar" "Final" "Annotated" "Required" "NotRequired" "ReadOnly" "InitVar" "Type" "type")
  (#match? @type "^[A-Za-z_][A-Za-z0-9_]*([.][A-Za-z_][A-Za-z0-9_]*)*$") (#not-match? @type "(^|[.])(Optional|ClassVar|Final|Annotated|Required|NotRequired|ReadOnly|InitVar|Type|type)$"))
; A name holding a value made by calling an uppercase name (x = T(), x = m.T()) is an instance of T (or follows a factory function's return type in query.rs).
; For a name with a written type (x: T = U()) the written type comes first.
((assignment left: (identifier) @typed.constructed !type right: (call function: [(identifier) @type (attribute) @type])) (#match? @type "^([A-Za-z_][A-Za-z0-9_]*[.])*_*[A-Z][A-Za-z0-9_]*$") (#not-match? @type "^(self|cls)[.]"))
; Names holding values. The type is the return type of the definition linked to the call that produced the value.
(assignment left: (identifier) @valued right: (_) @value)
; In with f() as x, x is what __enter__() returns on f()'s result. For async with it is __aenter__().
(with_statement . "with" (with_clause (with_item value: (as_pattern (_) @value alias: (as_pattern_target (identifier) @valued.via.__enter__)))))
(with_statement . "async" (with_clause (with_item value: (as_pattern (_) @value alias: (as_pattern_target (identifier) @valued.via.__aenter__)))))
; The type __enter__ returns: a written type, Self, PEP 484 self: _T -> _T, or self returned without a written type (with optional docstring).
; Rooted at function_definition rather than class_definition so tree-sitter does not track open matches across whole class bodies; `held` in extract.rs scopes them to class methods.
((function_definition name: (identifier) @field.call return_type: (type [
  (identifier) @type
  (attribute) @type
  (string (string_content) @type.quoted)
  (generic_type . (identifier) @type)
  (subscript value: (attribute) @type)
])) (#any-of? @field.call "__enter__" "__aenter__")
  (#match? @type "^[A-Za-z_][A-Za-z0-9_]*([.][A-Za-z_][A-Za-z0-9_]*)*$") (#not-match? @type "(^|[.])Self$"))
((function_definition name: (identifier) @field.call.self return_type: (type [
  (identifier) @_self
  (string (string_content) @_self)
  (attribute attribute: (identifier) @_self)
])) (#any-of? @field.call.self "__enter__" "__aenter__") (#eq? @_self "Self"))
((function_definition name: (identifier) @field.call.self
  parameters: (parameters . (typed_parameter (identifier) @_self type: (type (identifier) @_tv)))
  return_type: (type (identifier) @_ret))
  (#any-of? @field.call.self "__enter__" "__aenter__") (#eq? @_self "self") (#eq? @_tv @_ret))
((function_definition name: (identifier) @field.call.self !return_type
  body: (block . (expression_statement (string))? (return_statement (identifier) @_self) .))
  (#any-of? @field.call.self "__enter__" "__aenter__") (#eq? @_self "self"))

; What calling a value of the class gives, and what an attribute the class does not have gives.
((function_definition name: (identifier) @field.called return_type: (type [
  (identifier) @type
  (attribute) @type
  (string (string_content) @type.quoted)
  (generic_type . (identifier) @type)
  (subscript value: (attribute) @type)
])) (#eq? @field.called "__call__") (#not-match? @type "(^|[.])(Self|Any|Optional|Union|None)$"))
((function_definition name: (identifier) @field.other return_type: (type [
  (identifier) @type
  (attribute) @type
  (string (string_content) @type.quoted)
  (generic_type . (identifier) @type)
  (subscript value: (attribute) @type)
])) (#eq? @field.other "__getattr__") (#not-match? @type "(^|[.])(Self|Any|Optional|Union|None)$"))
; A call of a name bound to a value (maker = sessionmaker(); maker()) is that value called.
(call function: (identifier) @hop.of) @hop.called

; Attributes: those written in the class body (x: T) and those assigned to self or cls inside methods (self.x = v).
; The name is recorded even when the type cannot be read, so members of that name are not looked up in ancestors.
(class_definition body: (block (expression_statement (assignment left: (identifier) @field))))
(class_definition body: (block (expression_statement (assignment left: (identifier) @field type: (type [
  (identifier) @type
  (attribute) @type
  (string (string_content) @type.quoted)
  (binary_operator left: [(identifier) (attribute)] @type right: (none))
  (binary_operator left: (none) right: [(identifier) (attribute)] @type)
  (binary_operator left: (subscript value: [(identifier) (attribute)] @type) right: (none))
  (binary_operator left: (none) right: (subscript value: [(identifier) (attribute)] @type))
  (union_type . (type [(identifier) @type (attribute) @type (generic_type . (identifier) @type) (subscript value: [(identifier) (attribute)] @type)]) . (type (none)) .)
  (union_type . (type (none)) . (type [(identifier) @type (attribute) @type (generic_type . (identifier) @type) (subscript value: [(identifier) (attribute)] @type)]) .)
  (generic_type (identifier) @_wrap (type_parameter . (type [(identifier) (attribute)] @type)))
  (subscript value: (attribute attribute: (identifier) @_wrap) subscript: [(identifier) (attribute)] @type)
  (generic_type . (identifier) @type)
  (subscript value: (attribute) @type)
])))) (#any-of? @_wrap "Optional" "ClassVar" "Final" "Annotated" "Required" "NotRequired" "ReadOnly" "InitVar" "Type" "type")
  (#match? @type "^[A-Za-z_][A-Za-z0-9_]*([.][A-Za-z_][A-Za-z0-9_]*)*$") (#not-match? @type "(^|[.])(Optional|ClassVar|Final|Annotated|Required|NotRequired|ReadOnly|InitVar|Type|type)$"))
((assignment left: (attribute object: (identifier) @_self attribute: (identifier) @field)) (#any-of? @_self "self" "cls"))
((assignment left: (attribute object: (identifier) @_self attribute: (identifier) @field) type: (type [
  (identifier) @type
  (attribute) @type
  (string (string_content) @type.quoted)
  (binary_operator left: [(identifier) (attribute)] @type right: (none))
  (binary_operator left: (none) right: [(identifier) (attribute)] @type)
  (binary_operator left: (subscript value: [(identifier) (attribute)] @type) right: (none))
  (binary_operator left: (none) right: (subscript value: [(identifier) (attribute)] @type))
  (union_type . (type [(identifier) @type (attribute) @type (generic_type . (identifier) @type) (subscript value: [(identifier) (attribute)] @type)]) . (type (none)) .)
  (union_type . (type (none)) . (type [(identifier) @type (attribute) @type (generic_type . (identifier) @type) (subscript value: [(identifier) (attribute)] @type)]) .)
  (generic_type (identifier) @_wrap (type_parameter . (type [(identifier) (attribute)] @type)))
  (subscript value: (attribute attribute: (identifier) @_wrap) subscript: [(identifier) (attribute)] @type)
  (generic_type . (identifier) @type)
  (subscript value: (attribute) @type)
])) (#any-of? @_self "self" "cls") (#any-of? @_wrap "Optional" "ClassVar" "Final" "Annotated" "Required" "NotRequired" "ReadOnly" "InitVar" "Type" "type")
  (#match? @type "^[A-Za-z_][A-Za-z0-9_]*([.][A-Za-z_][A-Za-z0-9_]*)*$") (#not-match? @type "(^|[.])(Optional|ClassVar|Final|Annotated|Required|NotRequired|ReadOnly|InitVar|Type|type)$"))
((assignment left: (attribute object: (identifier) @_self attribute: (identifier) @field.valued) !type right: (call function: (identifier) @type))
  (#any-of? @_self "self" "cls") (#match? @type "^_*[A-Z]"))
((assignment left: (attribute object: (identifier) @_self attribute: (identifier) @field.valued) !type right: (call function: (attribute) @type))
  (#any-of? @_self "self" "cls") (#match? @type "^[A-Za-z_][A-Za-z0-9_]*([.][A-Za-z_][A-Za-z0-9_]*)*[.]_*[A-Z][A-Za-z0-9_]*$") (#not-match? @type "^(self|cls)[.]"))
; An attribute holding a class in the class body (client_class = Client) gives an instance of that class when called.
((class_definition body: (block (expression_statement (assignment left: (identifier) @field.call !type right: (identifier) @type))))
  (#match? @type "^_*[A-Z]"))
; Attributes holding a function's result. self.x.f() in the same class goes through the call that produced it.
((assignment left: (attribute object: (identifier) @_self attribute: (identifier) @valued) right: (_) @value) (#any-of? @_self "self" "cls"))
; A method decorated with @property is an attribute of its return type. So is one with a decorator named for being one (cached_property, memoized_property). If it returns Type[T], calling the attribute gives a T.
((decorated_definition
  (decorator [(identifier) @_property (attribute attribute: (identifier) @_property)])
  definition: (function_definition name: (identifier) @field.call return_type: (type (generic_type (identifier) @_class (type_parameter . (type [(identifier) (attribute)] @type) .)))))
  (#match? @_property "property$") (#any-of? @_class "Type" "type"))
((decorated_definition
  (decorator [(identifier) @_property (attribute attribute: (identifier) @_property)])
  definition: (function_definition name: (identifier) @field return_type: (type [
    (identifier) @type
    (attribute) @type
    (string (string_content) @type.quoted)
    (binary_operator left: [(identifier) (attribute)] @type right: (none))
    (binary_operator left: (none) right: [(identifier) (attribute)] @type)
    (binary_operator left: (subscript value: [(identifier) (attribute)] @type) right: (none))
    (binary_operator left: (none) right: (subscript value: [(identifier) (attribute)] @type))
    (union_type . (type [(identifier) @type (attribute) @type (generic_type . (identifier) @type) (subscript value: [(identifier) (attribute)] @type)]) . (type (none)) .)
    (union_type . (type (none)) . (type [(identifier) @type (attribute) @type (generic_type . (identifier) @type) (subscript value: [(identifier) (attribute)] @type)]) .)
    (generic_type (identifier) @_wrap (type_parameter . (type [(identifier) (attribute)] @type)))
    (subscript value: (attribute attribute: (identifier) @_wrap) subscript: [(identifier) (attribute)] @type)
    (generic_type . (identifier) @type)
    (subscript value: (attribute) @type)
  ])))
  (#match? @_property "property$") (#any-of? @_wrap "Optional" "ClassVar" "Final" "Annotated" "Required" "NotRequired" "ReadOnly" "InitVar" "Type" "type")
  (#match? @type "^[A-Za-z_][A-Za-z0-9_]*([.][A-Za-z_][A-Za-z0-9_]*)*$") (#not-match? @type "(^|[.])(Optional|ClassVar|Final|Annotated|Required|NotRequired|ReadOnly|InitVar|Type|type)$"))
; Another name for a class (A: TypeAlias = T) is that class.
((assignment left: (identifier) type: (type [(identifier) @_alias (attribute attribute: (identifier) @_alias)]) right: [
  (identifier) @type
  (attribute) @type
  (subscript value: [(identifier) (attribute)] @type)
  (string (string_content) @type.quoted)
]) @extends.same (#eq? @_alias "TypeAlias"))
; A type variable with a bound has the members of that bound, as a class has those of its ancestor.
((assignment left: (identifier) right: (call function: [(identifier) @_tv (attribute attribute: (identifier) @_tv)] arguments: (argument_list (keyword_argument name: (identifier) @_bound value: [
  (identifier) @type
  (attribute) @type
  (subscript value: [(identifier) (attribute)] @type)
  (string (string_content) @type.quoted)
])))) @extends.ordered (#eq? @_tv "TypeVar") (#eq? @_bound "bound"))
; Ancestors: written by name (Base, m.Base) or with type arguments (Base[T]). Members are looked up in the order written.
((class_definition superclasses: (argument_list [(identifier) @type (attribute) @type (subscript value: [(identifier) (attribute)] @type)])) @extends.ordered
  (#match? @type "^[A-Za-z_][A-Za-z0-9_]*([.][A-Za-z_][A-Za-z0-9_]*)*$"))

; Returned values. A written return type comes first. Otherwise, if the body has exactly one return, it is that value's type.
(function_definition) @returns.scope
(function_definition return_type: (_)) @returns.written
(function_definition return_type: (type [
  (identifier) @type
  (attribute) @type
  (string (string_content) @type.quoted)
  (binary_operator left: [(identifier) (attribute)] @type right: (none))
  (binary_operator left: (none) right: [(identifier) (attribute)] @type)
  (binary_operator left: (subscript value: [(identifier) (attribute)] @type) right: (none))
  (binary_operator left: (none) right: (subscript value: [(identifier) (attribute)] @type))
  (union_type . (type [(identifier) @type (attribute) @type (generic_type . (identifier) @type) (subscript value: [(identifier) (attribute)] @type)]) . (type (none)) .)
  (union_type . (type (none)) . (type [(identifier) @type (attribute) @type (generic_type . (identifier) @type) (subscript value: [(identifier) (attribute)] @type)]) .)
  (generic_type (identifier) @_wrap (type_parameter . (type [(identifier) (attribute)] @type)))
  (subscript value: (attribute attribute: (identifier) @_wrap) subscript: [(identifier) (attribute)] @type)
  (generic_type . (identifier) @type)
  (subscript value: (attribute) @type)
]) (#any-of? @_wrap "Optional" "ClassVar" "Final" "Annotated" "Required" "NotRequired" "ReadOnly" "InitVar" "Type" "type")
  (#match? @type "^[A-Za-z_][A-Za-z0-9_]*([.][A-Za-z_][A-Za-z0-9_]*)*$") (#not-match? @type "(^|[.])(Optional|ClassVar|Final|Annotated|Required|NotRequired|ReadOnly|InitVar|Type|type)$") (#not-match? @type "(^|[.])Self$")) @returns
; A return type that is also the written type of a parameter (def f(x: T) -> T).
((function_definition parameters: (parameters (_ type: (type [
  (identifier) @_own
  (binary_operator (identifier) @_own)
  (generic_type (type_parameter (type (identifier) @_own)))
  (subscript subscript: (identifier) @_own)
]))) return_type: (type [
  (identifier) @_given
  (binary_operator (identifier) @_given)
  (generic_type (type_parameter (type (identifier) @_given)))
  (subscript subscript: (identifier) @_given)
])) @passes (#eq? @_own @_given))
; Calling a class gives an instance of that class.
(class_definition name: (identifier) @type) @returns
; A method declared to return Self or PEP 484 self: _T -> _T returns the receiver's concrete type (@this).
; Rooted at function_definition so decorated and conditional methods match via `by_parent` in extract.rs without holding class-wide query matches.
((function_definition return_type: (type [(identifier) @_self (string (string_content) @_self) (attribute attribute: (identifier) @_self)])) @returns.self (#eq? @_self "Self"))
((function_definition parameters: (parameters . (typed_parameter (identifier) @_self type: (type (identifier) @_tv))) return_type: (type (identifier) @_ret)) @returns.self (#eq? @_self "self") (#eq? @_tv @_ret))
; @overload stubs (typing.overload) are marked so multi-return-type overload sets can preserve each overload's return type safely.
((decorated_definition
  (decorator [(identifier) @_ov (attribute attribute: (identifier) @_ov)])
  definition: (function_definition)) @overload (#eq? @_ov "overload"))
(return_statement) @return
(return_statement (identifier) @returned) @return
((return_statement (call function: (identifier) @type)) @return (#match? @type "^_*[A-Z]"))
((return_statement (call function: (attribute) @type)) @return (#match? @type "^[A-Za-z_][A-Za-z0-9_]*([.][A-Za-z_][A-Za-z0-9_]*)*[.]_*[A-Z][A-Za-z0-9_]*$") (#not-match? @type "^(self|cls)[.]"))
(return_statement [(call) (await)] @returned.call) @return
; The value of each return. Functions with several returns of one value, or returning a value that other files make, are followed through that value.
(return_statement (_) @return.value) @return
[(return_statement (identifier) @base.name) (yield (identifier) @base.name) (expression_list (identifier) @base.name) (tuple (identifier) @base.name)]
(return_statement (none)) @return.none
; The types a function is written to return in a list: a, b = f() with def f() -> Tuple[A, B].
((function_definition return_type: (type (generic_type (identifier) @_tuple (type_parameter (type [
  (identifier) @type
  (attribute) @type
  (string (string_content) @type.quoted)
  (generic_type . (identifier) @type)
  (subscript value: (attribute) @type)
]) @returns.nth)))) (#any-of? @_tuple "Tuple" "tuple"))
; A function written to return a context manager of T gives a T to with f() as x.
((function_definition return_type: (type [
  (generic_type (identifier) @_cm (type_parameter . (type [(identifier) (attribute)] @type) .))
  (subscript value: (attribute attribute: (identifier) @_cm) subscript: [(identifier) (attribute)] @type)
])) @returns.entered.__enter__ (#any-of? @_cm "AbstractContextManager" "ContextManager"))
((function_definition return_type: (type [
  (generic_type (identifier) @_cm (type_parameter . (type [(identifier) (attribute)] @type) .))
  (subscript value: (attribute attribute: (identifier) @_cm) subscript: [(identifier) (attribute)] @type)
])) @returns.entered.__aenter__ (#any-of? @_cm "AbstractAsyncContextManager" "AsyncContextManager"))
; A function that yields gives an iterator, not what it returns. Decorated with contextmanager, with f() as x gives x the value it yields (written Iterator[T], Generator[T, ...]).
(yield) @yields
(yield (_) @yielded)
((decorated_definition
  (decorator [(identifier) @_cm (attribute attribute: (identifier) @_cm)])
  definition: (function_definition) @returns.entered.__enter__) (#eq? @_cm "contextmanager"))
((decorated_definition
  (decorator [(identifier) @_cm (attribute attribute: (identifier) @_cm)])
  definition: (function_definition) @returns.entered.__aenter__) (#eq? @_cm "asynccontextmanager"))
((decorated_definition
  (decorator [(identifier) @_cm (attribute attribute: (identifier) @_cm)])
  definition: (function_definition return_type: (type (generic_type (identifier) @_it (type_parameter . (type [(identifier) (attribute)] @type))))) @returns.entered.__enter__)
  (#eq? @_cm "contextmanager") (#any-of? @_it "Iterator" "Generator" "Iterable"))
((decorated_definition
  (decorator [(identifier) @_cm (attribute attribute: (identifier) @_cm)])
  definition: (function_definition return_type: (type (generic_type (identifier) @_it (type_parameter . (type [(identifier) (attribute)] @type))))) @returns.entered.__aenter__)
  (#eq? @_cm "asynccontextmanager") (#any-of? @_it "AsyncIterator" "AsyncGenerator" "AsyncIterable"))
; Values that are nothing, and values written in a row: a, b = x, y and return x, y.
(assignment right: (none) @value.none)
(return_statement (none) @value.none)
(expression_list (none) @value.none)
(assignment right: [(expression_list) (tuple)] @value.list)
(return_statement [(expression_list) (tuple)] @value.list)
; a, b = f() takes the values f returns by position.
(assignment left: [(pattern_list (identifier) @split @split.nth) (tuple_pattern (identifier) @split @split.nth)] right: (_) @split.from)
((assignment left: [
  (pattern_list (attribute object: (identifier) @_self attribute: (identifier) @split @field) @split.nth)
  (tuple_pattern (attribute object: (identifier) @_self attribute: (identifier) @split @field) @split.nth)
] right: (_) @split.from) (#any-of? @_self "self" "cls"))
; Names bound in except stand in for those of the try block. So do those only older Pythons run, and those hidden from type checkers.
(except_clause) @local.fallback
((if_statement condition: (comparison_operator . (attribute) @_version operators: [">=" ">"] (tuple)) alternative: (_) @local.fallback) (#eq? @_version "sys.version_info"))
((if_statement condition: (comparison_operator . (attribute) @_version operators: ["<" "<="] (tuple)) consequence: (_) @local.fallback) (#eq? @_version "sys.version_info"))
((if_statement condition: [(identifier) @_checking (attribute attribute: (identifier) @_checking)] alternative: (_) @local.fallback) (#eq? @_checking "TYPE_CHECKING"))
((if_statement condition: (not_operator argument: [(identifier) @_checking (attribute attribute: (identifier) @_checking)]) consequence: (_) @local.fallback) (#eq? @_checking "TYPE_CHECKING"))
; global x: assignments to x in the function are to the file's top-level x.
(global_statement (identifier) @local.outermost)

; Imports. The engine builds imported and exported names from these. Names imported at top level are also names of that module.
(import_statement name: (dotted_name) @import.module)
(import_statement name: (aliased_import name: (dotted_name) @import.module alias: (identifier) @import.alias))
(import_from_statement module_name: (_) @import.from name: (dotted_name) @import.name)
(import_from_statement module_name: (_) @import.from name: (aliased_import name: (dotted_name) @import.name alias: (identifier) @import.alias))
(import_from_statement module_name: (_) @import.from (wildcard_import) @import.star)
