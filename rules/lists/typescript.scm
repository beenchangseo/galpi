(function_signature name: (identifier) @name parameters: (formal_parameters) @taken)
(method_signature name: (_) @name parameters: (formal_parameters) @taken)
(abstract_method_signature name: (_) @name parameters: (formal_parameters) @taken)
(public_field_definition name: (_) @name value: [(arrow_function parameters: (formal_parameters) @taken) (function_expression parameters: (formal_parameters) @taken)])
(property_signature name: (_) @name type: (type_annotation (function_type parameters: (formal_parameters) @taken)))
(formal_parameters (required_parameter pattern: (this)) @self)
(formal_parameters (required_parameter pattern: (rest_pattern)) @rest)
(formal_parameters (required_parameter value: (_)) @optional)
(formal_parameters (optional_parameter) @optional)

[(interface_body) (object_type)] @scope
