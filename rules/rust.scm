; Rules that read Rust definitions, scopes, call sites, types, fields, traits, and impl blocks.
; The contract for counting call sites is at the top of measure/truth-rust/main.rs.
; Nested `use`/`pub use` trees, `mod`/`#[path]` module declarations, raw `r#` identifiers, and macro-argument calls are handled alongside these rules in src/rust.rs.
; Do not root a pattern at source_file or block: start at lower nodes and use (#has-parent? @capture "kind").

; Definitions.
; Free functions, nested functions, and trait/impl methods.
; Trait items use @members.shared on their declaration_list so both default methods and bodyless signatures get container = Trait and Binding::Shared.
(trait_item name: (type_identifier) @name body: (declaration_list) @members.shared) @definition.interface
(function_signature_item name: (identifier) @name) @definition.method
(function_item name: (identifier) @name) @definition.function

; Impl block methods: owner is the target type name (generic arguments and references stripped).
; Associated functions without a `self` parameter are marked @static in src/rust.rs; instance methods get Binding::Shared via @members.shared.
(impl_item
  type: [
    (type_identifier) @member.of
    (scoped_type_identifier name: (type_identifier) @member.of)
    (generic_type type: [(type_identifier) @member.of (scoped_type_identifier name: (type_identifier) @member.of)])
    (reference_type type: [(type_identifier) @member.of (scoped_type_identifier name: (type_identifier) @member.of) (generic_type type: [(type_identifier) @member.of (scoped_type_identifier name: (type_identifier) @member.of)])])
  ]
  body: (declaration_list (function_item name: (identifier) @name) @definition.method) @members.shared)

; Structs, enums, enum variants, unions, and type aliases.
; Tuple structs (`Circle(1.0)`) and enum variants (`Kind::Round(1.0)`) are callable like functions and return their own type.
(struct_item name: (type_identifier) @name) @definition.class
(struct_item name: (type_identifier) @type) @returns
(enum_item name: (type_identifier) @name body: (enum_variant_list) @members.static) @definition.enum
(enum_variant name: (identifier) @name) @definition.variable
; A tuple variant with one field reads as a field of the enum holding that field's type (`enum Expr { Lit(Literal) }`): a pattern `Expr::Lit(x)` binds x to it.
((enum_variant name: (identifier) @field body: (ordered_field_declaration_list . type: [
  (type_identifier) @type
  (scoped_type_identifier) @type
  (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])
] .)) (#not-any-of? @type "bool" "char" "str" "u8" "u16" "u32" "u64" "u128" "usize" "i8" "i16" "i32" "i64" "i128" "isize" "f32" "f64" "String" "Vec" "Option" "Result" "Box" "Arc" "Rc") (#not-match? @type "::(Vec|Option|Result|Box|Arc|Rc)$"))
((enum_variant name: (identifier) @field body: (ordered_field_declaration_list . type: (generic_type type: [(type_identifier) @_box (scoped_type_identifier name: (type_identifier) @_box)] type_arguments: (type_arguments . [
  (type_identifier) @type
  (scoped_type_identifier) @type
  (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])
])) .)) (#any-of? @_box "Box" "Arc" "Rc")
   (#not-any-of? @type "bool" "char" "str" "u8" "u16" "u32" "u64" "u128" "usize" "i8" "i16" "i32" "i64" "i128" "isize" "f32" "f64" "String" "Vec" "Option" "Result" "Box" "Arc" "Rc") (#not-match? @type "::(Vec|Option|Result|Box|Arc|Rc)$"))
(union_item name: (type_identifier) @name) @definition.type
(type_item name: (type_identifier) @name) @definition.type

; Constants, statics, and local bindings directly holding closures (`let f = |x| ...`, `const F: fn(...) = |x| ...`).
(const_item name: (identifier) @name value: (closure_expression)) @definition.function
(static_item name: (identifier) @name value: (closure_expression)) @definition.function
((const_item name: (identifier) @name) @definition.variable @_in (#has-parent? @_in "source_file"))
((static_item name: (identifier) @name) @definition.variable @_in (#has-parent? @_in "source_file"))
(mod_item body: (declaration_list (const_item name: (identifier) @name) @definition.variable))
(mod_item body: (declaration_list (static_item name: (identifier) @name) @definition.variable))
(let_declaration pattern: [(identifier) @name (mut_pattern (identifier) @name)] value: (closure_expression)) @definition.function

; Scopes: functions, closures, blocks, control flow, match arms, impls, traits, and inline modules.
[(function_item) (closure_expression) (block) (for_expression) (if_expression) (while_expression) (loop_expression) (match_arm) (impl_item) (trait_item)] @local.scope
(mod_item body: (declaration_list)) @local.scope

; Declarations bound in their enclosing scope.
; Impl/trait methods live inside impl/trait declaration_lists, not bare lexical scope; top-level, block-nested, and inline-mod functions are bound lexically.
((function_item name: (identifier) @local.declaration) @_fn (#has-parent? @_fn "source_file"))
((function_item name: (identifier) @local.declaration) @_fn (#has-parent? @_fn "block"))
(mod_item body: (declaration_list (function_item name: (identifier) @local.declaration)))
(struct_item name: (type_identifier) @local.declaration @local.type)
(enum_item name: (type_identifier) @local.declaration @local.type)
(trait_item name: (type_identifier) @local.declaration @local.type)
(union_item name: (type_identifier) @local.declaration @local.type)
((type_item name: (type_identifier) @local.declaration @local.type) @_ty (#has-parent? @_ty "source_file"))
((type_item name: (type_identifier) @local.declaration @local.type) @_ty (#has-parent? @_ty "block"))
(mod_item body: (declaration_list (type_item name: (type_identifier) @local.declaration @local.type)))
((const_item name: (identifier) @local.definition) @_c (#has-parent? @_c "source_file"))
((const_item name: (identifier) @local.definition) @_c (#has-parent? @_c "block"))
(mod_item body: (declaration_list (const_item name: (identifier) @local.definition)))
((static_item name: (identifier) @local.definition) @_s (#has-parent? @_s "source_file"))
((static_item name: (identifier) @local.definition) @_s (#has-parent? @_s "block"))
(mod_item body: (declaration_list (static_item name: (identifier) @local.definition)))
; An associated type is reached as Self::T, not as T.
(declaration_list (associated_type name: (type_identifier) @local.not))
(impl_item body: (declaration_list (type_item name: (type_identifier) @local.not)))

; Parameters, closure parameters, let bindings, for loops, if-let / while-let, match arms, and type parameters.
(parameter pattern: [
  (identifier) @local.definition
  (mut_pattern (identifier) @local.definition)
  (ref_pattern (identifier) @local.definition)
  (tuple_pattern (identifier) @local.definition)
])
(closure_parameters [
  (identifier) @local.definition
  (parameter pattern: [(identifier) @local.definition (mut_pattern (identifier) @local.definition)])
])
(let_declaration pattern: [
  (identifier) @local.definition
  (mut_pattern (identifier) @local.definition)
  (tuple_pattern (identifier) @local.definition)
  (tuple_pattern (mut_pattern (identifier) @local.definition))
  (tuple_struct_pattern (identifier) @local.definition)
  (tuple_struct_pattern (mut_pattern (identifier) @local.definition))
  (tuple_struct_pattern (ref_pattern (identifier) @local.definition))
]) @local.after @local.shadows
; A `let` under a `cfg` may not be in the build: it hides no other (`#[cfg(a)] let x = ..; #[cfg(not(a))] let x = ..;`).
((attribute_item (attribute (identifier) @_cfg)) . (let_declaration) @local.optional (#eq? @_cfg "cfg"))
(let_condition pattern: [
  (identifier) @local.definition
  (tuple_struct_pattern (identifier) @local.definition)
  (tuple_struct_pattern (mut_pattern (identifier) @local.definition))
  (tuple_struct_pattern (ref_pattern (identifier) @local.definition))
  (tuple_pattern (identifier) @local.definition)
]) @local.after @local.shadows
(for_expression pattern: [
  (identifier) @local.definition
  (mut_pattern (identifier) @local.definition)
  (tuple_pattern (identifier) @local.definition)
])
(match_arm pattern: (match_pattern [
  (identifier) @local.definition
  (tuple_struct_pattern (identifier) @local.definition)
  (tuple_struct_pattern (mut_pattern (identifier) @local.definition))
  (tuple_struct_pattern (ref_pattern (identifier) @local.definition))
  (struct_pattern (field_pattern name: (field_identifier) @local.definition))
  (struct_pattern (field_pattern pattern: (identifier) @local.definition))
]))
(type_parameter name: (type_identifier) @local.definition @local.type)

; Generic type-parameter bounds (`fn total<S: Shape>(...)`, `where S: Shape`).
(type_parameter name: (type_identifier) @bounded bounds: (trait_bounds [
  (type_identifier) @bound
  (scoped_type_identifier) @bound
  (generic_type type: [(type_identifier) @bound (scoped_type_identifier) @bound])
]))
(where_predicate left: (type_identifier) @bounded bounds: (trait_bounds [
  (type_identifier) @bound
  (scoped_type_identifier) @bound
  (generic_type type: [(type_identifier) @bound (scoped_type_identifier) @bound])
]))

; `self` receiver type inside impl blocks and traits.
; Not for an impl on `Option`, `Result` or `Box` (`impl Ext for Option<Path>`): types here are read with these taken off, so `self.as_ref()` would read as the wrapped type.
; Other wrappers stay: a repository may define its own `Mutex` or `Arc`.
((impl_item type: [
  (type_identifier) @type
  (scoped_type_identifier name: (type_identifier) @type)
  (generic_type type: [(type_identifier) @type (scoped_type_identifier name: (type_identifier) @type)])
  (reference_type type: [(type_identifier) @type (scoped_type_identifier name: (type_identifier) @type) (generic_type type: [(type_identifier) @type (scoped_type_identifier name: (type_identifier) @type)])])
]) @this.typed (#not-any-of? @type "Option" "Result" "Box"))
(trait_item name: (type_identifier) @type) @this.typed

; Supertraits (`trait Sub: Super`) and type aliases (`type Alias = Target`).
(trait_item bounds: (trait_bounds [
  (type_identifier) @type
  (scoped_type_identifier) @type
  (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])
])) @extends
(type_item type: [
  (type_identifier) @type
  (scoped_type_identifier) @type
  (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])
  (reference_type type: [(type_identifier) @type (scoped_type_identifier) @type])
]) @extends.same

; Struct fields (`struct Cube { pub base: Circle }`, `dent: ignore::DirEntry`).
(struct_item body: (field_declaration_list) @members)
(field_declaration name: (field_identifier) @field)
((field_declaration name: (field_identifier) @field type: (generic_type type: [(type_identifier) @_box (scoped_type_identifier name: (type_identifier) @_box)] type_arguments: (type_arguments . [
  (type_identifier) @type
  (scoped_type_identifier) @type
  (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])
  (reference_type type: [(type_identifier) @type (scoped_type_identifier) @type (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])])
  (dynamic_type trait: [(type_identifier) @type (scoped_type_identifier) @type (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])])
]))) (#any-of? @_box "Box" "Arc" "Rc" "Option" "Result" "Ref" "RefMut" "MutexGuard" "RwLockReadGuard" "RwLockWriteGuard" "Cow" "Pin" "NonNull" "OnceCell" "OnceLock" "Cell" "RefCell" "Mutex" "RwLock")
   (#not-any-of? @type "bool" "char" "str" "u8" "u16" "u32" "u64" "u128" "usize" "i8" "i16" "i32" "i64" "i128" "isize" "f32" "f64" "String" "Vec" "Option" "Result" "Box" "Arc" "Rc") (#not-match? @type "::(Vec|Option|Result|Box|Arc|Rc)$"))
((field_declaration name: (field_identifier) @field type: [
  (type_identifier) @type
  (scoped_type_identifier) @type
  (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])
  (reference_type type: [
    (type_identifier) @type
    (scoped_type_identifier) @type
    (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])
    (dynamic_type trait: [(type_identifier) @type (scoped_type_identifier) @type (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])])
  ])
]) (#not-any-of? @type "bool" "char" "str" "u8" "u16" "u32" "u64" "u128" "usize" "i8" "i16" "i32" "i64" "i128" "isize" "f32" "f64" "String" "Vec" "Option" "Result" "Box" "Arc" "Rc") (#not-match? @type "::(Vec|Option|Result|Box|Arc|Rc)$"))

; Parameter types (`c: &Circle`, `dent: ignore::DirEntry`, `x: Box<dyn Shape>`, `c: Option<Circle>`, `x: impl Shape`).
((parameter pattern: [(identifier) @typed (mut_pattern (identifier) @typed)] type: [
  (type_identifier) @type
  (scoped_type_identifier) @type
  (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])
  (reference_type type: [
    (type_identifier) @type
    (scoped_type_identifier) @type
    (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])
    (dynamic_type trait: [(type_identifier) @type (scoped_type_identifier) @type (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])])
  ])
  (abstract_type trait: [(type_identifier) @type (scoped_type_identifier) @type (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])])
]) (#not-any-of? @type "bool" "char" "str" "u8" "u16" "u32" "u64" "u128" "usize" "i8" "i16" "i32" "i64" "i128" "isize" "f32" "f64" "String" "Vec" "Option" "Result" "Box" "Arc" "Rc") (#not-match? @type "::(Vec|Option|Result|Box|Arc|Rc)$"))
((parameter pattern: [(identifier) @typed (mut_pattern (identifier) @typed)] type: (generic_type type: [(type_identifier) @_wrap (scoped_type_identifier name: (type_identifier) @_wrap)] type_arguments: (type_arguments . [
  (type_identifier) @type
  (scoped_type_identifier) @type
  (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])
  (reference_type type: [(type_identifier) @type (scoped_type_identifier) @type])
  (dynamic_type trait: [(type_identifier) @type (scoped_type_identifier) @type (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])])
]))) (#any-of? @_wrap "Box" "Arc" "Rc" "Option" "Result" "Pin" "Cow" "Ref" "RefMut" "MutexGuard" "RwLockReadGuard" "RwLockWriteGuard" "NonNull")
     (#not-any-of? @type "bool" "char" "str" "u8" "u16" "u32" "u64" "u128" "usize" "i8" "i16" "i32" "i64" "i128" "isize" "f32" "f64" "String" "Vec" "Option" "Result" "Box" "Arc" "Rc") (#not-match? @type "::(Vec|Option|Result|Box|Arc|Rc)$"))

; Container types (`&[S]`, `&[Box<dyn Shape>]`, `Vec<T>`, `Vec<Box<dyn Shape>>`, `[T; N]`).
((reference_type type: (array_type element: [
  (type_identifier) @type
  (scoped_type_identifier) @type
  (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])
  (reference_type type: [(type_identifier) @type (scoped_type_identifier) @type (dynamic_type trait: [(type_identifier) @type (scoped_type_identifier) @type])])
])) @type.each (#not-any-of? @type "bool" "char" "str" "u8" "u16" "u32" "u64" "u128" "usize" "i8" "i16" "i32" "i64" "i128" "isize" "f32" "f64" "String" "Box" "Arc" "Rc"))
((reference_type type: (array_type element: (generic_type type: (type_identifier) @_wrap type_arguments: (type_arguments . [
  (type_identifier) @type
  (scoped_type_identifier) @type
  (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])
  (dynamic_type trait: [(type_identifier) @type (scoped_type_identifier) @type (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])])
])))) @type.each (#any-of? @_wrap "Box" "Arc" "Rc" "Pin" "Cow")
     (#not-any-of? @type "bool" "char" "str" "u8" "u16" "u32" "u64" "u128" "usize" "i8" "i16" "i32" "i64" "i128" "isize" "f32" "f64" "String"))
((generic_type type: (type_identifier) @_col type_arguments: (type_arguments . [
  (type_identifier) @type
  (scoped_type_identifier) @type
  (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])
  (reference_type type: [(type_identifier) @type (scoped_type_identifier) @type (dynamic_type trait: [(type_identifier) @type (scoped_type_identifier) @type])])
])) @type.each (#any-of? @_col "Vec" "VecDeque" "LinkedList" "HashSet" "BTreeSet" "SmallVec")
     (#not-any-of? @type "bool" "char" "str" "u8" "u16" "u32" "u64" "u128" "usize" "i8" "i16" "i32" "i64" "i128" "isize" "f32" "f64" "String" "Box" "Arc" "Rc"))
((generic_type type: (type_identifier) @_col type_arguments: (type_arguments . (generic_type type: (type_identifier) @_wrap type_arguments: (type_arguments . [
  (type_identifier) @type
  (scoped_type_identifier) @type
  (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])
  (dynamic_type trait: [(type_identifier) @type (scoped_type_identifier) @type (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])])
])))) @type.each (#any-of? @_col "Vec" "VecDeque" "HashSet" "BTreeSet" "SmallVec") (#any-of? @_wrap "Box" "Arc" "Rc" "Pin" "Cow")
     (#not-any-of? @type "bool" "char" "str" "u8" "u16" "u32" "u64" "u128" "usize" "i8" "i16" "i32" "i64" "i128" "isize" "f32" "f64" "String"))
(field_declaration name: (field_identifier) @field type: (generic_type type: (type_identifier) @_col) @type.held (#any-of? @_col "Vec" "VecDeque" "HashSet" "BTreeSet" "SmallVec"))
(field_declaration name: (field_identifier) @field type: (array_type) @type.held)
(parameter pattern: [(identifier) @typed (mut_pattern (identifier) @typed)] type: (generic_type type: (type_identifier) @_col) @type.held (#any-of? @_col "Vec" "VecDeque" "LinkedList" "HashSet" "BTreeSet" "SmallVec"))
(parameter pattern: [(identifier) @typed (mut_pattern (identifier) @typed)] type: (reference_type type: (array_type)) @type.held)
(let_declaration pattern: [(identifier) @typed (mut_pattern (identifier) @typed)] type: (generic_type type: (type_identifier) @_col) @type.held (#any-of? @_col "Vec" "VecDeque" "LinkedList" "HashSet" "BTreeSet" "SmallVec"))
(let_declaration pattern: [(identifier) @typed (mut_pattern (identifier) @typed)] type: (reference_type type: (array_type)) @type.held)

; Constants and statics holding a slice or an array (`const FLAGS: &[&dyn Flag]`): the element is the step `[]`.
((const_item name: (identifier) @typed type: [(reference_type type: (array_type)) (array_type)] @type.held) @_c (#has-parent? @_c "source_file"))
((static_item name: (identifier) @typed type: [(reference_type type: (array_type)) (array_type)] @type.held) @_s (#has-parent? @_s "source_file"))

; Local variables with explicit types (`let x: Circle = ...`), struct literals (`let r = Rect { ... }`), or `Type::default()`.
((let_declaration pattern: [(identifier) @typed (mut_pattern (identifier) @typed)] type: [
  (type_identifier) @type
  (scoped_type_identifier) @type
  (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])
  (reference_type type: [
    (type_identifier) @type
    (scoped_type_identifier) @type
    (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])
    (dynamic_type trait: [(type_identifier) @type (scoped_type_identifier) @type])
  ])
]) (#not-any-of? @type "bool" "char" "str" "u8" "u16" "u32" "u64" "u128" "usize" "i8" "i16" "i32" "i64" "i128" "isize" "f32" "f64" "String" "Vec" "Option" "Result" "Box" "Arc" "Rc") (#not-match? @type "::(Vec|Option|Result|Box|Arc|Rc)$"))
((let_declaration pattern: [(identifier) @typed (mut_pattern (identifier) @typed)] type: (generic_type type: [(type_identifier) @_wrap (scoped_type_identifier name: (type_identifier) @_wrap)] type_arguments: (type_arguments . [
  (type_identifier) @type
  (scoped_type_identifier) @type
  (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])
  (reference_type type: [(type_identifier) @type (scoped_type_identifier) @type])
  (dynamic_type trait: [(type_identifier) @type (scoped_type_identifier) @type])
]))) (#any-of? @_wrap "Box" "Arc" "Rc" "Option" "Result" "Pin" "Cow" "Ref" "RefMut")
     (#not-any-of? @type "bool" "char" "str" "u8" "u16" "u32" "u64" "u128" "usize" "i8" "i16" "i32" "i64" "i128" "isize" "f32" "f64" "String" "Vec" "Option" "Result" "Box" "Arc" "Rc") (#not-match? @type "::(Vec|Option|Result|Box|Arc|Rc)$"))
(let_declaration pattern: [(identifier) @typed (mut_pattern (identifier) @typed)] !type value: [
  (struct_expression name: [(type_identifier) @type (scoped_type_identifier) @type (generic_type_with_turbofish type: [(type_identifier) @type (scoped_identifier) @type])])
  (reference_expression value: (struct_expression name: [(type_identifier) @type (scoped_type_identifier) @type]))
])
((let_declaration pattern: [(identifier) @typed.constructed (mut_pattern (identifier) @typed.constructed)] !type value: (call_expression function: (scoped_identifier path: [(identifier) @type (scoped_identifier) @type] name: (identifier) @_ctor)))
  (#eq? @_ctor "default") (#not-any-of? @type "Default" "Self"))

; Local variables holding call results, field reads, `if let Some(x) = ...`, or for-loop elements.
(let_declaration pattern: [(identifier) @valued (mut_pattern (identifier) @valued)] !type value: (_) @value)
(for_expression pattern: [(identifier) @valued.each (mut_pattern (identifier) @valued.each)] value: (_) @value)
([(let_condition pattern: (tuple_struct_pattern type: (identifier) @_unwrap [(identifier) @valued (mut_pattern (identifier) @valued) (ref_pattern (identifier) @valued)]) value: (_) @value)
  (let_declaration pattern: (tuple_struct_pattern type: (identifier) @_unwrap [(identifier) @valued (mut_pattern (identifier) @valued) (ref_pattern (identifier) @valued)]) value: (_) @value)]
  (#any-of? @_unwrap "Some" "Ok"))
; `Expr::Lit(x)` in a `match` arm, `if let` or `let .. else`: x is the field the variant `Lit` holds in the enum the path names (`Expr`).
((match_arm pattern: (match_pattern (tuple_struct_pattern type: (scoped_identifier path: [(identifier) (scoped_identifier)] @type name: (identifier) @split.key) . [(identifier) @split (mut_pattern (identifier) @split) (ref_pattern (identifier) @split)]) @_one))
  (#not-match? @_one ","))
([(let_condition pattern: (tuple_struct_pattern type: (scoped_identifier path: [(identifier) (scoped_identifier)] @type name: (identifier) @split.key) . [(identifier) @split (mut_pattern (identifier) @split) (ref_pattern (identifier) @split)]) @_one)
  (let_declaration pattern: (tuple_struct_pattern type: (scoped_identifier path: [(identifier) (scoped_identifier)] @type name: (identifier) @split.key) . [(identifier) @split (mut_pattern (identifier) @split) (ref_pattern (identifier) @split)]) @_one)]
  (#not-match? @_one ","))
; `match x { Some(y) => .. }` and `Ok(y)`: y is the value x holds (the written Option and Result are not kept in a type).
((match_expression value: (_) @value body: (match_block (match_arm pattern: (match_pattern (tuple_struct_pattern type: (identifier) @_unwrap [
  (identifier) @valued
  (mut_pattern (identifier) @valued)
  (ref_pattern (identifier) @valued)
])))))
  (#any-of? @_unwrap "Some" "Ok"))
; Closure parameters: an element of the iterator an adaptor runs on (`xs.iter().map(|x| ..)`), or the value an Option or Result combinator unwraps (`o.and_then(|x| ..)`).
((call_expression function: (field_expression value: (_) @value field: (field_identifier) @_adapt) arguments: (arguments . (closure_expression parameters: (closure_parameters . [
  (identifier) @valued.each
  (parameter pattern: [(identifier) @valued.each (mut_pattern (identifier) @valued.each)])
]))))
  (#any-of? @_adapt "map" "filter" "filter_map" "flat_map" "for_each" "try_for_each" "any" "all" "find" "find_map" "position" "inspect" "take_while" "skip_while" "map_while" "max_by_key" "min_by_key"))
((call_expression function: (field_expression value: (_) @value field: (field_identifier) @_unwrap) arguments: (arguments . (closure_expression parameters: (closure_parameters . [
  (identifier) @valued
  (parameter pattern: [(identifier) @valued (mut_pattern (identifier) @valued)])
]))))
  (#any-of? @_unwrap "and_then" "is_some_and" "is_none_or" "is_ok_and"))

; Function and method return types (`-> Circle`, `-> Self`, `-> &T`, `-> Option<T>`, `-> Result<T, E>`, `-> Box<dyn Trait>`).
([(function_item return_type: [
    (type_identifier) @type
    (scoped_type_identifier) @type
    (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])
    (reference_type type: [(type_identifier) @type (scoped_type_identifier) @type (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type]) (dynamic_type trait: [(type_identifier) @type (scoped_type_identifier) @type])])
    (abstract_type trait: [(type_identifier) @type (scoped_type_identifier) @type (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])])
  ])
  (function_signature_item return_type: [
    (type_identifier) @type
    (scoped_type_identifier) @type
    (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])
    (reference_type type: [(type_identifier) @type (scoped_type_identifier) @type (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type]) (dynamic_type trait: [(type_identifier) @type (scoped_type_identifier) @type])])
    (abstract_type trait: [(type_identifier) @type (scoped_type_identifier) @type (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])])
  ])
] @returns
  (#not-any-of? @type "bool" "char" "str" "u8" "u16" "u32" "u64" "u128" "usize" "i8" "i16" "i32" "i64" "i128" "isize" "f32" "f64" "String" "Vec" "Option" "Result" "Box" "Arc" "Rc") (#not-match? @type "::(Vec|Option|Result|Box|Arc|Rc)$"))
([(function_item return_type: (generic_type type: [(type_identifier) @_wrap (scoped_type_identifier name: (type_identifier) @_wrap)] type_arguments: (type_arguments . [
    (type_identifier) @type
    (scoped_type_identifier) @type
    (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])
    (reference_type type: [(type_identifier) @type (scoped_type_identifier) @type (dynamic_type trait: [(type_identifier) @type (scoped_type_identifier) @type])])
    (dynamic_type trait: [(type_identifier) @type (scoped_type_identifier) @type (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])])
  ])))
  (function_signature_item return_type: (generic_type type: [(type_identifier) @_wrap (scoped_type_identifier name: (type_identifier) @_wrap)] type_arguments: (type_arguments . [
    (type_identifier) @type
    (scoped_type_identifier) @type
    (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])
    (reference_type type: [(type_identifier) @type (scoped_type_identifier) @type (dynamic_type trait: [(type_identifier) @type (scoped_type_identifier) @type])])
    (dynamic_type trait: [(type_identifier) @type (scoped_type_identifier) @type (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])])
  ])))
] @returns (#any-of? @_wrap "Option" "Result" "Box" "Arc" "Rc" "Pin" "Cow" "Ref" "RefMut" "MutexGuard" "RwLockReadGuard" "RwLockWriteGuard" "NonNull")
  (#not-any-of? @type "bool" "char" "str" "u8" "u16" "u32" "u64" "u128" "usize" "i8" "i16" "i32" "i64" "i128" "isize" "f32" "f64" "String" "Vec" "Option" "Result" "Box" "Arc" "Rc") (#not-match? @type "::(Vec|Option|Result|Box|Arc|Rc)$"))

; Returned collections (`-> Vec<Circle>`, `-> &[Circle]`, also in `Option` or `Result`): the written type stands for the value, and an element is the step `[]`.
([(function_item return_type: (generic_type type: (type_identifier) @_col) @type.held)
  (function_signature_item return_type: (generic_type type: (type_identifier) @_col) @type.held)] @returns
  (#any-of? @_col "Vec" "VecDeque" "HashSet" "BTreeSet" "SmallVec"))
([(function_item return_type: (reference_type type: (array_type)) @type.held)
  (function_signature_item return_type: (reference_type type: (array_type)) @type.held)] @returns)
([(function_item return_type: (generic_type type: [(type_identifier) @_wrap (scoped_type_identifier name: (type_identifier) @_wrap)] type_arguments: (type_arguments . (generic_type type: (type_identifier) @_col) @type.held)))
  (function_signature_item return_type: (generic_type type: [(type_identifier) @_wrap (scoped_type_identifier name: (type_identifier) @_wrap)] type_arguments: (type_arguments . (generic_type type: (type_identifier) @_col) @type.held)))] @returns
  (#any-of? @_wrap "Option" "Result" "Box" "Arc" "Rc") (#any-of? @_col "Vec" "VecDeque" "HashSet" "BTreeSet" "SmallVec"))

; Tuple return types (`-> (Sender<T>, Receiver<T>)`, also in `Option` or `Result`): the written tuple stands for the type, and each element is the step at its position.
([(function_item return_type: (tuple_type) @type.held)
  (function_signature_item return_type: (tuple_type) @type.held)] @returns)
([(function_item return_type: (generic_type type: [(type_identifier) @_wrap (scoped_type_identifier name: (type_identifier) @_wrap)] type_arguments: (type_arguments . (tuple_type) @type.held)))
  (function_signature_item return_type: (generic_type type: [(type_identifier) @_wrap (scoped_type_identifier name: (type_identifier) @_wrap)] type_arguments: (type_arguments . (tuple_type) @type.held)))] @returns
  (#any-of? @_wrap "Option" "Result"))
((tuple_type [
  (type_identifier) @type
  (scoped_type_identifier) @type
  (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])
  (reference_type type: [(type_identifier) @type (scoped_type_identifier) @type (generic_type type: [(type_identifier) @type (scoped_type_identifier) @type])])
] @type.tuple)
  (#not-any-of? @type "bool" "char" "str" "u8" "u16" "u32" "u64" "u128" "usize" "i8" "i16" "i32" "i64" "i128" "isize" "f32" "f64" "String" "Vec" "Option" "Result" "Box" "Arc" "Rc") (#not-match? @type "::(Vec|Option|Result|Box|Arc|Rc)$"))
; `let (a, b) = f()`: each name is the step at its position of the value.
(let_declaration pattern: (tuple_pattern [(identifier) @split @split.nth (mut_pattern (identifier) @split) @split.nth]) !type value: (_) @split.from)

; Operand chains: field access, indexing, references, dereferences, try `?`, `.await`, parentheses,
; transparent value-preserving std methods (`clone`, `unwrap`, `as_ref`, ...), and slice/collection iter adaptors (`for x in xs.iter()`).
(field_expression value: (_) @hop.of field: (field_identifier) @hop.key) @hop
(field_expression value: (identifier) @base.name)
(field_expression value: (self) @base.this)
(index_expression . (_) @hop.of) @hop.each
(index_expression . (identifier) @base.name)
(reference_expression value: (_) @chain.of) @chain.same
(reference_expression value: (identifier) @base.name)
(reference_expression value: (self) @base.this)
(unary_expression "*" (_) @chain.of) @chain.same
(unary_expression "*" (identifier) @base.name)
(try_expression (_) @chain.of) @chain.same
(try_expression (identifier) @base.name)
(await_expression (_) @chain.of) @chain.same
(await_expression (identifier) @base.name)
(parenthesized_expression (_) @chain.of) @chain.same
(parenthesized_expression (identifier) @base.name)
((call_expression function: (field_expression value: (_) @chain.of field: (field_identifier) @_id)) @chain.same
  (#any-of? @_id "clone" "unwrap" "expect" "unwrap_or_default" "as_ref" "as_mut" "as_deref" "as_deref_mut" "deref" "deref_mut" "borrow" "borrow_mut" "to_owned" "into_inner" "lock" "read" "write" "copied" "cloned"))
; `Arc::new(x)`, `Rc::clone(&x)` and `Box::pin(x)` are x: types are read without these too.
((call_expression function: (scoped_identifier path: [(identifier) @_box (scoped_identifier name: (identifier) @_box)] name: (identifier) @_make) arguments: (arguments . (_) @chain.of .)) @chain.same
  (#any-of? @_box "Arc" "Rc" "Box") (#any-of? @_make "new" "clone" "pin"))
((call_expression function: (scoped_identifier path: [(identifier) @_box (scoped_identifier name: (identifier) @_box)] name: (identifier) @_make) arguments: (arguments . (identifier) @base.name .))
  (#any-of? @_box "Arc" "Rc" "Box") (#any-of? @_make "new" "clone" "pin"))
((call_expression function: (field_expression value: (_) @keep.of field: (field_identifier) @_it)) @keep
  (#any-of? @_it "iter" "iter_mut" "into_iter" "rev" "skip" "take" "filter" "skip_while" "take_while" "peekable" "step_by" "fuse" "inspect" "by_ref" "cycle"))
; The branches of a `match` or an `if` have one type, so a branch that is read gives it (`let m = match x { Some(m) => m, None => return };`). A block is its last expression.
(match_expression body: (match_block (match_arm value: [(call_expression) (identifier) (self) (field_expression) (try_expression) (await_expression) (reference_expression) (unary_expression) (parenthesized_expression) (match_expression) (if_expression) (unsafe_block) (block)] @chain.of))) @chain.same
(match_arm value: (identifier) @base.name)
(match_arm value: (block) @chain.last)
(if_expression consequence: (block) @chain.last @chain.of) @chain.same
(let_declaration value: (block) @chain.last)
(unsafe_block (block) @chain.last @chain.of) @chain.same
(let_declaration value: (identifier) @base.name)
(for_expression value: (identifier) @base.name)
(let_condition value: (identifier) @base.name)
(match_expression value: (identifier) @base.name)

; Value-producing calls (`Circle::unit().scaled(2.0).radius()`, `let c = Circle::new(2.0)`).
(call_expression function: [
  (identifier) @chain.name
  (scoped_identifier name: (identifier) @chain.name)
  (field_expression field: (field_identifier) @chain.name)
  (generic_function function: [
    (identifier) @chain.name
    (scoped_identifier name: (identifier) @chain.name)
    (field_expression field: (field_identifier) @chain.name)
  ])
]) @chain.call

; Call sites per measure/truth-rust/main.rs contract 1-3:
; 1. Bare calls (`f()`, `Round(1.0)`, `Self(x)`, `f::<T>()`): lexical = true (x = 1).
(call_expression function: (identifier) @name) @reference.call
(call_expression function: (generic_function function: (identifier) @name) @reference.call)
(call_expression function: (parenthesized_expression (identifier) @name) @reference.call)

; 2. Method calls (`a.f()`, `a.f::<T>()`, `self.f()`): lexical = false (x = 0).
(call_expression function: (field_expression value: (_) @receiver field: (field_identifier) @name)) @reference.call
(call_expression function: (generic_function function: (field_expression value: (_) @receiver field: (field_identifier) @name))) @reference.call

; 3. Path-qualified calls (`m::f()`, `Circle::new()`, `Self::new()`, `<Circle as Shape>::area()`, `::shape::total::<Circle>()`): lexical = false (x = 0).
(call_expression function: (scoped_identifier path: (_) @receiver name: (identifier) @name)) @reference.call
(call_expression function: (generic_function function: (scoped_identifier path: (_) @receiver name: (identifier) @name))) @reference.call
(call_expression function: (parenthesized_expression (scoped_identifier path: (_) @receiver name: (identifier) @name))) @reference.call
(call_expression function: (parenthesized_expression (generic_function function: (scoped_identifier path: (_) @receiver name: (identifier) @name)))) @reference.call
