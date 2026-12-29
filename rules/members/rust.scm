; Fields of structs, of enum variants written with braces and of unions: where one is declared, and where it is read, written and called (`properties.rs`).
; @declared is the name of a field and @holder the name of the struct, union or variant that writes it, in one pattern. A use is @read, @write or @call: of several on one name the first of write, call, read counts.
; What a use is a field of comes from the reader (`rust_read.rs`), which also says that the name of a method call (`x.name()`) is no field. Fields without a name (`x.0`) are not read.
; The file is read with its macros opened (`rust::open_macros`), so `assert_eq!(x.name, 1)` reads the field too.
(struct_item name: (type_identifier) @holder body: (field_declaration_list (field_declaration name: (field_identifier) @declared)))
(union_item name: (type_identifier) @holder body: (field_declaration_list (field_declaration name: (field_identifier) @declared)))
(enum_variant name: (identifier) @holder body: (field_declaration_list (field_declaration name: (field_identifier) @declared)))

(field_expression field: (field_identifier) @read)
(assignment_expression left: (field_expression field: (field_identifier) @write))
(compound_assignment_expr left: (field_expression field: (field_identifier) @write))
; A field that holds a function is called with parentheses around it.
(call_expression function: (parenthesized_expression (field_expression field: (field_identifier) @call)))

; A struct expression writes its fields, `S { name }` too. `..base` names none.
(field_initializer field: (field_identifier) @write)
(shorthand_field_initializer (identifier) @write)
; A pattern reads them.
(field_pattern name: [(field_identifier) (shorthand_field_identifier)] @read)
