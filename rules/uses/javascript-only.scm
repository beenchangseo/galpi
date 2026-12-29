; An ancestor in the JavaScript grammar (typescript.scm has TypeScript's).
(class_heritage (identifier) @use.extends)
(class_heritage (member_expression object: (identifier) @use.of property: (property_identifier) @use.extends))
(class (class_heritage [(identifier) @use.extends (member_expression object: (identifier) @use.of property: (property_identifier) @use.extends)]) body: (_) @use.by)
[
  (class_declaration name: (_) @use.by (class_heritage [(identifier) @use.extends (member_expression object: (identifier) @use.of property: (property_identifier) @use.extends)]))
  (variable_declarator name: (_) @use.by value: (class (class_heritage [(identifier) @use.extends (member_expression object: (identifier) @use.of property: (property_identifier) @use.extends)])))
  (export_statement "default" @use.by value: (class (class_heritage [(identifier) @use.extends (member_expression object: (identifier) @use.of property: (property_identifier) @use.extends)])))
]
