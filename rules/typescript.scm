; TypeScript 에만 있는 선언이다.

(function_signature name: (identifier) @local.declaration)
(abstract_class_declaration name: (type_identifier) @local.declaration)

(type_alias_declaration name: (type_identifier) @name) @definition.type
; 값 없이 선언만 한 변수(declare const x: T)도 파일 맨 바깥의 변수다(javascript.scm 의 "파일 맨 바깥의 변수").
(program [
  (ambient_declaration [
    (lexical_declaration (variable_declarator name: (identifier) @name) @definition.variable)
    (variable_declaration (variable_declarator name: (identifier) @name) @definition.variable)
  ])
  (export_statement declaration: (ambient_declaration [
    (lexical_declaration (variable_declarator name: (identifier) @name) @definition.variable)
    (variable_declaration (variable_declarator name: (identifier) @name) @definition.variable)
  ]))
])
(enum_declaration name: (identifier) @name) @definition.enum

; 클래스 속성에 담은 함수는 메서드로 읽는다. JavaScript 문법은 같은 마디를 다른 이름으로 부른다(javascript-only.scm).
(public_field_definition
  name: (property_identifier) @name
  value: [(arrow_function) (function_expression)]) @definition.method

(public_field_definition) @this.scope
(public_field_definition "static") @static
; 오버로드를 적은 선언(몸통 없는 메서드)도 static 이면 클래스 이름에서 부른다.
(method_signature "static") @static

; this 의 타입을 매개변수로 적은 함수 안에서는 this 가 그 타입이다. 클래스의 멤버로 잇지 않는다. 이름 하나로 적었으면 그 타입의 멤버로 잇는다.
[
  (method_definition parameters: (formal_parameters (required_parameter pattern: (this))))
  (function_declaration parameters: (formal_parameters (required_parameter pattern: (this))))
  (function_expression parameters: (formal_parameters (required_parameter pattern: (this))))
] @this.typed
[
  (method_definition parameters: (formal_parameters (required_parameter pattern: (this) type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (function_declaration parameters: (formal_parameters (required_parameter pattern: (this) type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (function_expression parameters: (formal_parameters (required_parameter pattern: (this) type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
] @this.typed

; 변수에 바로 담은 객체의 함수는 그 변수의 멤버다. 변수 이름에서 바로 부른다.
; 변수에 타입을 적었으면 멤버는 그 타입이 정한다. 객체의 함수로 잇지 않는다.
(variable_declarator !type value: (object) @members.static)

; 타입에 적은 매개변수 이름은 그 타입 안에만 묶인다. 범위로 두지 않으면 바깥에 묶여 같은 이름의 호출을 가린다.
[
  (function_type)
  (constructor_type)
  (function_signature)
  (method_signature)
  (abstract_method_signature)
  (call_signature)
  (construct_signature)
] @local.scope

; 인터페이스에 적은 메서드는 그 인터페이스의 멤버다.
(interface_body) @members

; 적힌 타입. 이름 하나로 적은 타입(T, T<..>)만 읽는다. 타입을 적지 않았으면 new T() 로 담은 값의 T 다.
; T | null, T | undefined, T | null | undefined 도 T 로 읽는다. 그 값에서 부를 수 있는 멤버는 T 의 것뿐이다. 이 규칙 파일의 타입 자리는 모두 같다.
; 그 밖의 묶음, 배열, 함수 타입, 이름 공간을 거친 이름(ns.T)은 읽지 않는다.
; @typed 는 변수와 매개변수, @field 는 클래스의 속성(필드, 생성자 매개변수 속성), @extends 는 조상을 적은 클래스나 인터페이스다.
; 속성은 타입을 읽지 못해도 이름을 적어 둔다. 그 이름의 멤버를 조상에서 찾지 않으려는 것이다.
; 인터페이스의 속성은 인터페이스 몸통에 바로 든 것만 읽는다. 매개변수나 속성의 타입에 적은 객체 타입({ a: T })의 속성은 그 클래스나 인터페이스의 것이 아니다.
(public_field_definition name: (property_identifier) @field)
(interface_body (property_signature name: (property_identifier) @field))
(required_parameter [(accessibility_modifier) "readonly"] pattern: (identifier) @field)
(variable_declarator name: (identifier) @typed
  type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
(variable_declarator name: (identifier) @typed !type value: (new_expression constructor: (identifier) @type))
; 배열(T[], readonly T[])로 적은 속성과 이름. 원소의 타입 T 를 적는다. 속성이면 이름 뒤에 [] 를 붙인 속성으로 적어
; 배열 자체의 멤버(push, map)를 부른 호출과 섞지 않는다. this.x[i].f() 와 xs[i].f() 가 원소의 멤버를 부른다(javascript.scm).
(public_field_definition name: (property_identifier) @element type: (type_annotation [(array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]) (readonly_type (array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)])) (union_type [(array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]) (readonly_type (array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]))] (literal_type [(null) (undefined)]))]))
(interface_body (property_signature name: (property_identifier) @element type: (type_annotation [(array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]) (readonly_type (array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)])) (union_type [(array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]) (readonly_type (array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]))] (literal_type [(null) (undefined)]))])))
(variable_declarator name: (identifier) @element.typed type: (type_annotation [(array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]) (readonly_type (array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)])) (union_type [(array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]) (readonly_type (array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]))] (literal_type [(null) (undefined)]))]))
(required_parameter pattern: (identifier) @element.typed type: (type_annotation [(array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]) (readonly_type (array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)])) (union_type [(array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]) (readonly_type (array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]))] (literal_type [(null) (undefined)]))]))
(optional_parameter pattern: (identifier) @element.typed type: (type_annotation [(array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]) (readonly_type (array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)])) (union_type [(array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]) (readonly_type (array_type [(type_identifier) @type (generic_type name: (type_identifier) @type)]))] (literal_type [(null) (undefined)]))]))
; 함수 타입으로 적은 속성(page: () => T)을 부른 값은 T 다. 속성 이름 뒤에 () 를 붙인 속성으로 적는다(src/query.rs).
(interface_body (property_signature name: (property_identifier) @field.call type: (type_annotation (function_type return_type: [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
(public_field_definition name: (property_identifier) @field.call type: (type_annotation (function_type return_type: [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))])))
; `x as T` 로 담은 변수의 타입은 T 다.
(variable_declarator name: (identifier) @typed !type
  value: (as_expression [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))] .))
; 함수 타입을 적은 변수에 담은 함수(const t: F = (a, b) => ..)의 매개변수는 타입을 적지 않았으면 F 의 같은 자리 매개변수의 타입이다.
; 함수 타입 별칭의 매개변수 타입은 별칭의 속성처럼 적고, 이름은 자리 번호(0, 1, ..)다.
(variable_declarator
  type: (type_annotation [(type_identifier) @context (generic_type name: (type_identifier) @context)])
  value: [(arrow_function parameters: (formal_parameters [(required_parameter pattern: (identifier) @context.param !type) (optional_parameter pattern: (identifier) @context.param !type)]))
          (arrow_function parameter: (identifier) @context.param)
          (function_expression parameters: (formal_parameters [(required_parameter pattern: (identifier) @context.param !type) (optional_parameter pattern: (identifier) @context.param !type)]))])
(type_alias_declaration
  value: (function_type parameters: (formal_parameters
    [(required_parameter type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))])) (optional_parameter type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))] @parameter))) @parameters
