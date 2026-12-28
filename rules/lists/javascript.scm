; Lists of parameters and arguments, for changing them (src/change.rs).
; @name: the name called or defined. @passed: the arguments of a call. @taken: the parameters of a definition.
; @self: a parameter that is what the method is called on. @rest: a parameter that stays last. @optional: a parameter a call may leave out. @spread: an argument that stands for any number of them. @scope: what holds definitions: those of one name in one scope are overloads of one function.
(call_expression function: (identifier) @name arguments: (arguments) @passed)
(call_expression function: (member_expression property: [(property_identifier) (private_property_identifier)] @name) arguments: (arguments) @passed)
(arguments (spread_element) @spread)

(function_declaration name: (identifier) @name parameters: (formal_parameters) @taken)
(generator_function_declaration name: (identifier) @name parameters: (formal_parameters) @taken)
(function_expression name: (identifier) @name parameters: (formal_parameters) @taken)
(method_definition name: (_) @name parameters: (formal_parameters) @taken)
(variable_declarator name: (identifier) @name value: [(arrow_function parameters: (formal_parameters) @taken) (function_expression parameters: (formal_parameters) @taken)])
(pair key: (_) @name value: [(arrow_function parameters: (formal_parameters) @taken) (function_expression parameters: (formal_parameters) @taken)])
(assignment_expression left: (member_expression property: (property_identifier) @name) right: [(arrow_function parameters: (formal_parameters) @taken) (function_expression parameters: (formal_parameters) @taken)])

[(program) (statement_block) (class_body)] @scope
