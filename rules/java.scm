; Rules that read Java definitions, call sites, package clauses and import statements. The rules shipped with the grammar library are not used.
; The contract for counting call sites is at the top of measure/truth-java/Truth.java. These rules record the same places with the same key as that contract.
; The key is the line the name is on, the name, and whether it is a bare call. The engine reads a call as bare when the name node's parent is the @reference.call node.
; In Java's a.f() the parent of the name f is the call node itself, so calls through an object capture the argument list as @reference.call to make that test false.
; Calls link to enclosing types in the same file (@seek.*), to ancestors' methods (@inherits), through type names (@name.type), through the written types of receivers
; (@typed, @field) and to statically imported methods. Among same-named methods, the argument count (@arity) picks the one that fits.

; Definitions: types (class, interface, enum, record, annotation type), methods and constructors. The same as what the ground truth (javac) counts as definitions.
; A declaration's first line is the line where its annotations and modifiers start. Doc comments lie outside the declaration node and are not included. The last line is the line of the closing brace or semicolon.
; Record components and enum constants are not definitions. The ground truth does not count them either (a component is a RecordComponent, not a definition; an enum constant is a field).
(class_declaration name: (identifier) @name) @definition.class
(interface_declaration name: (identifier) @name) @definition.interface
(enum_declaration name: (identifier) @name) @definition.enum
(record_declaration name: (identifier) @name) @definition.record
(annotation_type_declaration name: (identifier) @name) @definition.annotation
; A method records its parameter count (@arity); overloads are told apart by argument count. With varargs (T... x) it accepts one fewer argument and up.
; A receiver parameter (void f(T this)) is not an argument and is not counted. A parameter list with a syntax error leaves the count unknown.
(method_declaration name: (identifier) @name parameters: (formal_parameters) @arity) @definition.method
(formal_parameters (spread_parameter) @arity.rest)
(formal_parameters (receiver_parameter) @arity.skip)
; Parameter types written on a method (@param). Same-named methods in an ancestor and a descendant override each other only when this text is equal. A varargs parameter is @param.rest.
; Array dimensions written after the name (String args[]) are a piece of the type too. A receiver parameter (T this) is not an argument and is not captured.
(method_declaration parameters: (formal_parameters) @params)
(method_declaration parameters: (formal_parameters (formal_parameter type: (_) @param)))
(method_declaration parameters: (formal_parameters (formal_parameter dimensions: (_) @param)))
(method_declaration parameters: (formal_parameters (spread_parameter [(type_identifier) (scoped_type_identifier) (generic_type) (array_type) (integral_type) (floating_point_type) (boolean_type)] @param) @param.rest))
; An element declared in an annotation type (String value() default "") is a method to javac. It takes no arguments: its name, which has no children, is its empty parameter list (@arity, @params).
(annotation_type_element_declaration name: (identifier) @name @arity @params) @definition.method
(constructor_declaration name: (identifier) @name) @definition.constructor
; A record's compact constructor (R { ... }) is a constructor too.
(compact_constructor_declaration name: (identifier) @name) @definition.constructor

