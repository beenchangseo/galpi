; JavaScript 문법에만 있는 마디다. TypeScript 문법은 같은 것을 다른 이름으로 부른다(typescript.scm).

; 클래스 속성에 담은 함수는 메서드로 읽는다.
(field_definition
  property: (property_identifier) @name
  value: [(arrow_function) (function_expression)]) @definition.method

(field_definition) @this.scope
(field_definition "static") @static

; 변수에 바로 담은 객체의 함수는 그 변수의 멤버다. 변수 이름에서 바로 부른다.
(variable_declarator value: (object) @members.static)

; 적힌 타입. JavaScript 에는 타입을 적는 자리가 없다. new T() 로 담은 값의 T 와 extends 에 적은 이름만 읽는다(typescript.scm).
(variable_declarator name: (identifier) @typed value: (new_expression constructor: (identifier) @type))
; 함수가 돌려준 값을 담은 변수. 타입은 부른 함수가 돌려주는 타입이다(javascript.scm 의 "돌려주는 값").
(variable_declarator name: (identifier) @valued value: (_) @value)
; 속성은 타입을 읽지 못해도 이름을 적어 둔다. 그 이름의 멤버를 조상에서 찾지 않으려는 것이다.
(field_definition property: (property_identifier) @field)
(field_definition property: (property_identifier) @field value: (new_expression constructor: (identifier) @type))
; 함수가 돌려준 값을 담은 속성. 같은 클래스 안의 this.x.f() 는 그 값을 낸 호출을 거친다.
(field_definition property: (property_identifier) @valued value: (_) @value)
(field_definition value: (identifier) @base.name)
; 배열의 원소를 하나씩 받는 내장 메서드에 넘긴 함수의 첫 매개변수는 그 배열의 원소다(typescript.scm 과 같다).
(call_expression
  function: (member_expression object: (_) @value property: (property_identifier) @_each)
  arguments: (arguments . [
    (arrow_function parameters: (formal_parameters . (identifier) @valued.element))
    (arrow_function parameter: (identifier) @valued.element)
    (function_expression parameters: (formal_parameters . (identifier) @valued.element))])
  (#any-of? @_each "forEach" "map" "filter" "find" "findLast" "some" "every" "flatMap" "findIndex" "findLastIndex"))
[(class_declaration (class_heritage (identifier) @type)) (class (class_heritage (identifier) @type))] @extends
