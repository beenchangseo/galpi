; Uses that are not calls (javascript.scm in this folder says how these files work).
; @use.base is a segment of a path before `::`: a type or a module, never a variable.
; A star import brings in names without naming them.
(use_wildcard) @use.open
(identifier) @use.value
(type_identifier) @use.type
(scoped_identifier path: (identifier) @use.base)
(scoped_type_identifier path: (identifier) @use.base)
(scoped_identifier path: (_) @use.of name: (identifier) @use.value)
(scoped_type_identifier path: (_) @use.of name: (type_identifier) @use.type)
; In m::T::f, T.
(scoped_identifier path: (scoped_identifier path: (_) @use.of name: (identifier) @use.base))
(scoped_type_identifier path: (scoped_identifier path: (_) @use.of name: (identifier) @use.base))

(assignment_expression left: (identifier) @use.write)
(assignment_expression left: (scoped_identifier path: (_) @use.of name: (identifier) @use.write))
(compound_assignment_expr left: (identifier) @use.write)
(compound_assignment_expr left: (scoped_identifier path: (_) @use.of name: (identifier) @use.write))
; In format!("{a}", a = b), read as arguments, a is a name of the text.
(arguments (assignment_expression left: (identifier) @use.not))
; An instance made field by field.
(struct_expression name: (type_identifier) @use.new)
(struct_expression name: (generic_type_with_turbofish type: (type_identifier) @use.new))
(struct_expression name: (scoped_type_identifier path: (_) @use.of name: (type_identifier) @use.new))

(impl_item type: (_) @use.by trait: [(type_identifier) @use.implements (generic_type type: (type_identifier) @use.implements)])
(impl_item type: (_) @use.by trait: [
  (scoped_type_identifier path: (_) @use.of name: (type_identifier) @use.implements)
  (generic_type type: (scoped_type_identifier path: (_) @use.of name: (type_identifier) @use.implements))
])
; `impl Shape for &Circle` too says what Circle's methods are called through.
(impl_item type: (reference_type type: (_) @use.by) trait: [(type_identifier) @use.implements (generic_type type: (type_identifier) @use.implements)])
(impl_item type: (reference_type type: (_) @use.by) trait: [
  (scoped_type_identifier path: (_) @use.of name: (type_identifier) @use.implements)
  (generic_type type: (scoped_type_identifier path: (_) @use.of name: (type_identifier) @use.implements))
])
(trait_item name: (_) @use.by bounds: (trait_bounds [(type_identifier) @use.extends (generic_type type: (type_identifier) @use.extends)]))
(trait_item name: (_) @use.by bounds: (trait_bounds [
  (scoped_type_identifier path: (_) @use.of name: (type_identifier) @use.extends)
  (generic_type type: (scoped_type_identifier path: (_) @use.of name: (type_identifier) @use.extends))
]))
(trait_item name: (_) @use.by bounds: (trait_bounds (higher_ranked_trait_bound type: [(type_identifier) @use.extends (generic_type type: (type_identifier) @use.extends)])))
(type_parameter name: (type_identifier) @use.not)
(type_binding name: (type_identifier) @use.not)
(associated_type name: (type_identifier) @use.not)


(use_declaration argument: [(identifier) @use.import (scoped_identifier name: (identifier) @use.import)])
(use_list [(identifier) @use.import (scoped_identifier name: (identifier) @use.import)])
(use_as_clause path: [(identifier) @use.not (scoped_identifier name: (identifier) @use.not)] alias: (identifier) @use.import)
(scoped_use_list path: [(identifier) @use.not (scoped_identifier name: (identifier) @use.not)])
; An enum whose variants are all brought in, or a module.
(use_wildcard (identifier) @use.not)
(use_wildcard (scoped_identifier path: (_) @use.of name: (identifier) @use.import))
; Names that are declared or looked up elsewhere: attributes, macros, labels.
(attribute [(identifier) @use.not (scoped_identifier name: (identifier) @use.not)])
(macro_invocation macro: [(identifier) @use.not (scoped_identifier name: (identifier) @use.not)])
(macro_definition name: (identifier) @use.not)
(token_tree (identifier) @use.not)
(token_tree_pattern (identifier) @use.not)
(token_repetition (identifier) @use.not)
(token_repetition_pattern (identifier) @use.not)
(label (identifier) @use.not)
(lifetime (identifier) @use.not)
(mod_item name: (identifier) @use.not)
(const_item name: (identifier) @use.not)
(static_item name: (identifier) @use.not)
(const_parameter name: (identifier) @use.not)
(enum_variant name: (identifier) @use.not)
(extern_crate_declaration name: (identifier) @use.not)
(visibility_modifier [(identifier) @use.not (scoped_identifier name: (identifier) @use.not)])
([(identifier) (type_identifier)] @use.not (#any-of? @use.not "Self"))
; What Self is in an impl block: Self::X is written out, and Self { .. } makes an instance of it.
(impl_item type: (type_identifier) @use.itself)
(impl_item type: (generic_type type: (type_identifier) @use.itself))
((struct_expression name: (type_identifier) @use.new) (#any-of? @use.new "Self"))