; Members: definitions directly under a type's body are that type's members. An enum has one more layer, the declarations after its constants.
; Anonymous class bodies (new T() { }) and enum constant bodies are class_body too, but what lies above them is not a definition, so they have no holder.
[(class_body) (interface_body) (annotation_type_body) (enum_body)] @members
(enum_body_declarations) @members.through
; A type that names an ancestor also has the ancestor's methods, which the engine does not read (@members.open). A call in its body stops at that type unlinked.
; Anonymous class bodies and enum constant bodies need no rule: their holder is not a definition. Annotation types have Annotation's methods.
(class_declaration superclass: (_) body: (class_body) @members.open)
(class_declaration interfaces: (_) body: (class_body) @members.open)
(interface_declaration (extends_interfaces) body: (interface_body) @members.open)
(enum_declaration interfaces: (_) body: (enum_body) @members.open)
(annotation_type_body) @members.open
; A record has compiler-made accessors and a canonical constructor the engine does not read (@members.hidden). this(...) may call that constructor, so it is not linked.
; A call in its body that does not link in this file is looked up in the record by the query, which links only methods the record declares (`inherited` in query.rs).
(record_declaration body: (class_body) @members.hidden)
(record_declaration interfaces: (_) body: (class_body) @members.open)
; A record component is a field of the record (its list holds fields, @members.fields) and has an accessor of the same name taking no arguments that returns the component's type (@field.call).
(record_declaration parameters: (formal_parameters) @members.fields)
(record_declaration parameters: (formal_parameters (formal_parameter name: (identifier) @field)))
((record_declaration parameters: (formal_parameters (formal_parameter type: [(type_identifier) @type (scoped_type_identifier) @type (generic_type . [(type_identifier) (scoped_type_identifier)] @type)] name: (identifier) @field @field.call !dimensions)))
  (#match? @type "^[\\w$.]+$"))
(record_declaration parameters: (formal_parameters (formal_parameter type: (_) @declared.type name: (identifier) @declared.field !dimensions)))
; Methods and classes declared static are members called through the type name. Constructors are also called through the type name (new T()), not an instance.
; Nested interfaces, enums, records and annotation types, and classes inside interfaces, are static even without the static keyword.
(method_declaration (modifiers "static")) @static
(class_declaration (modifiers "static")) @static
[(constructor_declaration) (compact_constructor_declaration) (interface_declaration) (enum_declaration) (record_declaration) (annotation_type_declaration)] @static
(interface_body (class_declaration) @static)
(annotation_type_body (class_declaration) @static)

; Ancestors: the superclass a class names with extends (@extends.class), the interfaces it names with implements, and the interfaces an interface names with extends (@extends).
; Members are looked up in the class chain (class, superclass, ...) first and in interfaces after that (`inherited` in query.rs).
; Type arguments are stripped (B<T> is B). Dotted names (a.b.C, Outer.Inner) are kept as written.
(class_declaration superclass: (superclass [(type_identifier) @type (scoped_type_identifier) @type (generic_type . [(type_identifier) (scoped_type_identifier)] @type)])) @extends.class
(class_declaration interfaces: (super_interfaces (type_list [(type_identifier) @type (scoped_type_identifier) @type (generic_type . [(type_identifier) (scoped_type_identifier)] @type)]))) @extends
(enum_declaration interfaces: (super_interfaces (type_list [(type_identifier) @type (scoped_type_identifier) @type (generic_type . [(type_identifier) (scoped_type_identifier)] @type)]))) @extends
(record_declaration interfaces: (super_interfaces (type_list [(type_identifier) @type (scoped_type_identifier) @type (generic_type . [(type_identifier) (scoped_type_identifier)] @type)]))) @extends
(interface_declaration (extends_interfaces (type_list [(type_identifier) @type (scoped_type_identifier) @type (generic_type . [(type_identifier) (scoped_type_identifier)] @type)]))) @extends

; Call sites. A method called by a single name (f()) is a bare call.
; From the innermost enclosing type out, the first type with a method of that name decides; the call links to its method that fits the argument count (@seek.outward, count in @arity).
(method_invocation !object name: (identifier) @name arguments: (argument_list) @arity) @reference.call @seek.outward
; Methods and variables have separate namespaces. A bare method call and the type name of a new expression are never looked up among scoped variables (@lexical.apart).
(method_invocation !object name: (identifier) @lexical.apart)
(object_creation_expression type: [(type_identifier) @lexical.apart (generic_type . (type_identifier) @lexical.apart)])
; Methods called through an object (a.f(), super.f(), T.super.f(), a.<T>f()). The key's line is the line of the name f.
(method_invocation object: (_) @_object @receiver name: (identifier) @name arguments: (argument_list) @reference.call @arity (#not-eq? @_object "this"))
; this.f() is a method of the innermost enclosing type only (@seek.this). Inside a lambda, this is still the enclosing type.
(method_invocation object: (this) name: (identifier) @name arguments: (argument_list) @reference.call @arity @seek.this)
; f() and this.f() that do not link inside this file become members of the enclosing type that names ancestors; super.f() becomes a member of the enclosing class's superclass (@inherits). The query looks in that type and its ancestors.
(method_invocation !object name: (identifier) @inherits)
(method_invocation object: (this) name: (identifier) @inherits)
(method_invocation object: (super) name: (identifier) @inherits.super)
(explicit_constructor_invocation !object constructor: (super) @inherits.super)
(method_invocation object: (identifier) (super) name: (identifier) @inherits.qualified)
; An anonymous class (new T() { }) is a type with T as its ancestor. f() and super.f() in its body become members of T. Dotted names (new a.T() { }) are not read.
(object_creation_expression type: [(type_identifier) @anonymous (generic_type . (type_identifier) @anonymous)] (class_body))
; The first statement that calls another constructor. this(...) and super(...) are bare calls; outer.super(...) through an enclosing object is not.
; this(...) is a constructor of the innermost enclosing type and links to that type (@seek.type). super(...) calls the superclass's constructor and links to that class (@inherits.super).
(explicit_constructor_invocation !object constructor: (this) @name) @reference.call @seek.type
(explicit_constructor_invocation !object constructor: (super) @name) @reference.call
(explicit_constructor_invocation object: (_) constructor: (_) @name arguments: (argument_list) @reference.call)
; new T(...). The name is the last name of the type. Type arguments (T<A>, T<>) and annotations (new @A T()) are stripped. Creating an anonymous class is a call site too.
; A type written as one name is a bare call. With type arguments the name's parent is generic_type, so that node is captured as @reference.call.
; Creation through an enclosing object (outer.new T()) is a node that does not start with new. It is not a bare call.
((object_creation_expression type: (type_identifier) @name) @reference.call (#match? @reference.call "^new"))
((object_creation_expression type: (generic_type . (type_identifier) @name) @reference.call) @_new (#match? @_new "^new"))
((object_creation_expression type: [(type_identifier) @name (generic_type . (type_identifier) @name)] arguments: (argument_list) @reference.call) @_new (#not-match? @_new "^new"))
; A type written with dots (new a.b.T(), new Outer.Inner<A>()) is not a bare call.
(object_creation_expression type: [
  (scoped_type_identifier (type_identifier) @name .)
  (generic_type (scoped_type_identifier (type_identifier) @name .))
] arguments: (argument_list) @reference.call)
; Not call sites: method references (T::f, T::new), annotations, enum constants with arguments (RED("r")) and array creation (new T[n]). No rules for them.

; Places where a type name is written (@name.type). The name there is resolved in Java's order for type names (`structure` in extract.rs).
; They are type declaration names, T in new T() and new T<A>() written as one name, and a in a.f() when the object is one name.
; a may be a variable. If this file declares a variable of that name (@name.variable), a is not read as a type (JLS 6.5.2).
(class_declaration name: (identifier) @name.type)
(interface_declaration name: (identifier) @name.type)
(enum_declaration name: (identifier) @name.type)
(record_declaration name: (identifier) @name.type)
(annotation_type_declaration name: (identifier) @name.type)
(object_creation_expression type: [(type_identifier) @name.type (generic_type . (type_identifier) @name.type)])
(method_invocation object: (identifier) @receiver @base.name @name.type name: (identifier) @name arguments: (argument_list) @reference.call @arity)
; Outer and Inner in new Outer.Inner(). The qualifier is a type or a package, never a variable (JLS 6.5.1). Inner is a member type of Outer.
(object_creation_expression
  type: [(scoped_type_identifier . (type_identifier) @receiver @base.name @name.type . (type_identifier) @name @name.type .)
         (generic_type (scoped_type_identifier . (type_identifier) @receiver @base.name @name.type . (type_identifier) @name @name.type .))]
  arguments: (argument_list) @reference.call)
; A type parameter (@generic) shadows types of the same name inside the type or method that declares it (@generic.scope).
(class_declaration type_parameters: (type_parameters (type_parameter (type_identifier) @generic))) @generic.scope
(interface_declaration type_parameters: (type_parameters (type_parameter (type_identifier) @generic))) @generic.scope
(record_declaration type_parameters: (type_parameters (type_parameter (type_identifier) @generic))) @generic.scope
(method_declaration type_parameters: (type_parameters (type_parameter (type_identifier) @generic))) @generic.scope
(constructor_declaration type_parameters: (type_parameters (type_parameter (type_identifier) @generic))) @generic.scope
; Variable names: fields, locals, parameters, catch, enhanced for, try resources, lambda parameters, patterns, enum constants.
(variable_declarator name: (identifier) @name.variable)
(formal_parameter name: (identifier) @name.variable)
(catch_formal_parameter name: (identifier) @name.variable)
(enhanced_for_statement name: (identifier) @name.variable)
(resource name: (identifier) @name.variable)
(lambda_expression parameters: (identifier) @name.variable)
(inferred_parameters (identifier) @name.variable)
(type_pattern (identifier) @name.variable)
(record_pattern_component (identifier) @name.variable)
(instanceof_expression name: (identifier) @name.variable)
(enum_constant name: (identifier) @name.variable)

; The file's package. Together with the top-level types it becomes an exported name (`type_facts` in `extract.rs`). A preceding annotation (package-info.java) is not read.
(package_declaration [(identifier) (scoped_identifier)] @package)

; Import statements: the written name, a trailing `.*`, and static.
; A Java import has no alias. The static keyword is captured in that slot (@import.alias) to tell static imports apart (`type_facts` in `extract.rs`).
(import_declaration
  "static"? @import.alias
  [(identifier) (scoped_identifier)] @import.module
  (asterisk)? @import.star)

; Scopes: type declarations (type parameters), methods and constructors (parameters, type parameters), lambdas, blocks, for, catch, try resources, switch, and if (pattern variables of the condition).
; A local variable is visible only after its declaration. The same name before it is a field (@local.after).
[(class_declaration) (interface_declaration) (enum_declaration) (record_declaration) (annotation_type_declaration)
 (method_declaration) (constructor_declaration) (compact_constructor_declaration) (lambda_expression)
 (block) (constructor_body) (for_statement) (enhanced_for_statement) (catch_clause) (try_with_resources_statement)
 (switch_block) (switch_rule) (switch_block_statement_group) (if_statement)] @local.scope
(formal_parameter name: (identifier) @local.definition)
(spread_parameter (variable_declarator name: (identifier) @local.definition))
(local_variable_declaration declarator: (variable_declarator name: (identifier) @local.definition) @local.after)
(enhanced_for_statement name: (identifier) @local.definition)
(catch_formal_parameter name: (identifier) @local.definition)
(resource name: (identifier) @local.definition)
(lambda_expression parameters: (identifier) @local.definition)
(inferred_parameters (identifier) @local.definition)
(instanceof_expression name: (identifier) @local.definition)
(type_pattern (identifier) @local.definition)
(record_pattern_component (identifier) @local.definition)
; A type parameter hides a class of the same name. A type written with that name is not read (@local.type).
(type_parameter (type_identifier) @local.definition @local.type)
; Except a type parameter with one bound (T extends B): a parameter or local typed T has B's members, so it is read as B (@bound of @bounded). T extends A & B is not read.
(type_parameter (type_identifier) @bounded (type_bound . [(type_identifier) @bound (scoped_type_identifier) @bound (generic_type . [(type_identifier) (scoped_type_identifier)] @bound)] .))

; Written types (@type of @typed). Type arguments are erased (List<Foo> is List). Dotted types (a.b.T, Outer.Inner) are kept as written.
; Arrays (Foo[], Foo x[], Foo... xs), primitive types and var are not read. A call through such a name has an unknown receiver type.
((formal_parameter type: [(type_identifier) @type (scoped_type_identifier) @type (generic_type . [(type_identifier) (scoped_type_identifier)] @type)] name: (identifier) @typed !dimensions)
  (#match? @type "^[\\w$.]+$"))
((local_variable_declaration type: [(type_identifier) @type (scoped_type_identifier) @type (generic_type . [(type_identifier) (scoped_type_identifier)] @type)] declarator: (variable_declarator name: (identifier) @typed !dimensions))
  (#match? @type "^[\\w$.]+$") (#not-eq? @type "var"))
((enhanced_for_statement type: [(type_identifier) @type (scoped_type_identifier) @type (generic_type . [(type_identifier) (scoped_type_identifier)] @type)] name: (identifier) @typed !dimensions)
  (#match? @type "^[\\w$.]+$") (#not-eq? @type "var"))
((resource type: [(type_identifier) @type (scoped_type_identifier) @type (generic_type . [(type_identifier) (scoped_type_identifier)] @type)] name: (identifier) @typed !dimensions)
  (#match? @type "^[\\w$.]+$") (#not-eq? @type "var"))
; A catch parameter is read only when it names one type. A | B is not read.
((catch_formal_parameter (catch_type . [(type_identifier) (scoped_type_identifier)] @type .) name: (identifier) @typed !dimensions)
  (#match? @type "^[\\w$.]+$"))
; var is T only when initialized with new T(...). An anonymous class (new T() { }) is not T and is not read. The argument list must be the last child, so there is no body.
((local_variable_declaration type: (type_identifier) @_var declarator: (variable_declarator name: (identifier) @typed !dimensions
   value: (object_creation_expression type: [(type_identifier) @type (scoped_type_identifier) @type (generic_type . [(type_identifier) (scoped_type_identifier)] @type)] arguments: (argument_list) .)))
  (#eq? @_var "var") (#match? @type "^[\\w$.]+$"))
; A pattern variable (o instanceof T t) is T inside the if when written directly as the if condition or joined with &&. Elsewhere its type is not read.
; In a switch, case T t is T inside that case.
((if_statement condition: (parenthesized_expression (instanceof_expression right: [(type_identifier) @type (scoped_type_identifier) @type (generic_type . [(type_identifier) (scoped_type_identifier)] @type)] name: (identifier) @typed)))
  (#match? @type "^[\\w$.]+$"))
((if_statement condition: (parenthesized_expression (binary_expression
   left: (instanceof_expression right: [(type_identifier) @type (scoped_type_identifier) @type (generic_type . [(type_identifier) (scoped_type_identifier)] @type)] name: (identifier) @typed) operator: "&&")))
  (#match? @type "^[\\w$.]+$"))
((if_statement condition: (parenthesized_expression (binary_expression operator: "&&"
   right: (instanceof_expression right: [(type_identifier) @type (scoped_type_identifier) @type (generic_type . [(type_identifier) (scoped_type_identifier)] @type)] name: (identifier) @typed))))
  (#match? @type "^[\\w$.]+$"))
((switch_label (pattern (type_pattern . [(type_identifier) @type (scoped_type_identifier) @type (generic_type . [(type_identifier) (scoped_type_identifier)] @type)] (identifier) @typed)))
  (#match? @type "^[\\w$.]+$"))

; Fields. A field whose type is not read is still written (@field only), so the walk stops at that name and does not climb to an ancestor's field of the same name. Static fields and interface constants are the same.
(field_declaration declarator: (variable_declarator name: (identifier) @field))
(constant_declaration declarator: (variable_declarator name: (identifier) @field))
((field_declaration type: [(type_identifier) @type (scoped_type_identifier) @type (generic_type . [(type_identifier) (scoped_type_identifier)] @type)] declarator: (variable_declarator name: (identifier) @field !dimensions))
  (#match? @type "^[\\w$.]+$"))
((constant_declaration type: [(type_identifier) @type (scoped_type_identifier) @type (generic_type . [(type_identifier) (scoped_type_identifier)] @type)] declarator: (variable_declarator name: (identifier) @field !dimensions))
  (#match? @type "^[\\w$.]+$"))

; Receiver chains: field access (a.b), the this of this.x, parentheses, and casts ((T) x is T, type arguments erased).
; A receiver starting with a single name (x.f(), x.y.f()) that is not bound in this file is a field of an enclosing class (@base.field). `extract.rs` finds that class.
(field_access object: (_) @hop.of field: (identifier) @hop.key) @hop
(field_access object: (this) @base.this)
((field_access object: (identifier) @base.type field: (this)) @base.at (#match? @base.type "^[\\w$.]+$"))
(method_invocation object: (identifier) @base.name @base.field)
; The T of T.super.f() is a type name, not a receiver.
(method_invocation object: (identifier) @base.field.not (super))
(field_access object: (identifier) @base.name @base.field)
(parenthesized_expression (_) @chain.of) @chain.same
((cast_expression type: [(type_identifier) @base.type (scoped_type_identifier) @base.type (generic_type . [(type_identifier) (scoped_type_identifier)] @base.type)]) @base.at
  (#match? @base.type "^[\\w$.]+$"))
; this is an instance of the directly enclosing type (@type of @this.typed). Inside an anonymous class or enum constant body it is an instance of that body and is not read (@this.scope).
(class_declaration name: (identifier) @type body: (class_body [(method_declaration) (constructor_declaration) (block)] @this.typed))
(record_declaration name: (identifier) @type body: (class_body [(method_declaration) (constructor_declaration) (compact_constructor_declaration) (block)] @this.typed))
(interface_declaration name: (identifier) @type body: (interface_body (method_declaration) @this.typed))
(enum_declaration name: (identifier) @type body: (enum_body (enum_body_declarations [(method_declaration) (constructor_declaration) (block)] @this.typed)))
(object_creation_expression (class_body) @this.scope)
(enum_constant body: (class_body) @this.scope)

; Fields: an unbound name in the body of a type that names ancestors (@members.open above) may be an ancestor's field. It is looked up in that type and never in an outer type.

; Argument types, for choosing among overloads that fit the argument count (`args` of a call, `overload.rs`). Each argument of a method call is @argument.
; A literal gives its type (@argument.is.<type>; a string or class literal is java.lang's, whatever the file names String or Class). new T(...) and (T) x give the written T (@argument.type of @argument.typed).
; A single name gives the type its declaration wrote (@argument.name): a parameter, local, enhanced-for, catch or try resource variable, or a field of an enclosing class (@declared).
; Any other argument (a call, a lambda, an operator, a parenthesized expression) has an unknown type.
(argument_list (_) @argument)
((argument_list [(decimal_integer_literal) (hex_integer_literal) (octal_integer_literal) (binary_integer_literal)] @argument.is.int) (#not-match? @argument.is.int "[lL]$"))
((argument_list [(decimal_integer_literal) (hex_integer_literal) (octal_integer_literal) (binary_integer_literal)] @argument.is.long) (#match? @argument.is.long "[lL]$"))
((argument_list (unary_expression operator: ["-" "+"] operand: [(decimal_integer_literal) (hex_integer_literal) (octal_integer_literal) (binary_integer_literal)]) @argument.is.int) (#not-match? @argument.is.int "[lL]$"))
((argument_list (unary_expression operator: ["-" "+"] operand: [(decimal_integer_literal) (hex_integer_literal) (octal_integer_literal) (binary_integer_literal)]) @argument.is.long) (#match? @argument.is.long "[lL]$"))
((argument_list [(decimal_floating_point_literal) (hex_floating_point_literal)] @argument.is.float) (#match? @argument.is.float "[fF]$"))
((argument_list [(decimal_floating_point_literal) (hex_floating_point_literal)] @argument.is.double) (#not-match? @argument.is.double "[fF]$"))
((argument_list (unary_expression operator: ["-" "+"] operand: [(decimal_floating_point_literal) (hex_floating_point_literal)]) @argument.is.float) (#match? @argument.is.float "[fF]$"))
((argument_list (unary_expression operator: ["-" "+"] operand: [(decimal_floating_point_literal) (hex_floating_point_literal)]) @argument.is.double) (#not-match? @argument.is.double "[fF]$"))
(argument_list [(true) (false)] @argument.is.boolean)
(argument_list (character_literal) @argument.is.char)
(argument_list (string_literal) @argument.is.java.lang.String)
(argument_list (class_literal) @argument.is.java.lang.Class)
(argument_list (null_literal) @argument.is.null)
; An anonymous class (new T() { }) is a subtype of T and of nothing else T is not, so it chooses like T.
(argument_list (object_creation_expression type: (_) @argument.type) @argument.typed)
(argument_list (cast_expression type: (_) @argument.type) @argument.typed)
(argument_list (identifier) @argument.name)
(argument_list [(lambda_expression) (method_reference)] @argument.is._func)
(argument_list (instanceof_expression) @argument.is.boolean)
; Declared types of names, as written (primitives, arrays and type arguments too). A varargs parameter (T... x) is T[] (@declared.rest). Dimensions written after the name (int x[]) are not read.
; Fields are @declared.field: found from the enclosing class (`field_of` in extract.rs), not by scope.
(formal_parameter type: (_) @declared.type name: (identifier) @declared !dimensions)
(spread_parameter [(type_identifier) (scoped_type_identifier) (generic_type) (array_type) (integral_type) (floating_point_type) (boolean_type)] @declared.type (variable_declarator name: (identifier) @declared.rest !dimensions))
((local_variable_declaration type: (_) @declared.type declarator: (variable_declarator name: (identifier) @declared !dimensions)) (#not-eq? @declared.type "var"))
((enhanced_for_statement type: (_) @declared.type name: (identifier) @declared !dimensions) (#not-eq? @declared.type "var"))
(catch_formal_parameter (catch_type . (_) @declared.type .) name: (identifier) @declared !dimensions)
((resource type: (_) @declared.type name: (identifier) @declared !dimensions) (#not-eq? @declared.type "var"))
((local_variable_declaration type: (type_identifier) @_var declarator: (variable_declarator name: (identifier) @declared !dimensions value: (object_creation_expression type: (_) @declared.type)))
  (#eq? @_var "var"))
(instanceof_expression right: (_) @declared.type name: (identifier) @declared)
(type_pattern . (_) @declared.type (identifier) @declared)
(field_declaration type: (_) @declared.type declarator: (variable_declarator name: (identifier) @declared.field !dimensions))
(constant_declaration type: (_) @declared.type declarator: (variable_declarator name: (identifier) @declared.field !dimensions))
; A type variable stands for its first bound (@bound.first of @bound.of), or Object without one (JLS 4.6). Its scope is the declaration that declares it (@generic.scope above).
(type_parameter (type_identifier) @bound.of (type_bound . (_) @bound.first))
; A method's access (JLS 6.6.1): private is seen only inside its top-level class, protected and package access (no access modifier in a class or enum body) inside the package.
(method_declaration (modifiers "private")) @access.private
(method_declaration (modifiers "protected")) @access.protected
; Without modifiers the method's first named child is its type parameters or its type (`modifiers` is not a field, so `!modifiers` cannot say it).
(class_body (method_declaration . [(type_parameters) type: (_)]) @access.package)
(enum_body_declarations (method_declaration . [(type_parameters) type: (_)]) @access.package)
(class_body (method_declaration (modifiers) @_modifiers) @access.package (#not-match? @_modifiers "(^|[ \t\n])(public|protected|private)([ \t\n]|$)"))
(enum_body_declarations (method_declaration (modifiers) @_modifiers) @access.package (#not-match? @_modifiers "(^|[ \t\n])(public|protected|private)([ \t\n]|$)"))

; Returned values. A method returns the type written before its name (@returns), with type arguments erased (Flowable<T> is Flowable). Arrays and void are not read.
; A type parameter (<T> T f(), T of the class) is a different type at each call and is dropped (`structure` in extract.rs), as are same-named methods of one type returning different types.
; A call whose object is another call (g().f(), x.g().f()) looks f up in the type the definition g links to returns. That definition is the one Java's rules choose (`inherited` in query.rs).
; An annotation type element returns its type the same way (Class<?> value()).
(([(method_declaration type: [(type_identifier) @type (scoped_type_identifier) @type (generic_type . [(type_identifier) (scoped_type_identifier)] @type)] !dimensions)
   (annotation_type_element_declaration type: [(type_identifier) @type (scoped_type_identifier) @type (generic_type . [(type_identifier) (scoped_type_identifier)] @type)] !dimensions)] @returns)
  (#match? @type "^[\\w$.]+$"))
; A primitive return type is kept too: a call's value used as an argument then has that type when choosing among overloads (assertTrue(x.isEmpty()), `overload.rs`).
; No member is looked up in it; a walk that reaches it stops there.
([(method_declaration type: [(integral_type) (floating_point_type) (boolean_type)] @type !dimensions)
  (annotation_type_element_declaration type: [(integral_type) (floating_point_type) (boolean_type)] @type !dimensions)] @returns)
(method_invocation name: (identifier) @chain.name) @chain.call
; new T(...) is a T. An anonymous class (new T() { }) is a T too unless its body declares the called method (`extract.rs` filters overrides).
((object_creation_expression type: [(type_identifier) @base.new (generic_type . (type_identifier) @base.new)] arguments: (argument_list)) @base.at (#match? @base.at "^new"))
; var x = <call> is what that call returns.
((local_variable_declaration type: (type_identifier) @_var declarator: (variable_declarator name: (identifier) @valued !dimensions value: (method_invocation) @value))
  (#eq? @_var "var"))