; 함수 타입 별칭(type F = (..) => R)은 그 함수가 돌려주는 타입 R 을 조상처럼 적는다. F 로 적은 값의 멤버를 부르는 코드는 없고,
; F 를 거쳐 멤버를 찾는 것은 그 함수를 부른 값(createApp(App).mount())뿐이다. 이름을 그대로 다시 적은 별칭(type F = T)도 T 다.
(type_alias_declaration
  value: [(type_identifier) @type (generic_type name: (type_identifier) @type)
          (function_type return_type: [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))])]) @extends
; 타입을 적지 않고 값을 담은 변수. 그 이름은 담은 값과 같다(javascript.scm 의 "대상의 사슬").
; 값이 함수가 돌려준 값이면 타입은 부른 함수가 돌려주는 타입이다(javascript.scm 의 "돌려주는 값").
(variable_declarator name: (identifier) @valued !type value: (_) @value)
; 타입을 적지 않고 값을 담은 속성. 같은 클래스 안의 this.x.f() 는 그 값을 거친다.
(public_field_definition name: (property_identifier) @valued !type value: (_) @value)
(public_field_definition value: (identifier) @base.name)
; 배열의 원소를 하나씩 받는 내장 메서드에 넘긴 함수의 첫 매개변수는 타입을 적지 않았으면 그 배열의 원소다.
; 배열로 적은 것(T[])에서만 원소의 타입을 찾으므로, 같은 이름의 메서드를 가진 다른 타입(Map, Set)에서는 이어지지 않는다.
(call_expression
  function: (member_expression object: (_) @value property: (property_identifier) @_each)
  arguments: (arguments . [
    (arrow_function parameters: (formal_parameters . (required_parameter pattern: (identifier) @valued.element !type)))
    (arrow_function parameter: (identifier) @valued.element)
    (function_expression parameters: (formal_parameters . (required_parameter pattern: (identifier) @valued.element !type)))])
  (#any-of? @_each "forEach" "map" "filter" "find" "findLast" "some" "every" "flatMap" "findIndex" "findLastIndex"))
; 함수와 메서드에 적힌 반환 타입. Promise<T> 는 T 로 읽는다. 멤버를 첫 타입 인자에서 그대로 가져오는 내장 타입(Pick<T, K>, Readonly<T> 등)도 T 로 읽는다.
; 반환 타입을 적었으면 이름 하나가 아니어도 몸통의 return 은 보지 않는다.
; 마디 종류를 적어 둔다. 종류를 정하지 않은 꼴((_ ..))로 쓰면 처음 색인이 약 9% 느렸다(outline, nest).
[
  (function_declaration return_type: (_))
  (function_expression return_type: (_))
  (arrow_function return_type: (_))
  (method_definition return_type: (_))
  (generator_function return_type: (_))
  (generator_function_declaration return_type: (_))
  (function_signature return_type: (_))
  (method_signature return_type: (_))
  (abstract_method_signature return_type: (_))
] @returns.written
([
  (function_declaration return_type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
  (function_expression return_type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
  (arrow_function return_type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
  (method_definition return_type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
  (generator_function return_type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
  (generator_function_declaration return_type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
  (function_signature return_type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
  (method_signature return_type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
  (abstract_method_signature return_type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
] @returns
  (#not-any-of? @type "Promise" "Pick" "Omit" "Partial" "Required" "Readonly" "NonNullable" "Awaited"))
([
  (function_declaration return_type: (type_annotation (generic_type name: (type_identifier) @wrap type_arguments: (type_arguments . [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (function_expression return_type: (type_annotation (generic_type name: (type_identifier) @wrap type_arguments: (type_arguments . [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (arrow_function return_type: (type_annotation (generic_type name: (type_identifier) @wrap type_arguments: (type_arguments . [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (method_definition return_type: (type_annotation (generic_type name: (type_identifier) @wrap type_arguments: (type_arguments . [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (generator_function return_type: (type_annotation (generic_type name: (type_identifier) @wrap type_arguments: (type_arguments . [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (generator_function_declaration return_type: (type_annotation (generic_type name: (type_identifier) @wrap type_arguments: (type_arguments . [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (function_signature return_type: (type_annotation (generic_type name: (type_identifier) @wrap type_arguments: (type_arguments . [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (method_signature return_type: (type_annotation (generic_type name: (type_identifier) @wrap type_arguments: (type_arguments . [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
  (abstract_method_signature return_type: (type_annotation (generic_type name: (type_identifier) @wrap type_arguments: (type_arguments . [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))))
] @returns
  (#any-of? @wrap "Promise" "Pick" "Omit" "Partial" "Required" "Readonly" "NonNullable" "Awaited"))
; 반환 타입을 this 로 적으면 그 클래스의 인스턴스다(javascript.scm 의 return this 와 같다).
[
  (function_declaration return_type: (type_annotation (this_type) @type))
  (function_expression return_type: (type_annotation (this_type) @type))
  (arrow_function return_type: (type_annotation (this_type) @type))
  (method_definition return_type: (type_annotation (this_type) @type))
  (generator_function return_type: (type_annotation (this_type) @type))
  (generator_function_declaration return_type: (type_annotation (this_type) @type))
  (function_signature return_type: (type_annotation (this_type) @type))
  (method_signature return_type: (type_annotation (this_type) @type))
  (abstract_method_signature return_type: (type_annotation (this_type) @type))
] @returns
; 첫 인자와 같은 타입을 돌려주는 함수(add<T>(o: T): T). 돌려주는 타입은 부른 곳의 첫 인자가 정한다(javascript.scm 의 "첫 인자의 타입").
([
  (function_declaration type_parameters: (type_parameters (type_parameter name: (type_identifier) @passes.of))
    parameters: (formal_parameters . (required_parameter type: (type_annotation (type_identifier) @passes.first)))
    return_type: (type_annotation (type_identifier) @passes.gives))
  (function_expression type_parameters: (type_parameters (type_parameter name: (type_identifier) @passes.of))
    parameters: (formal_parameters . (required_parameter type: (type_annotation (type_identifier) @passes.first)))
    return_type: (type_annotation (type_identifier) @passes.gives))
  (arrow_function type_parameters: (type_parameters (type_parameter name: (type_identifier) @passes.of))
    parameters: (formal_parameters . (required_parameter type: (type_annotation (type_identifier) @passes.first)))
    return_type: (type_annotation (type_identifier) @passes.gives))
  (method_definition type_parameters: (type_parameters (type_parameter name: (type_identifier) @passes.of))
    parameters: (formal_parameters . (required_parameter type: (type_annotation (type_identifier) @passes.first)))
    return_type: (type_annotation (type_identifier) @passes.gives))
  (function_signature type_parameters: (type_parameters (type_parameter name: (type_identifier) @passes.of))
    parameters: (formal_parameters . (required_parameter type: (type_annotation (type_identifier) @passes.first)))
    return_type: (type_annotation (type_identifier) @passes.gives))
  (method_signature type_parameters: (type_parameters (type_parameter name: (type_identifier) @passes.of))
    parameters: (formal_parameters . (required_parameter type: (type_annotation (type_identifier) @passes.first)))
    return_type: (type_annotation (type_identifier) @passes.gives))
  (abstract_method_signature type_parameters: (type_parameters (type_parameter name: (type_identifier) @passes.of))
    parameters: (formal_parameters . (required_parameter type: (type_annotation (type_identifier) @passes.first)))
    return_type: (type_annotation (type_identifier) @passes.gives))
] @passes
  (#eq? @passes.of @passes.first) (#eq? @passes.first @passes.gives))
; await f<T>(x) 와 !f<T>(x) 를 문법 분석기는 (await f)<T>(x) 로 읽는다. 타입 인자가 붙었으면 f 를 부른 것이다.
(call_expression
  function: [(await_expression (identifier) @name) (unary_expression argument: (identifier) @name)] @reference.call
  type_arguments: (_))
(call_expression
  function: [
    (await_expression (member_expression object: (_) @receiver property: (property_identifier) @name))
    (unary_expression argument: (member_expression object: (_) @receiver property: (property_identifier) @name))
  ]
  type_arguments: (_)
  arguments: (_) @reference.call)
; x as T 의 값은 T 의 인스턴스고, x as typeof C 의 값은 C 자체다(javascript.scm 의 "대상의 사슬"의 처음).
(as_expression [(type_identifier) @base.type (generic_type name: (type_identifier) @base.type)] .) @base.at
(as_expression (type_query (identifier) @base.name) .) @base.at
; x!, f()! 의 ! 는 값을 바꾸지 않는다(javascript.scm 의 "값을 낸 호출"과 "대상의 사슬").
(non_null_expression (_) @chain.of) @chain.same
(non_null_expression (this) @base.this)
(non_null_expression (identifier) @base.name)
; 문법 라이브러리는 a && b!.f() 를 (a && b)!.f() 로 읽는다. TypeScript 에서는 b!.f() 다. 괄호로 묶은 식은 parenthesized_expression 이라 걸리지 않는다.
(non_null_expression (binary_expression right: (identifier) @base.name) @base.at)
; 타입 매개변수. 그 이름을 돌려주는 함수는 부른 곳마다 타입이 다르므로 따라가지 않는다.
[
  (class_declaration type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (abstract_class_declaration type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (class type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (interface_declaration type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (type_alias_declaration type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (function_declaration type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (function_expression type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (arrow_function type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (method_definition type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (generator_function type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (generator_function_declaration type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (function_signature type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (method_signature type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
  (abstract_method_signature type_parameters: (type_parameters (type_parameter name: (type_identifier) @generic)))
] @generic.scope
; 타입을 적은 매개변수를 나눠 담은 이름(function f({ a }: Props)). 그 이름은 그 타입의 같은 이름 속성이다(javascript.scm 의 "값을 나눠 담은 이름").
(required_parameter pattern: (object_pattern (shorthand_property_identifier_pattern) @split) type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
(required_parameter pattern: (object_pattern (pair_pattern key: (property_identifier) @split.key value: (identifier) @split)) type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
(required_parameter pattern: (identifier) @typed
  type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
(optional_parameter pattern: (identifier) @typed
  type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
(public_field_definition name: (property_identifier) @field
  type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
(public_field_definition name: (property_identifier) @field !type value: (new_expression constructor: (identifier) @type))
(interface_body (property_signature name: (property_identifier) @field
  type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))])))
(required_parameter [(accessibility_modifier) "readonly"] pattern: (identifier) @field
  type: (type_annotation [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))]))
[
  (class_declaration (class_heritage (extends_clause value: (identifier) @type)))
  (abstract_class_declaration (class_heritage (extends_clause value: (identifier) @type)))
  (class (class_heritage (extends_clause value: (identifier) @type)))
] @extends
(interface_declaration
  (extends_type_clause type: [(type_identifier) @type (generic_type name: (type_identifier) @type) (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (union_type (union_type [(type_identifier) @type (generic_type name: (type_identifier) @type)] (literal_type [(null) (undefined)])) (literal_type [(null) (undefined)]))])) @extends
