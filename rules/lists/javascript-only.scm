; @untyped: a list whose parameters have no types.
(formal_parameters) @untyped
(formal_parameters (rest_pattern) @rest)
(formal_parameters (assignment_pattern) @optional)
(field_definition property: (_) @name value: [(arrow_function parameters: (formal_parameters) @taken) (function_expression parameters: (formal_parameters) @taken)])
