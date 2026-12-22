; Rules that read Go package names, definitions, scopes, call sites and import statements. The rules shipped with the grammar library are not used.
; The contract for counting call sites is at the top of measure/truth-go/main.go. These rules record the same sites with the same keys as that contract.
; Of the contract's sites, calls of values held in parameters or local variables are filtered out by the scope rules and not kept by the engine.
; Written types are read for receivers, parameters and variables declared inside functions (@typed), and for the values functions and methods return (@returns). Several results are one list taken by position.
; A variable declared from a single call (@valued, @valued.nth for each of several names) and a call made directly on a call's result (f().m()) follow the return type of the definition that call is linked to.
; Types written on fields of named structs are read too (@field). A call through a field (s.f.m()) goes from s's type to that field's type.
; Embedded types are recorded as ancestors. A method missing from a type is looked up in its embedded types.
; A type embedded in a struct is an ancestor one level deeper than the struct (@extends.nested). A method counts only when exactly one exists at the shallowest depth.
; Types written on package-level variables are read too. Calls through such a variable are followed in the same file, in other files of the same package, and from other packages (p.X.m()).
; Calls through any other value (range variables, elements) link to no definition.
; Calls through a package name are linked by looking in the folder the index imported under that name.
; Do not root a pattern at source_file or statement_list: every node inside costs work and slows indexing. Start at a lower node and write the parent as (#has-parent? @capture "kind").

; The package name. Files in the same folder with the same name form one package.
(package_clause (package_identifier) @package)

; Definitions. Functions and methods span from func to the end of the body. A single underscore (_) is not a name, so it is left out of every definition.
((function_declaration name: (identifier) @name) @definition.function (#not-eq? @name "_"))
; A method's owner is the name of the type written on the receiver. Pointers (*T) and type arguments (T[K]) are stripped. Unreadable shapes are recorded without an owner.
((method_declaration
  receiver: (parameter_list (parameter_declaration type: [
    (type_identifier) @member.of
    (pointer_type (type_identifier) @member.of)
    (generic_type type: (type_identifier) @member.of)
    (pointer_type (generic_type type: (type_identifier) @member.of))
  ])?)
  name: (field_identifier) @name) @definition.method (#not-eq? @name "_"))
; Methods written in an interface. For a named interface, that type name is the owner.
(type_spec name: (type_identifier) @member.of type: (interface_type (method_elem name: (field_identifier) @name) @definition.method))
; Methods of an unnamed interface (written directly as a parameter or field type) have no owner name. Where this overlaps the rule above, the one with an owner wins.
(method_elem name: (field_identifier) @name) @definition.method

; Named types. An ungrouped declaration starts on the line with type; a grouped declaration is one line inside the group.
((type_declaration (type_spec name: (type_identifier) @name type: (interface_type))) @definition.interface (#not-match? @definition.interface "^type\\s*\\(") (#not-eq? @name "_"))
((type_declaration (type_spec name: (type_identifier) @name type: (_) @_of)) @definition.type (#not-match? @definition.type "^type\\s*\\(") (#not-match? @_of "^interface\\b") (#not-eq? @name "_"))
((type_declaration (type_alias name: (type_identifier) @name)) @definition.type (#not-match? @definition.type "^type\\s*\\(") (#not-eq? @name "_"))
((type_declaration "(" (type_spec name: (type_identifier) @name type: (interface_type)) @definition.interface) (#not-eq? @name "_"))
((type_declaration "(" (type_spec name: (type_identifier) @name type: (_) @_of) @definition.type) (#not-match? @_of "^interface\\b") (#not-eq? @name "_"))
((type_declaration "(" (type_alias name: (type_identifier) @name) @definition.type) (#not-eq? @name "_"))

; Package-level variables and constants. Several names on one line give one definition per name.
((var_declaration (var_spec name: (identifier) @name)) @definition.variable @_in (#not-eq? @name "_") (#has-parent? @_in "source_file"))
((var_declaration (var_spec_list (var_spec name: (identifier) @name) @definition.variable)) @_in (#not-eq? @name "_") (#has-parent? @_in "source_file"))
((const_declaration (const_spec name: (identifier) @name) @definition.variable) @_in (#not-eq? @name "_") (#has-parent? @_in "source_file"))
; A variable holding a function literal directly is a function. Inside functions, only these variables are definitions.
((var_declaration (var_spec name: (identifier) @name value: (expression_list . (func_literal) .))) @definition.function (#not-eq? @name "_"))
((var_spec_list (var_spec name: (identifier) @name value: (expression_list . (func_literal) .)) @definition.function) (#not-eq? @name "_"))
(short_var_declaration left: (expression_list . (identifier) @name .) right: (expression_list . (func_literal) .)) @definition.function
; Two names holding two values (a, b := func() {}, func() {}) pair up by position. Three or more are not read.
((short_var_declaration left: (expression_list . (identifier) @name . (_) .) right: (expression_list . (func_literal) . (_) .)) @definition.function (#not-eq? @name "_"))
((short_var_declaration left: (expression_list . (_) . (identifier) @name .) right: (expression_list . (_) . (func_literal) .)) @definition.function (#not-eq? @name "_"))

; Scopes: functions, methods, function literals, blocks, if, for, switch, select and their cases. Each case is its own block even without braces.
; Type declarations, function types and methods written in interfaces are scopes too. Type parameters and parameter names written there are not visible outside.
[(function_declaration) (method_declaration) (func_literal)
 (if_statement) (for_statement) (expression_switch_statement) (type_switch_statement) (select_statement)
 (expression_case) (type_case) (default_case) (communication_case)
 (type_spec) (type_alias) (function_type) (method_elem)] @local.scope
; A function body is not a separate scope. Parameters, receivers, named results and the body's top-level names share one scope.
; A parameter written again on the left of := at the top of the body (x, err := f()) is not a new variable but that parameter, with the type written on the parameter.
; As a separate scope, the later x would read as a new variable of f's return type.
((block) @local.scope @_in (#has-parent? @_in "statement_list"))
(labeled_statement (block) @local.scope)
(if_statement consequence: (block) @local.scope)
(if_statement alternative: (block) @local.scope)
(for_statement body: (block) @local.scope)

; A declared name is bound to the scope around its declaration. At file top level it is a package name. Methods cannot be called by bare name, so they are not bound.
(function_declaration name: (identifier) @local.declaration)
(type_spec name: (type_identifier) @local.declaration @local.type)
(type_alias name: (type_identifier) @local.declaration @local.type)
; var and const are bound to the scope where they are written, at file top level and inside functions alike.
(var_spec name: (identifier) @local.definition)
(const_spec name: (identifier) @local.definition)
; Variables and constants declared inside a function are visible from the end of their declaration (one var, const or := line) to the end of the block. Package-level ones are visible everywhere.
; Using the same name inside or before the declaration refers to the outer name: the right-hand x in x := x(), the x inside x := func() { x() }, the log in log := log.New().
; Parameters, receivers, named results and type parameters are visible anywhere in the function.
((var_declaration (var_spec name: (identifier) @local.definition) @local.after) @_in (#has-parent? @_in "statement_list"))
((var_declaration (var_spec_list (var_spec name: (identifier) @local.definition) @local.after)) @_in (#has-parent? @_in "statement_list"))
((const_declaration (const_spec name: (identifier) @local.definition) @local.after) @_in (#has-parent? @_in "statement_list"))
; ponytail: types declared inside a function are treated as visible anywhere in their block; in Go they are visible from where the name is written. Labeled var and const declarations (L: var x = 1) are also treated as visible anywhere in the block.
;   If such code shows up in the measured repositories, put @local.after on that shape too.
;   A type declared at the top of the body also shadows the same name written on parameters and results (func f(x T) { type T struct{} }). In Go that T is the package's type. That type is just not read; nothing is linked wrongly.
; Names that receive values. Missing one would wrongly link calls of that name to a same-named function of the package.
; Parameters, receivers and named results are all the same node in the grammar.
(parameter_declaration name: (identifier) @local.definition)
(variadic_parameter_declaration name: (identifier) @local.definition)
(type_parameter_declaration name: (identifier) @local.definition @local.type)
; Type arguments written on the receiver's type (func (b *Box[T]) Get()) are that method's type parameters.
(method_declaration receiver: (parameter_list (parameter_declaration type: [
  (generic_type type_arguments: (type_arguments (type_elem (type_identifier) @local.definition @local.type)))
  (pointer_type (generic_type type_arguments: (type_arguments (type_elem (type_identifier) @local.definition @local.type))))
])))
(short_var_declaration left: (expression_list (identifier) @local.definition)) @local.after
; range and receive statements (case v := <-ch) introduce new names only when written with :=. = assigns to existing variables. The expression on the right does not see the new names.
(range_clause left: (expression_list (identifier) @local.definition) ":=") @local.after
(receive_statement left: (expression_list (identifier) @local.definition) ":=") @local.after
; The name a type switch receives (switch v := x.(type)). The asserted expression x does not see the new name.
(type_switch_statement alias: (expression_list (identifier) @local.definition) value: (_) @local.after)

; Written types of receivers and parameters (the same node in the grammar). Matched once per name, so names written together (a, b T) each get that type.
; Pointers are stripped one level (*T) and types with type arguments are read by name only (T[K]). Types from other packages are kept as written (p.T).
; Slices, arrays, maps, channels, function types, variadic parameters and pointers to pointers (**T) are not read: those values have no methods of T.
; If the type name is bound at that spot to a type parameter or a type declared inside the function (@local.type), it is not the package's name and is not read.
; Names bound to values do not shadow. Even if a parameter name equals a type name (client client, kv *kv), that name in the type position is the package's type.
((parameter_declaration name: (identifier) @typed type: [
  (type_identifier) @type
  (qualified_type) @type
  (generic_type type: [(type_identifier) (qualified_type)] @type)
  (pointer_type [(type_identifier) (qualified_type)] @type)
  (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
]) (#match? @type "^\\w+(\\.\\w+)?$"))

; Types written on variables declared inside functions. Shapes read and names shadowed are the same as for parameters.
; var x T is the written type even with a value (var x T = f()). The type is fixed by the declaration only; later assignments (x = f()) do not change it.
((var_declaration (var_spec name: (identifier) @typed type: [
  (type_identifier) @type
  (qualified_type) @type
  (generic_type type: [(type_identifier) (qualified_type)] @type)
  (pointer_type [(type_identifier) (qualified_type)] @type)
  (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
])) @_in (#match? @type "^\\w+(\\.\\w+)?$") (#has-parent? @_in "statement_list"))
((var_declaration (var_spec_list (var_spec name: (identifier) @typed type: [
  (type_identifier) @type
  (qualified_type) @type
  (generic_type type: [(type_identifier) (qualified_type)] @type)
  (pointer_type [(type_identifier) (qualified_type)] @type)
  (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
]))) @_in (#match? @type "^\\w+(\\.\\w+)?$") (#has-parent? @_in "statement_list"))
; If a single name declared with := holds a value with a written type, that is its type: a literal (T{}), the address of a literal (&T{}), new(T), a type assertion (x.(T)).
; With a type assertion the first name has that type even with a second name (y, ok := x.(T)). The value of new(*T) is a pointer to a pointer and is not read.
; Container literals, make, conversions and type switches are read by separate rules below (@type.held, @returns, @narrowed).
((short_var_declaration left: (expression_list . (identifier) @typed .) right: (expression_list . [
  (composite_literal type: [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)])
  (unary_expression operator: "&" operand: (composite_literal type: [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)]))
] .)) (#match? @type "^\\w+(\\.\\w+)?$"))
((short_var_declaration left: (expression_list . (identifier) @typed .)
  right: (expression_list . (call_expression function: (identifier) @_new arguments: (argument_list . [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)] .)) .))
  (#eq? @_new "new") (#match? @type "^\\w+(\\.\\w+)?$"))
; Values held in var declarations work the same way (var x = T{}, var x = &T{}, var x = new(T)), grouped declarations included. Type assertions are rarely received with var, so they are not read.
((var_declaration [
  (var_spec . name: (identifier) @typed !type value: (expression_list . [(composite_literal type: [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)]) (unary_expression operator: "&" operand: (composite_literal type: [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)]))] .))
  (var_spec_list (var_spec . name: (identifier) @typed !type value: (expression_list . [(composite_literal type: [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)]) (unary_expression operator: "&" operand: (composite_literal type: [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)]))] .)))
]) @_in (#match? @type "^\\w+(\\.\\w+)?$") (#has-parent? @_in "statement_list"))
((var_declaration [
  (var_spec . name: (identifier) @typed !type value: (expression_list . (call_expression function: (identifier) @_new arguments: (argument_list . [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)] .)) .))
  (var_spec_list (var_spec . name: (identifier) @typed !type value: (expression_list . (call_expression function: (identifier) @_new arguments: (argument_list . [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)] .)) .)))
]) @_in (#eq? @_new "new") (#match? @type "^\\w+(\\.\\w+)?$") (#has-parent? @_in "statement_list"))
((short_var_declaration left: (expression_list . (identifier) @typed) right: (expression_list . (type_assertion_expression type: [
  (type_identifier) @type
  (qualified_type) @type
  (generic_type type: [(type_identifier) (qualified_type)] @type)
  (pointer_type [(type_identifier) (qualified_type)] @type)
  (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
]) .)) (#match? @type "^\\w+(\\.\\w+)?$"))
; The name a type switch receives (switch v := x.(type)) has that type inside a case naming exactly one type (@narrowed). That case rebinds the name to the type (@narrowed.at).
; In cases naming several types, default and case nil it keeps x's type, so nothing is read. Shapes read and names shadowed are the same as for a type assertion received with :=.
; A single type means the type is directly followed by a colon. If a comment sits in between (case T /* c */, U:) whether more types follow is unknown, so it is not read.
((type_switch_statement alias: (expression_list . (identifier) @narrowed .) (type_case . type: [
  (type_identifier) @type
  (qualified_type) @type
  (generic_type type: [(type_identifier) (qualified_type)] @type)
  (pointer_type [(type_identifier) (qualified_type)] @type)
  (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
] @narrowed.at . ":")) (#match? @type "^\\w+(\\.\\w+)?$") (#not-eq? @type "nil"))
; A name typed as an unnamed interface (x, ok := y.(interface{ M() }), parameters, var x interface{ M() }, case interface{ M() }:) is a value of that interface (@type.inline).
; A method called through that name is that definition if it is written directly in that interface. Methods of embedded interfaces are not read.
(short_var_declaration left: (expression_list . (identifier) @typed) right: (expression_list . (type_assertion_expression type: (interface_type) @type.inline) .))
(parameter_declaration name: (identifier) @typed type: (interface_type) @type.inline)
((var_declaration (var_spec name: (identifier) @typed type: (interface_type) @type.inline)) @_in (#has-parent? @_in "statement_list"))
(type_switch_statement alias: (expression_list . (identifier) @narrowed .) (type_case . type: (interface_type) @type.inline @narrowed.at . ":"))

; Types written as containers (slices, arrays, maps, channels). The written text stands in the type-name position (@type.held), and one row owned by that text records the element type.
; There are two steps that take an element out: by position (@type.each: slice, array, map values) and by receiving (@type.sent: channels).
; Element types are read like parameters (T, *T, p.T, T[K]); if the element is itself a container, it is that container's text. Nested containers ([][]T, map[K][]T) get one row per level.
; Containers whose element is a predeclared type or an unreadable shape ([]byte, []func(), []*[]T, []struct{}) get no row, and the engine does not read them.
; Map keys, string characters and pointers to arrays (*[N]T) are not read.
([(slice_type element: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held (struct_type) @type.held
  ]) (array_type element: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held (struct_type) @type.held
  ]) (implicit_length_array_type element: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held (struct_type) @type.held
  ]) (map_type value: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held (struct_type) @type.held
  ])] @type.each
  (#match? @type "^\\w+(\\.\\w+)?$") (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))
((channel_type value: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held (struct_type) @type.held
  ]) @type.sent
  (#match? @type "^\\w+(\\.\\w+)?$") (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))
; An unnamed struct written as a container element ([]struct{ f T }) goes in one step from the struct text through the field name to the field's type. Table-driven tests use this shape.
; Embedded types (struct{ T }) and pointer elements ([]*struct{}) are not read. Bodies of named structs have their own field rows and are not read here.
((_ element: (struct_type (field_declaration_list (field_declaration name: (field_identifier) @type.key type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held
  ]))) @type.part)
  (#match? @type "^\\w+(\\.\\w+)?$") (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))
((_ value: (struct_type (field_declaration_list (field_declaration name: (field_identifier) @type.key type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held
  ]))) @type.part)
  (#match? @type "^\\w+(\\.\\w+)?$") (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))
; Parameters and in-function vars written as containers. Elements taken from that name are resolved in the same file. Names written with a function type (f func() *T) take the same position.
(parameter_declaration name: (identifier) @typed type: [(slice_type) (array_type) (map_type) (channel_type) (function_type)] @type.held)
((var_declaration (var_spec name: (identifier) @typed type: [(slice_type) (array_type) (map_type) (channel_type) (function_type)] @type.held)) @_in (#has-parent? @_in "statement_list"))
((var_declaration (var_spec_list (var_spec name: (identifier) @typed type: [(slice_type) (array_type) (map_type) (channel_type) (function_type)] @type.held))) @_in (#has-parent? @_in "statement_list"))
; A function type is a container that yields a value when called (@type.called). The value has the type of the written result, or is the list of several results. Shapes read and names shadowed are the same as for function return types.
; The value of calling a name with that type (f().m(), x := f()) is the value after the call step from that name (@hop.called). Only when the name is a parameter or an in-function variable.
; Calling a value of a named function type (type F func() *T) takes the same step from the text of the function type F records as its ancestor. F's methods and the methods of the value returned by calling F are different.
((function_type result: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (parameter_list . (parameter_declaration type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))]) @_one .)
  ]) @type.called
  (#match? @type "^\\w+(\\.\\w+)?$") (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr") (#not-match? @_one "^\\w+\\s*,"))
; A variadic parameter (xs ...*T) is a slice inside the function. It has no container text of its own, so the parameter node's text is used.
((variadic_parameter_declaration type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
  ]) @type.each
  (#match? @type "^\\w+(\\.\\w+)?$") (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))
(variadic_parameter_declaration name: (identifier) @typed) @type.held
; Container literals ([]*T{}, map[K]T{}) and make held when declaring a single name are that container too. Only the predeclared make takes a type as an argument, so it is not confused with same-named functions.
(short_var_declaration left: (expression_list . (identifier) @typed .) right: (expression_list . (composite_literal type: [(slice_type) (array_type) (implicit_length_array_type) (map_type)] @type.held) .))
((short_var_declaration left: (expression_list . (identifier) @typed .) right: (expression_list . (call_expression function: (identifier) @_make arguments: (argument_list . [(slice_type) (map_type) (channel_type)] @type.held)) .)) (#eq? @_make "make"))
; A named container made with make (x := make(Ts, n)) has that type.
((short_var_declaration left: (expression_list . (identifier) @typed .) right: (expression_list . (call_expression function: (identifier) @_make arguments: (argument_list . [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)])) .))
  (#eq? @_make "make") (#match? @type "^\\w+(\\.\\w+)?$"))
((var_declaration [
  (var_spec . name: (identifier) @typed !type value: (expression_list . (composite_literal type: [(slice_type) (array_type) (implicit_length_array_type) (map_type)] @type.held) .))
  (var_spec_list (var_spec . name: (identifier) @typed !type value: (expression_list . (composite_literal type: [(slice_type) (array_type) (implicit_length_array_type) (map_type)] @type.held) .)))
]) @_in (#has-parent? @_in "statement_list"))
((var_declaration [
  (var_spec . name: (identifier) @typed !type value: (expression_list . (call_expression function: (identifier) @_make arguments: (argument_list . [(slice_type) (map_type) (channel_type)] @type.held)) .))
  (var_spec_list (var_spec . name: (identifier) @typed !type value: (expression_list . (call_expression function: (identifier) @_make arguments: (argument_list . [(slice_type) (map_type) (channel_type)] @type.held)) .)))
]) @_in (#eq? @_make "make") (#has-parent? @_in "statement_list"))
; Expressions that take an element. xs[i] is the element taken from xs by position. For a map it is the value (m[k]); with a second name (v, ok := m[k]) the first name is the value.
; Type-argument expressions (F[T]) are the same node in the grammar, but types and functions have no element rows, so they do not link.
; A slice expression (xs[a:b]) has the same element as before slicing. Slices and named slices keep their type; slicing an array keeps only the element. It is skipped only where an element is taken.
(slice_expression operand: (_) @chain.of) @chain.same
(slice_expression operand: (identifier) @base.name)
; An address (&x), what a pointer points to (*p) and a parenthesized value ((x)) have the same methods as the value inside.
(unary_expression operator: ["&" "*"] operand: (_) @chain.of) @chain.same
(unary_expression operator: ["&" "*"] operand: (identifier) @base.name)
(parenthesized_expression (_) @chain.of) @chain.same
(parenthesized_expression (identifier) @base.name)
(index_expression operand: (_) @hop.of) @hop.each
(index_expression operand: (identifier) @base.name)
(call_expression function: (selector_expression operand: (index_expression) @receiver field: (field_identifier) @name)) @reference.call
(short_var_declaration left: (expression_list . (identifier) @valued) right: (expression_list . (index_expression) @value .))
; A value received from a channel (<-ch) is an element taken by receiving: names declared by receiving (v := <-ch, v, ok := <-ch, case v := <-ch) and the single name of a range over a channel.
; A range with a single name gives elements only over channels. Slices and maps have no receive row, so positions and keys are not read as elements.
; Parenthesized immediate calls ((<-ch).m()) are not read.
(unary_expression operator: "<-" operand: (_) @hop.of) @hop.sent
(unary_expression operator: "<-" operand: (identifier) @base.name)
(short_var_declaration left: (expression_list . (identifier) @valued) right: (expression_list . (unary_expression operator: "<-") @value .))
(receive_statement left: (expression_list . (identifier) @valued) ":=" right: (unary_expression operator: "<-") @value)
(range_clause left: (expression_list . (identifier) @valued.sent .) ":=" right: (_) @value)
; The second name of a range directly over a container literal (for _, v := range []T{a, b}) has the element type written in that literal.
((range_clause left: (expression_list . (_) . (identifier) @typed .) ":=" right: (composite_literal type: (_ element: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held (struct_type) @type.held
  ])))
  (#match? @type "^\\w+(\\.\\w+)?$") (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))
((range_clause left: (expression_list . (_) . (identifier) @typed .) ":=" right: (composite_literal type: (map_type value: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held (struct_type) @type.held
  ])))
  (#match? @type "^\\w+(\\.\\w+)?$") (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))
; The second name of a range is the element taken by position from the ranged value (slices, arrays, maps). It is a new name only when written with :=.
; The first name is a position or key and is not read. A range with a single name (for x := range xs) is also a position or key unless ranging over a channel.
; Names of a range over integers or functions do not link: those types have no element rows.
(range_clause left: (expression_list . (_) . (identifier) @valued.each .) ":=" right: (_) @value)
(range_clause right: (identifier) @base.name)

; Types written on package-level variables. Shapes read are the same as for in-function variables. Types written on the value (var x = T{}, var x = &T{}, var x = new(T)) are read too.
; In the same file it becomes the via of calls through that name; it is also recorded on a row with an empty owner so other files of the same package can follow it.
; It is also recorded as the variable's ancestor (@extends). Other packages write the variable as `p.X`; the walk finds that name on the same row as type names and climbs to the ancestor.
; The node that records the ancestor is the definition node: for an ungrouped declaration the line with var, for a grouped one the line inside. With several names on one line (var a, b T) only the first records the ancestor.
; Predeclared type names are not read: the repositories call no methods through variables of those types, and recording them adds a row per file that the package lookup never finds.
((var_declaration [
  (var_spec name: (identifier) @typed type: [
    (type_identifier) @type
    (qualified_type) @type
    (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type)
    (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
  ])
  (var_spec_list (var_spec name: (identifier) @typed type: [
    (type_identifier) @type
    (qualified_type) @type
    (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type)
    (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
  ]) @extends)
]) @extends @_in (#match? @type "^\\w+(\\.\\w+)?$") (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr") (#has-parent? @_in "source_file"))
((var_declaration [
  (var_spec . name: (identifier) @typed !type value: (expression_list . [(composite_literal type: [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)]) (unary_expression operator: "&" operand: (composite_literal type: [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)]))] .))
  (var_spec_list (var_spec . name: (identifier) @typed !type value: (expression_list . [(composite_literal type: [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)]) (unary_expression operator: "&" operand: (composite_literal type: [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)]))] .)) @extends)
]) @extends @_in (#match? @type "^\\w+(\\.\\w+)?$") (#has-parent? @_in "source_file"))
((var_declaration [
  (var_spec . name: (identifier) @typed !type value: (expression_list . (call_expression function: (identifier) @_new arguments: (argument_list . [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)] .)) .))
  (var_spec_list (var_spec . name: (identifier) @typed !type value: (expression_list . (call_expression function: (identifier) @_new arguments: (argument_list . [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)] .)) .)) @extends)
]) @extends @_in (#eq? @_new "new") (#match? @type "^\\w+(\\.\\w+)?$") (#has-parent? @_in "source_file"))
; Package-level variables written as containers (var xs []*T, var xs = []*T{}) work the same way. The container text is the variable's type and ancestor.
((var_declaration [
  (var_spec name: (identifier) @typed type: [(slice_type) (array_type) (map_type) (channel_type)] @type.held)
  (var_spec_list (var_spec name: (identifier) @typed type: [(slice_type) (array_type) (map_type) (channel_type)] @type.held) @extends)
]) @extends @_in (#has-parent? @_in "source_file"))
((var_declaration [
  (var_spec . name: (identifier) @typed !type value: (expression_list . (composite_literal type: [(slice_type) (array_type) (implicit_length_array_type) (map_type)] @type.held) .))
  (var_spec_list (var_spec . name: (identifier) @typed !type value: (expression_list . (composite_literal type: [(slice_type) (array_type) (implicit_length_array_type) (map_type)] @type.held) .)) @extends)
]) @extends @_in (#has-parent? @_in "source_file"))

; The type of the value returned by functions, methods and methods written in interfaces. Shapes read and names shadowed are the same as for parameters.
; A single result may be named or in parentheses ((x T), (T)). Several results ((T, error), (a, b T)) are read by the rules after the container results below.
; Predeclared type names (error, string, int) are not read: half of all return types are those names, and recording them adds a row per file that the package lookup never finds.
; ponytail: if a package redeclares such a name (type error struct{}), the value of a function returning that type is not followed. A link goes missing; nothing is linked wrongly.
;   If such a package shows up in the measured repositories, delete this list and measure the row count again.
([
  (function_declaration result: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (parameter_list . (parameter_declaration type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))]) @_one .)
  ])
  (method_declaration result: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (parameter_list . (parameter_declaration type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))]) @_one .)
  ])
  (method_elem result: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (parameter_list . (parameter_declaration type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))]) @_one .)
  ])
] @returns (#match? @type "^\\w+(\\.\\w+)?$") (#not-match? @_one "^\\w+\\s*,")
  (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))
; A value converted to a named type (T(x), p.T(x), T[K](x)) has that type. The grammar reads a conversion as a call, so the type's definition is recorded as returning its own name.
; A variable holding that value (x := T(y)) and a call directly on it (T(y).m()) then find that type's methods the same way as a call's result. Only when the called name links to the type's definition.
; The node is the same as the type's definition node. Aliases (type A = B) are not recorded. Types declared inside functions are shadowed as above and not recorded.
((type_declaration (type_spec name: (type_identifier) @type)) @returns (#not-match? @returns "^type\\s*\\("))
(type_declaration "(" (type_spec name: (type_identifier) @type) @returns)
; A name declared holding a single function literal (f := func() *T {}, var f = func() T {}) is a function, and the value of calling it has the type of the literal's written result.
; A variable's type is fixed by its declaration, so assigning another function later (f = g) does not change the result type. The node is the same as that name's definition node.
; Two names holding two literals (a, b := func() T {}, func() U {}) share one definition node and are not read.
([
  (short_var_declaration left: (expression_list . (identifier) .) right: (expression_list . (func_literal result: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (parameter_list . (parameter_declaration type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))]) @_one .)
  ]) .)) @returns
  (var_declaration (var_spec value: (expression_list . (func_literal result: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (parameter_list . (parameter_declaration type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))]) @_one .)
  ]) .))) @returns
  (var_spec_list (var_spec value: (expression_list . (func_literal result: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (parameter_list . (parameter_declaration type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))]) @_one .)
  ]) .)) @returns)
] (#match? @type "^\\w+(\\.\\w+)?$") (#not-match? @_one "^\\w+\\s*,")
  (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))
; This group and the sync.OnceValues group with several results below are the only rules that read standard-library functions by name. All other rules read only what is written in the repository's source.
; To remove them, delete both groups and the @returns.imported role.
; The value of calling a package-level variable declared with a single sync.OnceValue(func() T {}) or sync.OnceValues(func() (T, error) {}) has the type of the literal's written result, or is its list of results.
; Both functions return a function with the same results as the function they receive (the sync package since Go 1.21, under the Go 1 compatibility promise). Read only when sync is the package this file imports from the path "sync" (@returns.imported).
; Not read if imported under another name (s "sync") or from a different path (x/sync). In-function variables are not definitions, so they are not read. Non-literal arguments (sync.OnceValue(f)) are not read either.
([
  (var_declaration (var_spec . name: (identifier) !type value: (expression_list . (call_expression function: (selector_expression operand: (identifier) @returns.imported field: (field_identifier) @_once) arguments: (argument_list . (func_literal result: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (parameter_list . (parameter_declaration type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))]) @_one .)
  ]) .)) .))) @returns
  (var_spec_list (var_spec . name: (identifier) !type value: (expression_list . (call_expression function: (selector_expression operand: (identifier) @returns.imported field: (field_identifier) @_once) arguments: (argument_list . (func_literal result: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (parameter_list . (parameter_declaration type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))]) @_one .)
  ]) .)) .)) @returns)
] (#eq? @returns.imported "sync") (#any-of? @_once "OnceValue" "OnceValues") (#match? @type "^\\w+(\\.\\w+)?$") (#not-match? @_one "^\\w+\\s*,")
  (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))
; First results written as containers work the same way. For elements taken from the call's result (f()[i].m(), range f()), the walk goes from the container text to the element type.
; Nesting alternatives inside an alternative in the result position makes the grammar library match only the first inner shape, so the container shapes are spelled out in the outer alternative.
([
  (function_declaration result: [(slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held (parameter_list . (parameter_declaration type: [(slice_type) (array_type) (map_type) (channel_type)] @type.held) @_one .)])
  (method_declaration result: [(slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held (parameter_list . (parameter_declaration type: [(slice_type) (array_type) (map_type) (channel_type)] @type.held) @_one .)])
  (method_elem result: [(slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held (parameter_list . (parameter_declaration type: [(slice_type) (array_type) (map_type) (channel_type)] @type.held) @_one .)])
] @returns (#not-match? @_one "^\\w+\\s*,"))
; Several results ((*T, error), (a, b T)) are one list of values taken by position. The definition returns the list's text, and each result whose type is read is a row taking it out by its position (@type.nth).
; The first result's row is the list's ancestor: the list is its first value where no later one is taken out.
; A list is several results when it has two or more declarations or its first declaration groups two or more names. Results of function literals held in one name, of sync.OnceValues, of function types and of function-typed fields work the same way.
; A name taking several values from one call (a, b := f(), var a, b = f()) takes the value at its position (@valued.nth), so each name follows its own result.
[
  (function_declaration result: (parameter_list . (parameter_declaration) . (parameter_declaration)) @type.held)
  (function_declaration result: (parameter_list . (parameter_declaration . name: (identifier) . name: (identifier))) @type.held)
  (method_declaration result: (parameter_list . (parameter_declaration) . (parameter_declaration)) @type.held)
  (method_declaration result: (parameter_list . (parameter_declaration . name: (identifier) . name: (identifier))) @type.held)
  (method_elem result: (parameter_list . (parameter_declaration) . (parameter_declaration)) @type.held)
  (method_elem result: (parameter_list . (parameter_declaration . name: (identifier) . name: (identifier))) @type.held)
] @returns
[
  (short_var_declaration left: (expression_list . (identifier) .) right: (expression_list . (func_literal result: (parameter_list . (parameter_declaration) . (parameter_declaration)) @type.held) .))
  (short_var_declaration left: (expression_list . (identifier) .) right: (expression_list . (func_literal result: (parameter_list . (parameter_declaration . name: (identifier) . name: (identifier))) @type.held) .))
  (var_declaration (var_spec value: (expression_list . (func_literal result: (parameter_list . (parameter_declaration) . (parameter_declaration)) @type.held) .)))
  (var_declaration (var_spec value: (expression_list . (func_literal result: (parameter_list . (parameter_declaration . name: (identifier) . name: (identifier))) @type.held) .)))
] @returns
[
  (var_spec_list (var_spec value: (expression_list . (func_literal result: (parameter_list . (parameter_declaration) . (parameter_declaration)) @type.held) .)) @returns)
  (var_spec_list (var_spec value: (expression_list . (func_literal result: (parameter_list . (parameter_declaration . name: (identifier) . name: (identifier))) @type.held) .)) @returns)
]
([
  (var_declaration (var_spec . name: (identifier) !type value: (expression_list . (call_expression function: (selector_expression operand: (identifier) @returns.imported field: (field_identifier) @_once) arguments: (argument_list . (func_literal result: (parameter_list . (parameter_declaration) . (parameter_declaration)) @type.held) .)) .))) @returns
  (var_spec_list (var_spec . name: (identifier) !type value: (expression_list . (call_expression function: (selector_expression operand: (identifier) @returns.imported field: (field_identifier) @_once) arguments: (argument_list . (func_literal result: (parameter_list . (parameter_declaration) . (parameter_declaration)) @type.held) .)) .)) @returns)
] (#eq? @returns.imported "sync") (#eq? @_once "OnceValues"))
(function_type result: (parameter_list . (parameter_declaration) . (parameter_declaration)) @type.held) @type.called
(function_type result: (parameter_list . (parameter_declaration . name: (identifier) . name: (identifier))) @type.held) @type.called
((type_spec type: (struct_type (field_declaration_list (field_declaration name: (field_identifier) @field.call type: (function_type result: (parameter_list . (parameter_declaration) . (parameter_declaration)) @type.held))))))
((type_spec type: (struct_type (field_declaration_list (field_declaration name: (field_identifier) @field.call type: (function_type result: (parameter_list . (parameter_declaration . name: (identifier) . name: (identifier))) @type.held))))))
; The rows of the results. Each grouped name is its own position. Shapes read and names shadowed are the same as for parameters; containers and function types are their written text.
; A type parameter in any result hides the whole list, as for an unnamed struct's fields: its row would point at a package type of the same name.
((_ result: (parameter_list (parameter_declaration name: (identifier) @type.nth type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held (function_type) @type.held
  ])) @type.part)
  (#match? @type "^\\w+(\\.\\w+)?$") (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))
((_ result: (parameter_list (parameter_declaration !name type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held (function_type) @type.held
  ]) @type.nth) @type.part)
  (#match? @type "^\\w+(\\.\\w+)?$") (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))
; A variable declared from a single call is the value that call returns (x := f(), x, err := f(), var x = f()). The first name on the left is that value; with several results it is the list of them, which is its first result.
; Later names are the results at their positions (@valued.nth).
; Declarations with two or more values (a, b := f(), g()) and vars with a written type are not read here; a written type takes precedence.
; Assignments (x = f()) are not declarations and are not read. A variable's type stays as declared.
(short_var_declaration left: (expression_list . (identifier) @valued) right: (expression_list . (call_expression) @value .))
((short_var_declaration left: (expression_list (identifier) @valued.nth) @_left right: (expression_list . (call_expression) @value .)) (#match? @_left ","))
((var_declaration (var_spec . name: (identifier) @valued !type value: (expression_list . (call_expression) @value .))) @_in (#has-parent? @_in "statement_list"))
((var_declaration (var_spec_list (var_spec . name: (identifier) @valued !type value: (expression_list . (call_expression) @value .)))) @_in (#has-parent? @_in "statement_list"))
; Package-level variables declared from a single call (var x = f()) work the same way in the same file.
; For other files of the package and other packages (p.X), the name the call was written with is recorded on the variable's row (@type.made). A walk reaching the variable goes on from the return type of the definition that name links to in this file.
; Only calls of a name or of a package's name (f(), p.F()) without type arguments. new and make take a type, not a value, and are read by the rules above.
((var_declaration [
  (var_spec . name: (identifier) @typed . value: (expression_list . (call_expression function: [(identifier) (selector_expression operand: (identifier) field: (field_identifier))] @type.made !type_arguments) .) !type)
  (var_spec_list (var_spec . name: (identifier) @typed . value: (expression_list . (call_expression function: [(identifier) (selector_expression operand: (identifier) field: (field_identifier))] @type.made !type_arguments) .) !type))
]) @_in (#not-any-of? @type.made "new" "make") (#has-parent? @_in "source_file"))
((var_declaration [
  (var_spec . name: (identifier) @valued !type value: (expression_list . (call_expression) @value .))
  (var_spec_list (var_spec . name: (identifier) @valued !type value: (expression_list . (call_expression) @value .)))
]) @_in (#has-parent? @_in "source_file"))
((var_spec name: (identifier) @valued.nth !type value: (expression_list . (call_expression) @value .)) @_spec (#match? @_spec "^\\w+\\s*,"))
; A variable declared holding a single field is that field (x := s.f, var x = s.f). Calls through that name read as calls through f on s's type.
; A copy of another name, its address, what a pointer points to, a slice of it and a parenthesized value (x := y, &y, &s.f, &xs[i], *p, y[a:b], (y)) are that value the same way.
; Go calls the methods of T and *T alike through both, so & and * keep the type (below). A name alone on the right is where its chain starts.
(short_var_declaration left: (expression_list . (identifier) .) right: (expression_list . (identifier) @base.name .))
(var_spec . name: (identifier) !type value: (expression_list . (identifier) @base.name .))
(short_var_declaration left: (expression_list . (identifier) @valued .) right: (expression_list . [(selector_expression) (identifier) (unary_expression operator: ["&" "*"]) (slice_expression) (parenthesized_expression)] @value .))
((var_declaration (var_spec . name: (identifier) @valued !type value: (expression_list . [(selector_expression) (identifier) (unary_expression operator: ["&" "*"]) (slice_expression) (parenthesized_expression)] @value .))) @_in (#has-parent? @_in "statement_list"))
((var_declaration (var_spec_list (var_spec . name: (identifier) @valued !type value: (expression_list . [(selector_expression) (identifier) (unary_expression operator: ["&" "*"]) (slice_expression) (parenthesized_expression)] @value .)))) @_in (#has-parent? @_in "statement_list"))

; Fields of named structs. Only structs declared at package level are read. The walk points at types by (file, name), and a type declared inside a function can share its name with a package type.
; The node holding the fields (@members) is the one whose parent is the definition node: for an ungrouped declaration the line with type is the definition; for a grouped one, the line inside.
((type_declaration (type_spec type: (struct_type)) @members) @_whole @_in (#not-match? @_whole "^type\\s*\\(") (#has-parent? @_in "source_file"))
((type_declaration "(" (type_spec type: (struct_type) @members)) @_in (#has-parent? @_in "source_file"))
; One row per field name (a, b T gives two). Shapes read and names shadowed are the same as for parameters. Only fields written directly in the struct; those inside an unnamed struct used as a field type are not read.
; Fields whose type cannot be read (slices, maps, function types, type parameters) are recorded with an empty type. The row is needed so the walk stops there.
; Without the row, a method of that name would be looked up in embedded types (when M in s.M() is a function-typed field), and the rest of the path through the field would be read from embedded types.
; Predeclared type names (string, int, error) are not read, for the same reason as return types: half of all fields use those names.
((type_declaration (type_spec type: (struct_type (field_declaration_list (field_declaration name: (field_identifier) @field))))) @_in (#has-parent? @_in "source_file"))
((type_declaration (type_spec type: (struct_type (field_declaration_list (field_declaration name: (field_identifier) @field type: [
    (type_identifier) @type
    (qualified_type) @type
    (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type)
    (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
  ]))))) @_in
  (#match? @type "^\\w+(\\.\\w+)?$")
  (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr") (#has-parent? @_in "source_file"))
; A field written as a container has the container text as its type. For elements taken through the field (s.fs[i].m(), range s.fs), the walk goes from that text to the element type.
((type_declaration (type_spec type: (struct_type (field_declaration_list (field_declaration name: (field_identifier) @field type: [(slice_type) (array_type) (map_type) (channel_type)] @type.held))))) @_in (#has-parent? @_in "source_file"))
; The value of calling a field written with a function type (f func() *T) as s.f() has the type of that function type's written result, or is its list of results (@field.call). It is recorded on a row named after the field plus (), and the walk goes from s's type to that row.
; A type cannot have a field and a method with the same name, so when a walk standing on that type calls that name, it called this field.
; Only fields written directly in named structs. Structs declared inside functions have no field-holding node (@members) and are not recorded. Fields of named function types (f F) are not read.
((type_spec type: (struct_type (field_declaration_list (field_declaration name: (field_identifier) @field.call type: (function_type result: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (parameter_list . (parameter_declaration type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))]) @_one .)
  ])))))
  (#match? @type "^\\w+(\\.\\w+)?$") (#not-match? @_one "^\\w+\\s*,")
  (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))

; Embedded types (struct { T }, struct { *p.T }, struct { T[K] }). It is a field called by the type's last name (s.T.m()) and also an ancestor (@extends.nested). The grammar puts a leading * outside the type.
; The node recording the ancestor is the definition node. Ungrouped and grouped declarations are written separately.
; Every embedded type is recorded, however many. Go picks the one method at the shallowest depth and picks none if two sit at that depth (`shallowest` in `query.rs`).
; Embedded predeclared names (error) and types from outside the repository (sync.Mutex) are recorded too. Whether that type has a method of that name is unknown, so methods no shallower than it are not picked.
((type_declaration (type_spec type: (struct_type (field_declaration_list (field_declaration !name type: [
    (type_identifier) @field @type
    (qualified_type name: (type_identifier) @field) @type
    (generic_type type: [(type_identifier) @field @type (qualified_type name: (type_identifier) @field) @type])
  ]))))) @extends.nested @_in
  (#not-match? @extends.nested "^type\\s*\\(") (#match? @type "^\\w+(\\.\\w+)?$") (#has-parent? @_in "source_file"))
((type_declaration "(" (type_spec type: (struct_type (field_declaration_list (field_declaration !name type: [
    (type_identifier) @field @type
    (qualified_type name: (type_identifier) @field) @type
    (generic_type type: [(type_identifier) @field @type (qualified_type name: (type_identifier) @field) @type])
  ])))) @extends.nested) @_in
  (#match? @type "^\\w+(\\.\\w+)?$") (#has-parent? @_in "source_file"))
; A named container type (type Ts []*T) has that container as its ancestor. Elements taken from its values climb to the ancestor and go to the element type. Methods declared on that type stay that type's own.
; A named function type (type F func() *T) works the same way. The value of calling its values (n().m()) climbs to the ancestor and goes to the written result type. Calling the type name (F(x)) is a conversion and stays F.
; Types taking type parameters are not recorded. The grammar reads F[T] as taking an element, so recording them would read type-argument positions (p.F[int].m()) as elements.
; Aliases (type A = []T) and named types renaming a named container (type U Ts) are not read.
((type_declaration (type_spec !type_parameters type: [(slice_type) (array_type) (map_type) (channel_type) (function_type)] @type.held)) @extends @_in (#not-match? @extends "^type\\s*\\(") (#has-parent? @_in "source_file"))
((type_declaration "(" (type_spec !type_parameters type: [(slice_type) (array_type) (map_type) (channel_type) (function_type)] @type.held) @extends) @_in (#has-parent? @_in "source_file"))
; A named type that is neither struct nor interface (type X Y, type X p.Y, type X (Y)) and an alias (type X = Y) carry Y's fields and Y's embedded types as they are.
; Those are not read, so it is recorded as an ancestor whose name cannot be read (@extends without @type). The walk does not climb that row, and depth-based picking assumes the type has unknown members.
; Shapes that can only have methods (pointers, slices, arrays, maps, channels, function types) are not recorded. Predeclared names (type X int) are recorded, since a package can redeclare them.
((type_declaration (type_spec type: (_) @_of)) @extends @_in (#not-match? @extends "^type\\s*\\(") (#not-match? @_of "^((struct|interface|func|map|chan)\\b|[*\\[<])") (#has-parent? @_in "source_file"))
((type_declaration "(" (type_spec type: (_) @_of) @extends) @_in (#not-match? @_of "^((struct|interface|func|map|chan)\\b|[*\\[<])") (#has-parent? @_in "source_file"))
((type_declaration (type_alias)) @extends @_in (#not-match? @extends "^type\\s*\\(") (#has-parent? @_in "source_file"))
((type_declaration "(" (type_alias) @extends) @_in (#has-parent? @_in "source_file"))
; If an alias points at a single name (type X = Y, = *Y, = (Y), = p.Y, = Y[K]), X is the same type as that type (@extends.same). Members called on X's values are looked up in that type,
; and if Y is a type of the same package, methods written on X (func (X) M()) are Y's methods. Values of a name given to a pointer (= *Y) also call Y's methods.
; Aliases taking type parameters and other shapes (= struct{}, = []Y, = func()) remain unreadable ancestors as above. Methods cannot be written on aliases that take type parameters.
((type_declaration (type_alias !type_parameters type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (parenthesized_type [(type_identifier) @type (pointer_type (type_identifier) @type)])
  ])) @extends.same @_in (#not-match? @extends.same "^type\\s*\\(") (#match? @type "^\\w+(\\.\\w+)?$") (#has-parent? @_in "source_file"))
((type_declaration "(" (type_alias !type_parameters type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (parenthesized_type [(type_identifier) @type (pointer_type (type_identifier) @type)])
  ]) @extends.same) @_in (#match? @type "^\\w+(\\.\\w+)?$") (#has-parent? @_in "source_file"))
; Interfaces embedded in an interface are ancestors too. Type unions (A | B) and ~T pass on no methods.
; Embedded predeclared names (error) are recorded too. Otherwise depth-based picking would not know error's methods and would pick a same-named method deeper down.
((type_declaration (type_spec type: (interface_type (type_elem . [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)] .)))) @extends @_in
  (#not-match? @extends "^type\\s*\\(") (#match? @type "^\\w+(\\.\\w+)?$") (#has-parent? @_in "source_file"))
((type_declaration "(" (type_spec type: (interface_type (type_elem . [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)] .))) @extends) @_in
  (#match? @type "^\\w+(\\.\\w+)?$") (#has-parent? @_in "source_file"))

; Call sites. Only when the called expression, with parentheses and type arguments stripped, is a single name or a selector expression.
; Function literals called in place, element calls (fs[0]()), calls of a call's result, and conversions to unnamed types ([]byte(s)) match no rule.
; The key's line is the line where the last name is written. If the selector's operand is a single name, that name is recorded.
; Calls by single name and by selector are also recorded as value-producing calls (@chain.call). A variable holding that value, or a call directly on it (f().m(), x.m().n()), follows this call's return type.
; If the selector's operand is a call, that call is recorded as the operand. Parenthesized calls ((f()).m()) and calls through a dereference ((*f()).m()) are not read.
;
; A call with one bracket pair, X[i](...), cannot be told apart by grammar alone as a call with type arguments or a call of an element. The grammar reads it three ways, depending on i's shape and the argument count.
; - If i is a name from another package (a.b), it is a type only when b starts with an uppercase letter: only exported names are visible from other packages. cgo types such as C.int are the exception.
;   Otherwise it is a value (c.index), so it is a call of an element. The @_types condition excludes it.
; - If i is a single name it is taken as a type argument. In six repositories that was right in 116 places and an element in 6.
;   Even when it calls an element, if X is a parameter or local variable the scope rules drop it. It stays as a site only when X is a package-level variable.
; - If X is a selector (a.f), it takes type arguments only when a is a package and f starts with an uppercase letter. Only package-level functions and types take type arguments; methods and fields do not.
;   Anything else (t.cleanups[i]()) is a call of an element.

; A single name (f(), new(T)). The grammar also reads the conversion T(x) as a call. Calls with type arguments (f[K, V](), f[pkg.T]()) are here too.
(call_expression function: (identifier) @name @chain.name @hop.of !type_arguments) @reference.call @chain.call @hop.called
((call_expression function: (identifier) @name @chain.name type_arguments: (_) @_types) @reference.call @chain.call
  (#not-match? @_types "^\\[\\s*(\\w\\w+|[^C\\W])\\s*\\.\\s*[^\\p{Lu}\\W]\\w*\\s*\\]$"))
; Selectors (a.f(), pkg.F(), pkg.T(x), a.f[K, V]()). If the operand is a selector (s.f.m()) it is a call through fields, stepping through one field at a time from the first name (@hop).
(selector_expression operand: (_) @hop.of field: (field_identifier) @hop.key) @hop
(selector_expression operand: (identifier) @base.name)
(call_expression function: (selector_expression operand: [(identifier) @receiver @base.name (call_expression) @receiver (selector_expression) @receiver]? field: (field_identifier) @name @chain.name) !type_arguments) @reference.call @chain.call
((call_expression function: (selector_expression operand: [(identifier) @receiver @base.name (call_expression) @receiver (selector_expression) @receiver]? field: (field_identifier) @name @chain.name) type_arguments: (_) @_types) @reference.call @chain.call
  (#not-match? @_types "^\\[\\s*(\\w\\w+|[^C\\W])\\s*\\.\\s*[^\\p{Lu}\\W]\\w*\\s*\\]$"))
; For a call directly on a type assertion (x.(T).m(), x.(*p.T).m(), x.(T).f.m()) the operand is a value of the asserted type. Shapes read and names shadowed are the same as for a type assertion received with :=.
; The rules above already record the call; this one only adds its operand. If both match the same site, the one that read the operand wins.
(call_expression function: (selector_expression operand: (type_assertion_expression) @receiver field: (field_identifier) @name)) @reference.call
((selector_expression operand: (type_assertion_expression type: [
  (type_identifier) @base.type
  (qualified_type) @base.type
  (generic_type type: [(type_identifier) (qualified_type)] @base.type)
  (pointer_type [(type_identifier) (qualified_type)] @base.type)
  (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @base.type))
]) @base.at) (#match? @base.type "^\\w+(\\.\\w+)?$"))
; For a call directly on a literal (T{}.m(), (T{}).m(), (&T{}).m()) the operand is a value of the literal's written type. Shapes read and names shadowed are the same as for a literal held with :=.
; Slice, array, map and unnamed-struct literals are not read.
(call_expression function: (selector_expression operand: [
  (composite_literal)
  (parenthesized_expression . (composite_literal) .)
  (parenthesized_expression . (unary_expression operator: "&" operand: (composite_literal)) .)
] @receiver field: (field_identifier) @name)) @reference.call
((selector_expression operand: [
  (composite_literal type: [(type_identifier) @base.new (qualified_type) @base.new (generic_type type: [(type_identifier) (qualified_type)] @base.new)])
  (parenthesized_expression . (composite_literal type: [(type_identifier) @base.new (qualified_type) @base.new (generic_type type: [(type_identifier) (qualified_type)] @base.new)]) .)
  (parenthesized_expression . (unary_expression operator: "&" operand: (composite_literal type: [(type_identifier) @base.new (qualified_type) @base.new (generic_type type: [(type_identifier) (qualified_type)] @base.new)])) .)
] @base.at) (#match? @base.new "^\\w+(\\.\\w+)?$"))
; Parenthesized forms ((f)(x), (a.f)(x)). For a single name, the parenthesized node must be recorded as the call so it reads as a bare-name call. Only one level of parentheses is read.
(call_expression function: (parenthesized_expression (identifier) @name) @reference.call)
(call_expression function: (parenthesized_expression (selector_expression field: (field_identifier) @name))) @reference.call
; Calls with one type argument and no arguments, or with two or more arguments (f[T](), a.f[T](x, y), f[*T]()), are read by the grammar as element expressions.
(call_expression function: (index_expression operand: (identifier) @name index: [(identifier) (unary_expression operator: "*")]) @reference.call)
((call_expression function: (index_expression operand: (selector_expression operand: (identifier) @receiver @base.name field: (field_identifier) @name) index: [(identifier) (unary_expression operator: "*")])) @reference.call
  (#match? @name "^\\p{Lu}"))
; Calls with type arguments and one argument (f[T](x), a.f[T](x)) and conversions to a type with type arguments (Vec[int](x)) are read by the grammar as conversions.
((type_conversion_expression type: (generic_type type: (type_identifier) @name type_arguments: (_) @_types) @reference.call)
  (#not-match? @_types "^\\[\\s*(\\w\\w+|[^C\\W])\\s*\\.\\s*[^\\p{Lu}\\W]\\w*\\s*\\]$"))
((type_conversion_expression type: (generic_type type: (qualified_type package: (package_identifier) @receiver @base.name name: (type_identifier) @name) type_arguments: (_) @_types)) @reference.call
  (#match? @name "^\\p{Lu}") (#not-match? @_types "^\\[\\s*(\\w\\w+|[^C\\W])\\s*\\.\\s*[^\\p{Lu}\\W]\\w*\\s*\\]$"))
; Calls with type arguments also produce values (@chain.call): the two shapes above that the grammar reads as element expressions or conversions. A variable holding that value (x := f[T](a)) and a call directly on it (f[T](a).m()) follow the return type of the definition the name links to.
; If the name is not a function (an element call fs[i](), a conversion Vec[int](x)), the linked definition has no return type and nothing is followed. Shapes not recorded as calls above find no value-producing call.
(call_expression function: (index_expression operand: [(identifier) @chain.name (selector_expression field: (field_identifier) @chain.name)])) @chain.call
(type_conversion_expression type: (generic_type type: [(type_identifier) @chain.name (qualified_type name: (type_identifier) @chain.name)])) @chain.call
(short_var_declaration left: (expression_list . (identifier) @valued) right: (expression_list . (type_conversion_expression type: (generic_type)) @value .))
((short_var_declaration left: (expression_list (identifier) @valued.nth) @_left right: (expression_list . (type_conversion_expression type: (generic_type)) @value .)) (#match? @_left ","))
((var_declaration (var_spec . name: (identifier) @valued !type value: (expression_list . (type_conversion_expression type: (generic_type)) @value .))) @_in (#has-parent? @_in "statement_list"))
((var_spec name: (identifier) @valued.nth !type value: (expression_list . (type_conversion_expression type: (generic_type)) @value .)) @_spec (#match? @_spec "^\\w+\\s*,"))
(call_expression function: (selector_expression operand: (type_conversion_expression type: (generic_type)) @receiver field: (field_identifier) @name)) @reference.call
; Grammar 0.25.0 does not know Go 1.26's new(expression). It reads new(T(1)) as calling the value new(T) returns, new(a.f()) as an error after new(a.f),
; and new(T(x)) as the type (x) after an error node T. In those three shapes the inner call's name is read. Valid Go has none of these shapes.
; Delete this once the grammar reads new(expression); the rules above will then read the inner call.
((call_expression function: (call_expression function: (identifier) @_new arguments: (argument_list . (type_identifier) @name .) @reference.call)) (#eq? @_new "new"))
((call_expression function: (call_expression function: (identifier) @_new arguments: (argument_list . (qualified_type package: (package_identifier) @receiver @base.name name: (type_identifier) @name) .)) @reference.call) (#eq? @_new "new"))
((call_expression function: (identifier) @_new arguments: (argument_list . (type_identifier) @name . (ERROR)) @reference.call) (#eq? @_new "new"))
((call_expression function: (identifier) @_new arguments: (argument_list . (qualified_type package: (package_identifier) @receiver @base.name name: (type_identifier) @name) . (ERROR))) @reference.call (#eq? @_new "new"))
((call_expression function: (identifier) @_new arguments: (argument_list . (ERROR . (identifier) @name .) @reference.call . (parenthesized_type) .)) (#eq? @_new "new"))

; Import statements: the path and, when written, the name (alias, dot, underscore).
(import_spec
  name: [(package_identifier) (dot) (blank_identifier)]? @import.alias
  path: [(interpreted_string_literal (interpreted_string_literal_content) @import.module) (raw_string_literal (raw_string_literal_content) @import.module)])
