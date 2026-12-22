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
; In a class body a name is still the one around until it is assigned: registry = registry().
(class_definition body: (block (expression_statement (assignment left: (identifier) @local.definition) @local.after)))
(class_definition body: (block (decorated_definition definition: (function_definition name: (identifier) @local.declaration)) @local.after))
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
; The grammar reads [*f()] as (*f)().
(call function: (list_splat (identifier) @name) @reference.call)

; Methods. Definitions directly under a class body are members, called both on instances (self.f()) and on the class name (C.f()).
(class_definition body: (block) @members.shared)
(class_definition body: (block (if_statement [(block) @members.through (_ (block) @members.through)])))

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
; What only a type checker imports is not loaded.
(if_statement condition: [(identifier) @_checking (attribute attribute: (identifier) @_checking)] consequence: (block) @import.apart (#eq? @_checking "TYPE_CHECKING"))
