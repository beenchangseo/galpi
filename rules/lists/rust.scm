; As in javascript.scm. @path: a function called by its path, which is given what a method is called on as its first argument.
(call_expression function: (identifier) @name arguments: (arguments) @passed)
(call_expression function: (field_expression field: (field_identifier) @name) arguments: (arguments) @passed)
(call_expression function: (scoped_identifier name: (identifier) @name) @path arguments: (arguments) @passed)
(call_expression function: (generic_function function: (identifier) @name) arguments: (arguments) @passed)
(call_expression function: (generic_function function: (field_expression field: (field_identifier) @name)) arguments: (arguments) @passed)
(call_expression function: (generic_function function: (scoped_identifier name: (identifier) @name) @path) arguments: (arguments) @passed)

(function_item name: (_) @name parameters: (parameters) @taken)
(function_signature_item name: (_) @name parameters: (parameters) @taken)
(parameters (self_parameter) @self)
(parameters (parameter pattern: (self)) @self)
(parameters (variadic_parameter) @rest)
(parameters (attribute_item) @apart)
