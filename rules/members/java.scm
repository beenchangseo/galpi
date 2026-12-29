; Fields, record components and enum constants: where one is declared, and where it is read and written (`properties.rs`).
; @declared is the name of one and @holder the name of the type that writes it, in one pattern. @written is where the body of that type starts:
; a name written alone in the body is known by it, and so is a field of a class without a name (`new T() { int n; }`, the body of an enum constant).
; A use is @read or @write: write counts where a name has both. @maybe.read and @maybe.write count only where the reader says what the name is a member of: a name written alone may be a local or a type.
; What a use is a field of comes from the reader (`java.rs`), not from here.
(class_declaration name: (identifier) @holder body: (class_body (field_declaration declarator: (variable_declarator name: (identifier) @declared))))
(interface_declaration name: (identifier) @holder body: (interface_body (constant_declaration declarator: (variable_declarator name: (identifier) @declared))))
(annotation_type_declaration name: (identifier) @holder body: (annotation_type_body (constant_declaration declarator: (variable_declarator name: (identifier) @declared))))
(enum_declaration name: (identifier) @holder body: (enum_body (enum_constant name: (identifier) @declared)))
(enum_declaration name: (identifier) @holder body: (enum_body (enum_body_declarations (field_declaration declarator: (variable_declarator name: (identifier) @declared)))))
(record_declaration name: (identifier) @holder body: (class_body (field_declaration declarator: (variable_declarator name: (identifier) @declared))))
; A record component is a field of the record.
(record_declaration name: (identifier) @holder parameters: (formal_parameters (formal_parameter name: (identifier) @declared)) body: (class_body) @written)
(record_declaration name: (identifier) @holder parameters: (formal_parameters (spread_parameter (variable_declarator name: (identifier) @declared))) body: (class_body) @written)

(class_body (field_declaration declarator: (variable_declarator name: (identifier) @declared))) @written
(interface_body (constant_declaration declarator: (variable_declarator name: (identifier) @declared))) @written
(annotation_type_body (constant_declaration declarator: (variable_declarator name: (identifier) @declared))) @written
(enum_body (enum_constant name: (identifier) @declared)) @written
(enum_body (enum_body_declarations (field_declaration declarator: (variable_declarator name: (identifier) @declared)))) @written

; A private field is its holder's alone: a class that extends the holder does not have it (@private, JLS 8.2).
; One without an access modifier is inherited in the holder's package alone (@package, JLS 6.6.1). An interface's constants are public.
(field_declaration (modifiers "private") declarator: (variable_declarator name: (identifier) @private))
(field_declaration . type: (_) declarator: (variable_declarator name: (identifier) @package))
(field_declaration (modifiers) @_modifiers declarator: (variable_declarator name: (identifier) @package) (#not-match? @_modifiers "(^|[ \t\n])(public|protected|private)([ \t\n]|$)"))

; A declaration that gives a value writes the field.
(field_declaration declarator: (variable_declarator name: (identifier) @write value: (_)))
(constant_declaration declarator: (variable_declarator name: (identifier) @write value: (_)))

(field_access field: (identifier) @read)
(assignment_expression left: (field_access field: (identifier) @write))
(update_expression (field_access field: (identifier) @write))
; A name written alone: a field of a class around, an inherited one, a constant a static import brings, a `case` label.
(identifier) @maybe.read
(assignment_expression left: (identifier) @maybe.write)
(update_expression (identifier) @maybe.write)
