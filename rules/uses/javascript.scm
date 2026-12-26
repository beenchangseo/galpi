; Uses that are not calls: a name that stands for a definition without calling it. Shared by JavaScript and TypeScript.
; These files are read apart from the other rules, by src/uses.rs, which knows only a part of the pattern language. Several rules may capture one name: the last one written decides,
; so a general rule comes first and its exceptions follow.
; What a capture says of the name: @use.value read or passed on, @use.write assigned, @use.import and @use.export named in an import or export statement, @use.extends and @use.implements an ancestor, @use.new made without a call, @use.not no use.
; @use.type is looked up among types only (@use.typeof: the type of a value), @use.base among types unless a variable has the name. Names inside a node captured as @use.types are types.
; @use.by is the type that has the ancestor a rule captures.
; @use.of is what is written before the dot of `ns.X`: X is then looked up in the module imported as ns. @use.module is such an ns where it is imported, @use.again the name a re-export gives.
; @use.itself is the type that Self stands for in that node, @use.quoted a string that holds a type. A file with a node captured as @use.open may use names of other files that no import names.
; Declared names and names of calls need no rule: the engine knows their places.
(identifier) @use.value
(shorthand_property_identifier) @use.value
(member_expression object: (identifier) @use.of property: (property_identifier) @use.value)

(assignment_expression left: [(identifier) @use.write (array_pattern (identifier) @use.write)])
(assignment_expression left: (member_expression object: (identifier) @use.of property: (property_identifier) @use.write))
(augmented_assignment_expression left: (identifier) @use.write)
(update_expression argument: (identifier) @use.write)
(for_in_statement left: (identifier) @use.write)

(import_clause (identifier) @use.import)
(import_specifier name: (identifier) @use.import)
(import_specifier name: (identifier) @use.not alias: (identifier) @use.import)
(import_specifier name: (string) alias: (identifier) @use.import)
; A module imported whole is no definition: only names after its dot are uses.
(namespace_import (identifier) @use.module)

(export_statement value: (identifier) @use.export)
(export_specifier name: (identifier) @use.export)
(export_specifier alias: (identifier) @use.not)
; export { a as b } from './c' names nothing of this file. The use is kept under the exported name (b), which is the export row's.
(export_statement (export_clause (export_specifier name: (identifier) @use.again)) source: (_))
(export_statement (export_clause (export_specifier name: (identifier) @use.not alias: (identifier) @use.again)) source: (_))
(namespace_export (identifier) @use.not)
