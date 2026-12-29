; Uses that are not calls (javascript.scm in this folder says how these files work).
; Other files of the package and dot imports define names without an import that names them.
(source_file) @use.open
(identifier) @use.value
(type_identifier) @use.type
(selector_expression operand: (identifier) @use.of field: (field_identifier) @use.value)
(qualified_type package: (package_identifier) @use.of name: (type_identifier) @use.type)

(assignment_statement left: (expression_list (identifier) @use.write))
(assignment_statement left: (expression_list (selector_expression operand: (identifier) @use.of field: (field_identifier) @use.write)))
(inc_statement (identifier) @use.write)
(dec_statement (identifier) @use.write)

; The key of a composite literal is a field's name unless the literal is written as a map, slice or array.
(keyed_element key: (literal_element (identifier) @use.not))
(composite_literal type: [(map_type) (slice_type) (array_type) (implicit_length_array_type)] body: (literal_value (keyed_element key: (literal_element (identifier) @use.value))))

; The literals inside one whose elements are maps are maps, though they do not say so.
(composite_literal type: (map_type value: (map_type)) body: (literal_value (keyed_element value: (literal_element (literal_value (keyed_element key: (literal_element (identifier) @use.value)))))))
(composite_literal type: (slice_type element: (map_type)) body: (literal_value (literal_element (literal_value (keyed_element key: (literal_element (identifier) @use.value))))))

; A value made field by field.
(composite_literal type: [(type_identifier) @use.new (generic_type type: (type_identifier) @use.new)])
(composite_literal type: [(qualified_type package: (package_identifier) @use.of name: (type_identifier) @use.new) (generic_type type: (qualified_type package: (package_identifier) @use.of name: (type_identifier) @use.new))])

; A type embedded in a struct or an interface. The last rules say in which.
(field_declaration !name type: [(type_identifier) @use.extends (generic_type type: (type_identifier) @use.extends)])
(field_declaration !name type: [(qualified_type package: (package_identifier) @use.of name: (type_identifier) @use.extends) (generic_type type: (qualified_type package: (package_identifier) @use.of name: (type_identifier) @use.extends))])
(interface_type (type_elem . [(type_identifier) @use.extends (generic_type type: (type_identifier) @use.extends)]))
(interface_type (type_elem . [(qualified_type package: (package_identifier) @use.of name: (type_identifier) @use.extends) (generic_type type: (qualified_type package: (package_identifier) @use.of name: (type_identifier) @use.extends))]))

(type_spec name: (_) @use.by type: (struct_type (field_declaration_list (field_declaration !name type: [
  (type_identifier) @use.extends
  (generic_type type: (type_identifier) @use.extends)
  (qualified_type package: (package_identifier) @use.of name: (type_identifier) @use.extends)
  (generic_type type: (qualified_type package: (package_identifier) @use.of name: (type_identifier) @use.extends))
]))))
(type_spec name: (_) @use.by type: (interface_type (type_elem . [
  (type_identifier) @use.extends
  (generic_type type: (type_identifier) @use.extends)
  (qualified_type package: (package_identifier) @use.of name: (type_identifier) @use.extends)
  (generic_type type: (qualified_type package: (package_identifier) @use.of name: (type_identifier) @use.extends))
])))

; Predeclared names. A package that declares one of them loses its uses.
((identifier) @use.not (#any-of? @use.not "_" "append" "cap" "clear" "close" "complex" "copy" "delete" "imag" "len" "make" "max" "min" "new" "panic" "print" "println" "real" "recover"))
((type_identifier) @use.not (#any-of? @use.not "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))
