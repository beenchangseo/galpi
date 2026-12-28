; Fields: where one is declared, and where it is read, written and called (`properties.rs`).
; @declared is the name of a field and @holder the name of the type that writes it, in one pattern. A use is @read, @write or @call: of several on one name the first of write, call, read counts.
; A use named @maybe.read, @maybe.write or @maybe.call counts only where the reader says what it is a member of: for names that are written without what holds them.
; What a use is a field of comes from the reader (`go_read.rs`), not from here.
(type_spec name: (type_identifier) @holder type: (struct_type (field_declaration_list (field_declaration name: (field_identifier) @declared))))
; @written is where a struct starts: one without a name is known by it.
(struct_type (field_declaration_list (field_declaration name: (field_identifier) @declared))) @written

; An embedded type is a field of its own name.
(type_spec name: (type_identifier) @holder type: (struct_type (field_declaration_list (field_declaration !name type: [(type_identifier) @declared (qualified_type name: (type_identifier) @declared) (generic_type type: [(type_identifier) @declared (qualified_type name: (type_identifier) @declared)])]))))

(selector_expression field: (field_identifier) @read)
; `x.f[x.g](y)` is read as a conversion to a type with a type argument: the reader says whether `x` is a package.
(qualified_type name: (type_identifier) @read)
(call_expression function: (selector_expression field: (field_identifier) @call))
(assignment_statement left: (expression_list (selector_expression field: (field_identifier) @write)))
(inc_statement (selector_expression field: (field_identifier) @write))
(dec_statement (selector_expression field: (field_identifier) @write))

; The key of a composite literal. Whether the literal is a struct is the reader's to say.
(keyed_element key: (literal_element (identifier) @write))
