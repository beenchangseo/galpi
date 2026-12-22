; Rules that read Go package names, definitions, scopes, call sites and import statements. The rules shipped with the grammar library are not used.
; The contract for counting call sites is at the top of measure/truth-go/main.go. These rules record the same sites with the same keys as that contract.
; Of the contract's sites, calls of values held in parameters or local variables are filtered out by the scope rules and not kept by the engine.
; Types are not read here: `src/go_read.rs` writes down what a call is made on, and `src/go_types.rs` finds the method.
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

; Call sites. Only when the called expression, with parentheses and type arguments stripped, is a single name or a selector expression.
; Function literals called in place, element calls (fs[0]()), calls of a call's result, and conversions to unnamed types ([]byte(s)) match no rule.
; The key's line is the line where the last name is written. If the selector's operand is a single name, that name is recorded.
;
; A call with one bracket pair, X[i](...), cannot be told apart by grammar alone as a call with type arguments or a call of an element. The grammar reads it three ways, depending on i's shape and the argument count.
; - If i is a name from another package (a.b), it is a type only when b starts with an uppercase letter: only exported names are visible from other packages. cgo types such as C.int are the exception.
;   Otherwise it is a value (c.index), so it is a call of an element. The @_types condition excludes it.
; - If i is a single name it is taken as a type argument. In six repositories that was right in 116 places and an element in 6.
;   Even when it calls an element, if X is a parameter or local variable the scope rules drop it. It stays as a site only when X is a package-level variable.
; - If X is a selector (a.f), it takes type arguments only when a is a package and f starts with an uppercase letter. Only package-level functions and types take type arguments; methods and fields do not.
;   Anything else (t.cleanups[i]()) is a call of an element.

; A single name (f(), new(T)). The grammar also reads the conversion T(x) as a call. Calls with type arguments (f[K, V](), f[pkg.T]()) are here too.
(call_expression function: (identifier) @name !type_arguments) @reference.call
((call_expression function: (identifier) @name type_arguments: (_) @_types) @reference.call
  (#not-match? @_types "^\\[\\s*(\\w\\w+|[^C\\W])\\s*\\.\\s*[^\\p{Lu}\\W]\\w*\\s*\\]$"))
; Selectors (a.f(), pkg.F(), pkg.T(x), a.f[K, V]()).
(call_expression function: (selector_expression operand: (identifier)? @receiver @base.name field: (field_identifier) @name) !type_arguments) @reference.call
((call_expression function: (selector_expression operand: (identifier)? @receiver @base.name field: (field_identifier) @name) type_arguments: (_) @_types) @reference.call
  (#not-match? @_types "^\\[\\s*(\\w\\w+|[^C\\W])\\s*\\.\\s*[^\\p{Lu}\\W]\\w*\\s*\\]$"))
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
