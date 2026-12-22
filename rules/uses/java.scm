; Uses that are not calls (javascript.scm in this folder says how these files work).
; A variable is never a definition here, so only names of types are read. @use.base is a name before a dot: a type, unless a variable has that name.
; Types of the same package and of packages imported whole need no import that names them.
(program) @use.open
(type_identifier) @use.type
(scoped_type_identifier . (_) @use.of (type_identifier) @use.type)
(field_access object: (identifier) @use.base)
(method_invocation object: (identifier) @use.base)
(method_reference . (identifier) @use.base)
; In Outer.Inner.x and a.b.C.x, Inner and C.
(field_access object: (field_access object: (_) @use.of field: (identifier) @use.base))
(method_invocation object: (field_access object: (_) @use.of field: (identifier) @use.base))
(field_access object: [(this) (super)] field: (identifier) @use.not)
(marker_annotation name: (identifier) @use.type)
(annotation name: (identifier) @use.type)

(superclass [(type_identifier) @use.extends (generic_type . (type_identifier) @use.extends)])
(superclass [
  (scoped_type_identifier . (_) @use.of (type_identifier) @use.extends)
  (generic_type . (scoped_type_identifier . (_) @use.of (type_identifier) @use.extends))
])
(extends_interfaces (type_list [(type_identifier) @use.extends (generic_type . (type_identifier) @use.extends)]))
(extends_interfaces (type_list [
  (scoped_type_identifier . (_) @use.of (type_identifier) @use.extends)
  (generic_type . (scoped_type_identifier . (_) @use.of (type_identifier) @use.extends))
]))
(super_interfaces (type_list [(type_identifier) @use.implements (generic_type . (type_identifier) @use.implements)]))
(super_interfaces (type_list [
  (scoped_type_identifier . (_) @use.of (type_identifier) @use.implements)
  (generic_type . (scoped_type_identifier . (_) @use.of (type_identifier) @use.implements))
]))

(type_parameter (type_identifier) @use.not)
; `var` names no type. The annotations of java.lang are in most files; a package that declares one of them loses its uses.
((type_identifier) @use.not (#any-of? @use.not "var"))
(marker_annotation name: ((identifier) @use.not (#any-of? @use.not "Override" "Deprecated" "FunctionalInterface" "SafeVarargs")))
(annotation name: ((identifier) @use.not (#any-of? @use.not "Deprecated" "SuppressWarnings")))
(import_declaration (scoped_identifier name: (identifier) @use.import))
; A package imported whole.
(import_declaration (scoped_identifier name: (identifier) @use.not) (asterisk))
; The class whose member is imported.
(import_declaration "static" (scoped_identifier scope: (scoped_identifier scope: (_) @use.of name: (identifier) @use.import)))
(import_declaration "static" (scoped_identifier scope: (_) @use.of name: (identifier) @use.import) (asterisk))
