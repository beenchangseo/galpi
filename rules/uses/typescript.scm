; Uses only TypeScript has. A name captured by @use.type is looked up among types; `typeof x` names a value inside a type.
(type_identifier) @use.type
(nested_type_identifier module: (identifier) @use.of @use.typeof name: (type_identifier) @use.type)
(type_query (identifier) @use.typeof)
(type_query (member_expression object: (identifier) @use.of @use.typeof property: (property_identifier) @use.typeof))

(extends_clause value: (identifier) @use.extends)
(extends_clause value: (member_expression object: (identifier) @use.of property: (property_identifier) @use.extends))
(extends_type_clause type: [(type_identifier) @use.extends (generic_type name: (type_identifier) @use.extends)])
(extends_type_clause type: [
  (nested_type_identifier module: (identifier) @use.of name: (type_identifier) @use.extends)
  (generic_type name: (nested_type_identifier module: (identifier) @use.of name: (type_identifier) @use.extends))
])
(implements_clause [(type_identifier) @use.implements (generic_type name: (type_identifier) @use.implements)])
(implements_clause [
  (nested_type_identifier module: (identifier) @use.of name: (type_identifier) @use.implements)
  (generic_type name: (nested_type_identifier module: (identifier) @use.of name: (type_identifier) @use.implements))
])

; The same with the type that has them. The body of a class stands for one without a name.
(class (class_heritage (extends_clause value: [(identifier) @use.extends (member_expression object: (identifier) @use.of property: (property_identifier) @use.extends)])) body: (_) @use.by)
(class (class_heritage (implements_clause [
  (type_identifier) @use.implements
  (generic_type name: (type_identifier) @use.implements)
  (nested_type_identifier module: (identifier) @use.of name: (type_identifier) @use.implements)
  (generic_type name: (nested_type_identifier module: (identifier) @use.of name: (type_identifier) @use.implements))
])) body: (_) @use.by)
[
  (class_declaration name: (_) @use.by (class_heritage (extends_clause value: [(identifier) @use.extends (member_expression object: (identifier) @use.of property: (property_identifier) @use.extends)])))
  (abstract_class_declaration name: (_) @use.by (class_heritage (extends_clause value: [(identifier) @use.extends (member_expression object: (identifier) @use.of property: (property_identifier) @use.extends)])))
  (variable_declarator name: (_) @use.by value: (class (class_heritage (extends_clause value: [(identifier) @use.extends (member_expression object: (identifier) @use.of property: (property_identifier) @use.extends)]))))
  (export_statement "default" @use.by value: (class (class_heritage (extends_clause value: [(identifier) @use.extends (member_expression object: (identifier) @use.of property: (property_identifier) @use.extends)]))))
]
(interface_declaration name: (_) @use.by (extends_type_clause type: [
  (type_identifier) @use.extends
  (generic_type name: (type_identifier) @use.extends)
  (nested_type_identifier module: (identifier) @use.of name: (type_identifier) @use.extends)
  (generic_type name: (nested_type_identifier module: (identifier) @use.of name: (type_identifier) @use.extends))
]))
[
  (class_declaration name: (_) @use.by (class_heritage (implements_clause [
    (type_identifier) @use.implements
    (generic_type name: (type_identifier) @use.implements)
    (nested_type_identifier module: (identifier) @use.of name: (type_identifier) @use.implements)
    (generic_type name: (nested_type_identifier module: (identifier) @use.of name: (type_identifier) @use.implements))
  ])))
  (abstract_class_declaration name: (_) @use.by (class_heritage (implements_clause [
    (type_identifier) @use.implements
    (generic_type name: (type_identifier) @use.implements)
    (nested_type_identifier module: (identifier) @use.of name: (type_identifier) @use.implements)
    (generic_type name: (nested_type_identifier module: (identifier) @use.of name: (type_identifier) @use.implements))
  ])))
  (variable_declarator name: (_) @use.by value: (class (class_heritage (implements_clause [
    (type_identifier) @use.implements
    (generic_type name: (type_identifier) @use.implements)
    (nested_type_identifier module: (identifier) @use.of name: (type_identifier) @use.implements)
    (generic_type name: (nested_type_identifier module: (identifier) @use.of name: (type_identifier) @use.implements))
  ]))))
]

; The grammar reads tag<T>`..` as two comparisons.
(binary_expression left: (binary_expression right: (identifier) @use.type) right: (template_string))

(type_parameter name: (type_identifier) @use.not)
(mapped_type_clause name: (type_identifier) @use.not)
(infer_type (type_identifier) @use.not)
(index_signature name: (identifier) @use.not)
(type_predicate name: (identifier) @use.not)
(import_alias . (identifier) @use.not)
(import_require_clause (identifier) @use.import)
