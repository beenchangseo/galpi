; Uses that are not calls (javascript.scm in this folder says how these files work).
(identifier) @use.value
; An attribute is a member, not a name of a scope. In m.X with m an imported module it is X of that module.
(attribute attribute: (identifier) @use.not)
(attribute object: [(identifier) (attribute)] @use.of attribute: (identifier) @use.value)
(keyword_argument name: (identifier) @use.not)
(keyword_pattern (identifier) @use.not)
(global_statement (identifier) @use.not)
(nonlocal_statement (identifier) @use.not)
(dotted_name (identifier) @use.not)
(dotted_name . (identifier) @use.value)
; A type parameter is a new name (`class A[T]`, `def f[T: Base]`).
([(class_definition type_parameters: (type_parameter (type (identifier) @use.not))) (function_definition type_parameters: (type_parameter (type (identifier) @use.not)))])
([(class_definition type_parameters: (type_parameter (type (constrained_type . (type (identifier) @use.not))))) (function_definition type_parameters: (type_parameter (type (constrained_type . (type (identifier) @use.not)))))])

(assignment left: (identifier) @use.write)
(augmented_assignment left: (identifier) @use.write)
(assignment left: (attribute object: [(identifier) (attribute)] @use.of attribute: (identifier) @use.write))

(class_definition name: (_) @use.by superclasses: (argument_list [(identifier) @use.extends (subscript value: (identifier) @use.extends)]))
(class_definition name: (_) @use.by superclasses: (argument_list [
  (attribute object: [(identifier) (attribute)] @use.of attribute: (identifier) @use.extends)
  (subscript value: (attribute object: [(identifier) (attribute)] @use.of attribute: (identifier) @use.extends))
]))

; Every name inside a written type is a use as a type, and so are the names a quoted type holds. The strings of Literal and Annotated are values.
(type) @use.types
(type (string (string_content) @use.quoted))
(type (list (string (string_content) @use.quoted)))
((generic_type (identifier) @_values (type_parameter (type (string (string_content) @use.not)))) (#any-of? @_values "Literal" "Annotated"))

(import_from_statement name: (dotted_name (identifier) @use.import))
(import_from_statement name: (aliased_import name: (dotted_name (identifier) @use.not) alias: (identifier) @use.import))
(import_from_statement module_name: (dotted_name (identifier) @use.not))
(relative_import (dotted_name (identifier) @use.not))
(import_statement name: (dotted_name (identifier) @use.not))
(import_statement name: (dotted_name . (identifier) @use.module))
(import_statement name: (aliased_import name: (dotted_name (identifier) @use.not) alias: (identifier) @use.module))
