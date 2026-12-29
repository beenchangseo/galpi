; Attributes of classes and instances, and members of enums: where one is declared, and where it is read, written and called (`properties.rs`).
; A class declares an attribute where it writes a type for it: @declared, with the name of the class as @holder. A class that writes no type for it declares it at the first place it names it without one,
; in its body, in `__slots__` or through `self` or `cls` in a method (@declared.weak), unless a class above it declares it with a type: the type rules say which class that is (`python_types.rs`).
; What a use is an attribute of comes from the reader (`python_read.rs`), not from here. A name of a module, a method and a class come out as no attribute there.

; `x: T` and `x: T = v` in the body of a class, also under an `if` there. A bare `Final` or `ClassVar` leaves the type to the value.
((class_definition name: (identifier) @holder body: (block [
   (expression_statement (assignment left: (identifier) @declared type: (type) @_of))
   (if_statement [(block (expression_statement (assignment left: (identifier) @declared type: (type) @_of))) (_ (block (expression_statement (assignment left: (identifier) @declared type: (type) @_of))))])
 ]))
 (#not-match? @_of "^(typing[.])?(Final|ClassVar)$"))
((class_definition name: (identifier) @holder body: (block (expression_statement (assignment left: (identifier) @declared.weak type: (type) @_of))))
 (#match? @_of "^(typing[.])?(Final|ClassVar)$"))
; `x = v` and `x, y = v` in the body of a class: class attributes, members of an enum.
(class_definition name: (identifier) @holder body: (block [
  (expression_statement (assignment left: [(identifier) @declared.weak (pattern_list (identifier) @declared.weak)] !type))
  (expression_statement (assignment right: (assignment left: (identifier) @declared.weak)))
  (if_statement [(block (expression_statement (assignment left: (identifier) @declared.weak !type))) (_ (block (expression_statement (assignment left: (identifier) @declared.weak !type))))])
]))
((class_definition name: (identifier) @holder body: (block (expression_statement (assignment left: (identifier) @_slots right: [(string (string_content) @declared.weak) (tuple (string (string_content) @declared.weak)) (list (string (string_content) @declared.weak))]))))
 (#eq? @_slots "__slots__"))
; The reader names the class for a name bound in the body of one, and for no other name.
(assignment left: [(identifier) @maybe.write (pattern_list (identifier) @maybe.write)] right: (_))

; What a method sets through its first parameter belongs to its class. The parameter is known by its usual names: a method that calls it something else declares nothing here.
(class_definition name: (identifier) @holder body: (block [
  (function_definition) @scope
  (decorated_definition definition: (function_definition) @scope)
  (if_statement [(block [(function_definition) @scope (decorated_definition definition: (function_definition) @scope)]) (_ (block [(function_definition) @scope (decorated_definition definition: (function_definition) @scope)]))])
]))
((assignment left: (attribute object: (identifier) @_self attribute: (identifier) @declared) type: (type) @_of)
 (#match? @_self "^(self|cls)_?$") (#not-match? @_of "^(typing[.])?(Final|ClassVar)$"))
((assignment left: (attribute object: (identifier) @_self attribute: (identifier) @declared.weak) type: (type) @_of)
 (#match? @_self "^(self|cls)_?$") (#match? @_of "^(typing[.])?(Final|ClassVar)$"))
([
  (assignment left: [
    (attribute object: (identifier) @_self attribute: (identifier) @declared.weak)
    (pattern_list (attribute object: (identifier) @_self attribute: (identifier) @declared.weak))
    (tuple_pattern (attribute object: (identifier) @_self attribute: (identifier) @declared.weak))
  ] !type)
  (augmented_assignment left: (attribute object: (identifier) @_self attribute: (identifier) @declared.weak))
 ]
 (#match? @_self "^(self|cls)_?$"))

(attribute attribute: (identifier) @read)
(call function: (attribute attribute: (identifier) @call))
(assignment left: [(attribute attribute: (identifier) @write) (pattern_list (attribute attribute: (identifier) @write)) (tuple_pattern (attribute attribute: (identifier) @write))])
(augmented_assignment left: (attribute attribute: (identifier) @write))
(for_statement left: (attribute attribute: (identifier) @write))
(delete_statement (attribute attribute: (identifier) @write))
