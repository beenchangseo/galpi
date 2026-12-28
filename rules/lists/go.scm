; As in javascript.scm. @unnamed: a parameter written as its type alone. Go has all of a list so, or none.
(call_expression function: (identifier) @name arguments: (argument_list) @passed)
(call_expression function: (selector_expression operand: (_) @of field: (field_identifier) @name) arguments: (argument_list) @passed)
(argument_list (variadic_argument) @spread)

(function_declaration name: (identifier) @name parameters: (parameter_list) @taken)
(method_declaration name: (field_identifier) @name parameters: (parameter_list) @taken)
(method_elem name: (field_identifier) @name parameters: (parameter_list) @taken)
(parameter_list (variadic_parameter_declaration) @rest)
(parameter_list (parameter_declaration !name) @unnamed)
(parameter_list (variadic_parameter_declaration !name) @unnamed)
