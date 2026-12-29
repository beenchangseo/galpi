; As in javascript.scm. @text: a string with code in it, where before Python 3.12 its own quotes cannot be written. @class: a first parameter that no call passes. @named: an argument given by name, which none given by place may follow. @apart: no parameter. @of: what a method is called on.
(call function: (identifier) @name arguments: (argument_list) @passed)
(call function: (attribute object: (_) @of attribute: (identifier) @name) arguments: (argument_list) @passed)
(argument_list [(keyword_argument) (dictionary_splat)] @named)
(argument_list (list_splat) @spread)

(function_definition name: (identifier) @name parameters: (parameters) @taken)
((parameters . (identifier) @self) (#any-of? @self "self" "_self"))
((parameters . (typed_parameter (identifier) @_name) @self) (#any-of? @_name "self" "_self"))
((parameters . (identifier) @class) (#any-of? @class "cls" "_cls" "mcs" "mcls" "metacls"))
((parameters . (typed_parameter (identifier) @_name) @class) (#any-of? @_name "cls" "_cls" "mcs" "mcls" "metacls"))
(parameters [(list_splat_pattern) (dictionary_splat_pattern) (keyword_separator)] @rest)
(parameters (typed_parameter [(list_splat_pattern) (dictionary_splat_pattern)]) @rest)
(parameters [(default_parameter) (typed_default_parameter)] @optional)
(parameters (positional_separator) @apart)

(string (interpolation)) @text

[(module) (block)] @scope
