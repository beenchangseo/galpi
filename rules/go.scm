; Go 의 패키지 이름, 정의, 범위, 호출하는 곳, import 문을 읽는 규칙이다. 문법 라이브러리가 싣고 있는 규칙은 쓰지 않는다.
; 호출하는 곳을 세는 계약은 measure/truth-go/main.go 머리에 있다. 이 규칙은 그 계약과 같은 자리를 같은 열쇠로 적는다.
; 계약의 자리 가운데 매개변수나 지역 변수에 든 값을 부른 것은 범위 규칙이 가려내고, 엔진이 남기지 않는다.
; 적힌 타입은 리시버, 매개변수, 함수 안에서 선언한 변수의 것을 읽는다(@typed). 함수와 메서드가 돌려주는 첫 값의 타입도 읽는다(@returns).
; 호출 하나로 선언한 변수(@valued)와 호출이 돌려준 값을 바로 거친 호출(f().m())은 그 호출이 이어진 정의의 반환 타입을 따른다.
; 이름 붙인 구조체의 필드에 적힌 타입도 읽는다(@field). 필드를 거친 호출(s.f.m())은 s 의 타입에서 그 필드의 타입으로 간다.
; 끼워 넣은 타입은 조상으로 적는다. 타입에 없는 메서드는 끼워 넣은 타입에서 찾는다.
; 구조체에 끼워 넣은 타입은 구조체보다 한 겹 깊은 조상이다(@extends.nested). 메서드는 가장 얕은 곳에 꼭 하나 있을 때만 그것이다.
; 패키지 맨 바깥의 변수에 적힌 타입도 읽는다. 그 변수를 거친 호출은 같은 파일, 같은 패키지의 다른 파일, 다른 패키지(p.X.m())에서 따라간다.
; 그 밖의 값(range 변수, 원소)을 거친 호출은 어느 정의로도 이어지지 않는다.
; 패키지 이름을 거친 호출은 색인이 그 이름으로 가져온 폴더에서 찾아 잇는다.
; 패턴의 뿌리는 source_file 이나 statement_list 에 두지 않는다. 그 안의 마디를 지날 때마다 값이 들어 색인이 느려진다. 아래 마디에서 시작하고 부모는 (#has-parent? @캡처 "종류") 로 적는다.

; 패키지 이름. 같은 폴더에서 이 이름이 같은 파일들이 한 패키지다.
(package_clause (package_identifier) @package)

; 정의. 함수와 메서드는 func 부터 몸통 끝까지다. 밑줄 하나(_)로 적은 것은 이름이 아니라서 어느 정의에서도 뺀다.
((function_declaration name: (identifier) @name) @definition.function (#not-eq? @name "_"))
; 메서드의 주인은 리시버에 적은 타입의 이름이다. 포인터(*T)와 타입 인자(T[K])는 벗긴다. 읽지 못한 꼴이면 주인 없이 적는다.
((method_declaration
  receiver: (parameter_list (parameter_declaration type: [
    (type_identifier) @member.of
    (pointer_type (type_identifier) @member.of)
    (generic_type type: (type_identifier) @member.of)
    (pointer_type (generic_type type: (type_identifier) @member.of))
  ])?)
  name: (field_identifier) @name) @definition.method (#not-eq? @name "_"))
; 인터페이스에 적힌 메서드. 이름 붙인 인터페이스의 것은 그 타입 이름이 주인이다.
(type_spec name: (type_identifier) @member.of type: (interface_type (method_elem name: (field_identifier) @name) @definition.method))
; 이름 없는 인터페이스(매개변수나 필드의 타입으로 바로 적은 것)의 메서드는 주인의 이름이 없다. 위와 겹치면 주인을 적은 쪽이 남는다.
(method_elem name: (field_identifier) @name) @definition.method

; 이름 붙인 타입. 괄호로 묶지 않은 선언은 type 이 선 줄부터고, 묶은 선언은 그 안의 한 줄씩이다.
((type_declaration (type_spec name: (type_identifier) @name type: (interface_type))) @definition.interface (#not-match? @definition.interface "^type\\s*\\(") (#not-eq? @name "_"))
((type_declaration (type_spec name: (type_identifier) @name type: (_) @_of)) @definition.type (#not-match? @definition.type "^type\\s*\\(") (#not-match? @_of "^interface\\b") (#not-eq? @name "_"))
((type_declaration (type_alias name: (type_identifier) @name)) @definition.type (#not-match? @definition.type "^type\\s*\\(") (#not-eq? @name "_"))
((type_declaration "(" (type_spec name: (type_identifier) @name type: (interface_type)) @definition.interface) (#not-eq? @name "_"))
((type_declaration "(" (type_spec name: (type_identifier) @name type: (_) @_of) @definition.type) (#not-match? @_of "^interface\\b") (#not-eq? @name "_"))
((type_declaration "(" (type_alias name: (type_identifier) @name) @definition.type) (#not-eq? @name "_"))

; 패키지 맨 바깥의 변수. 한 줄에 이름이 여럿이면 이름마다 정의다. 상수는 부를 수 없어 적지 않는다.
((var_declaration (var_spec name: (identifier) @name)) @definition.variable @_in (#not-eq? @name "_") (#has-parent? @_in "source_file"))
((var_declaration (var_spec_list (var_spec name: (identifier) @name) @definition.variable)) @_in (#not-eq? @name "_") (#has-parent? @_in "source_file"))
; 함수 리터럴을 바로 담은 변수는 함수다. 함수 안의 변수는 이것만 정의다.
((var_declaration (var_spec name: (identifier) @name value: (expression_list . (func_literal) .))) @definition.function (#not-eq? @name "_"))
((var_spec_list (var_spec name: (identifier) @name value: (expression_list . (func_literal) .)) @definition.function) (#not-eq? @name "_"))
(short_var_declaration left: (expression_list . (identifier) @name .) right: (expression_list . (func_literal) .)) @definition.function
; 이름 둘에 값 둘을 담은 것(a, b := func() {}, func() {})은 자리가 같은 것끼리 짝이다. 셋부터는 읽지 않는다.
((short_var_declaration left: (expression_list . (identifier) @name . (_) .) right: (expression_list . (func_literal) . (_) .)) @definition.function (#not-eq? @name "_"))
((short_var_declaration left: (expression_list . (_) . (identifier) @name .) right: (expression_list . (_) . (func_literal) .)) @definition.function (#not-eq? @name "_"))

; 범위. 함수, 메서드, 함수 리터럴, 블록, if, for, switch, select 와 그 case 다. case 는 중괄호가 없어도 저마다 블록이다.
; 타입 선언, 함수 타입, 인터페이스에 적힌 메서드도 범위로 둔다. 거기 적은 타입 매개변수와 매개변수 이름은 그 밖에서 보이지 않는다.
[(function_declaration) (method_declaration) (func_literal)
 (if_statement) (for_statement) (expression_switch_statement) (type_switch_statement) (select_statement)
 (expression_case) (type_case) (default_case) (communication_case)
 (type_spec) (type_alias) (function_type) (method_elem)] @local.scope
; 함수의 몸통은 따로 범위가 아니다. 매개변수, 리시버, 이름 붙인 결과와 몸통 맨 바깥의 이름은 한 범위에 있다.
; 몸통 맨 바깥에서 := 의 왼쪽에 다시 적은 매개변수(x, err := f())는 새 변수가 아니라 그 매개변수고, 타입도 매개변수에 적힌 그대로다.
; 따로 범위로 두면 그 뒤의 x 가 f 가 돌려준 타입의 새 변수로 읽힌다.
((block) @local.scope @_in (#has-parent? @_in "statement_list"))
(labeled_statement (block) @local.scope)
(if_statement consequence: (block) @local.scope)
(if_statement alternative: (block) @local.scope)
(for_statement body: (block) @local.scope)

; 선언한 이름은 그 선언을 감싼 범위에 묶인다. 파일 맨 바깥이면 패키지의 이름이다. 메서드는 이름만으로 부르지 못하므로 묶지 않는다.
(function_declaration name: (identifier) @local.declaration)
(type_spec name: (type_identifier) @local.declaration @local.type)
(type_alias name: (type_identifier) @local.declaration @local.type)
; var 와 const 는 적힌 자리의 범위에 묶인다. 파일 맨 바깥에서도, 함수 안에서도 같다.
(var_spec name: (identifier) @local.definition)
(const_spec name: (identifier) @local.definition)
; 함수 안에서 선언한 변수와 상수는 그 선언(한 줄의 var, const, :=)이 끝난 뒤부터 그 블록 끝까지 보인다. 패키지 맨 바깥의 것은 어디서나 보인다.
; 선언 안이나 그 앞에서 같은 이름을 쓰면 바깥의 이름이다. x := x() 의 오른쪽 x, x := func() { x() } 안의 x, log := log.New() 의 log 가 그렇다.
; 매개변수, 리시버, 이름 붙인 결과, 타입 매개변수는 함수 어디서나 보인다.
((var_declaration (var_spec name: (identifier) @local.definition) @local.after) @_in (#has-parent? @_in "statement_list"))
((var_declaration (var_spec_list (var_spec name: (identifier) @local.definition) @local.after)) @_in (#has-parent? @_in "statement_list"))
((const_declaration (const_spec name: (identifier) @local.definition) @local.after) @_in (#has-parent? @_in "statement_list"))
; ponytail: 함수 안에서 선언한 타입은 그 블록 어디서나 보인다고 본다. Go 에서는 타입 이름이 적힌 자리부터다. 이름표를 붙인 var, const 선언(L: var x = 1)도 블록 어디서나 보인다고 본다.
;   그런 코드가 재는 저장소에 보이면 그 꼴에도 @local.after 를 건다.
;   몸통 맨 바깥에서 선언한 타입은 매개변수와 결과에 적은 같은 이름도 가린다(func f(x T) { type T struct{} }). Go 에서는 그 자리의 T 가 패키지의 타입이다. 그 타입은 읽지 않을 뿐 잘못 잇지 않는다.
; 값을 받아 묶는 이름. 놓치면 그 이름을 부른 호출을 이름이 같은 패키지의 함수로 잘못 잇는다.
; 매개변수, 리시버, 이름 붙인 결과는 문법에서 모두 같은 마디다.
(parameter_declaration name: (identifier) @local.definition)
(variadic_parameter_declaration name: (identifier) @local.definition)
(type_parameter_declaration name: (identifier) @local.definition @local.type)
; 리시버의 타입에 적은 타입 인자(func (b *Box[T]) Get())는 그 메서드의 타입 매개변수다.
(method_declaration receiver: (parameter_list (parameter_declaration type: [
  (generic_type type_arguments: (type_arguments (type_elem (type_identifier) @local.definition @local.type)))
  (pointer_type (generic_type type_arguments: (type_arguments (type_elem (type_identifier) @local.definition @local.type))))
])))
(short_var_declaration left: (expression_list (identifier) @local.definition)) @local.after
; range 와 받는 문(case v := <-ch)은 := 로 적었을 때만 새 이름이다. = 는 이미 있는 변수에 담는다. 오른쪽에 적은 식은 새 이름을 보지 못한다.
(range_clause left: (expression_list (identifier) @local.definition) ":=") @local.after
(receive_statement left: (expression_list (identifier) @local.definition) ":=") @local.after
; 타입 스위치가 받는 이름(switch v := x.(type)). 타입을 묻는 식 x 는 새 이름을 보지 못한다.
(type_switch_statement alias: (expression_list (identifier) @local.definition) value: (_) @local.after)

; 적힌 타입. 리시버와 매개변수다(문법에서 같은 마디다). 이름마다 한 번 걸리므로 묶어 적은 이름(a, b T)도 저마다 그 타입이다.
; 포인터는 한 겹만 벗기고(*T) 타입 인자를 적은 것은 이름만 읽는다(T[K]). 다른 패키지의 타입은 적힌 그대로다(p.T).
; 슬라이스, 배열, 맵, 채널, 함수 타입, 가변 매개변수, 포인터의 포인터(**T)는 읽지 않는다. 그 값에는 T 의 메서드가 없다.
; 타입 이름이 그 자리에서 타입 매개변수나 함수 안에서 선언한 타입(@local.type)에 묶였으면 패키지의 그 이름이 아니라서 읽지 않는다.
; 값에 묶인 것은 가리지 않는다. 매개변수 이름이 타입 이름과 같아도(client client, kv *kv) 타입을 적는 자리의 그 이름은 패키지의 타입이다.
((parameter_declaration name: (identifier) @typed type: [
  (type_identifier) @type
  (qualified_type) @type
  (generic_type type: [(type_identifier) (qualified_type)] @type)
  (pointer_type [(type_identifier) (qualified_type)] @type)
  (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
]) (#match? @type "^\\w+(\\.\\w+)?$"))

; 함수 안에서 선언한 변수에 적힌 타입. 읽는 꼴과 가리는 이름은 매개변수와 같다.
; var x T 는 값을 같이 적어도(var x T = f()) 적힌 타입이다. 타입은 선언에서만 정해진다. 뒤에 다른 값을 담아도(x = f()) 그대로다.
((var_declaration (var_spec name: (identifier) @typed type: [
  (type_identifier) @type
  (qualified_type) @type
  (generic_type type: [(type_identifier) (qualified_type)] @type)
  (pointer_type [(type_identifier) (qualified_type)] @type)
  (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
])) @_in (#match? @type "^\\w+(\\.\\w+)?$") (#has-parent? @_in "statement_list"))
((var_declaration (var_spec_list (var_spec name: (identifier) @typed type: [
  (type_identifier) @type
  (qualified_type) @type
  (generic_type type: [(type_identifier) (qualified_type)] @type)
  (pointer_type [(type_identifier) (qualified_type)] @type)
  (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
]))) @_in (#match? @type "^\\w+(\\.\\w+)?$") (#has-parent? @_in "statement_list"))
; 이름 하나를 := 로 선언하며 담은 값에 타입이 적혀 있으면 그 타입이다. 리터럴(T{}), 주소를 뗀 리터럴(&T{}), new(T), 타입 단언(x.(T))이다.
; 타입 단언은 둘째 이름이 있어도(y, ok := x.(T)) 첫 이름이 그 타입이다. new(*T) 의 값은 포인터의 포인터라 읽지 않는다.
; 그릇의 리터럴과 make, 변환, 타입 스위치는 아래의 규칙이 따로 읽는다(@type.held, @returns, @narrowed).
((short_var_declaration left: (expression_list . (identifier) @typed .) right: (expression_list . [
  (composite_literal type: [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)])
  (unary_expression operator: "&" operand: (composite_literal type: [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)]))
] .)) (#match? @type "^\\w+(\\.\\w+)?$"))
((short_var_declaration left: (expression_list . (identifier) @typed .)
  right: (expression_list . (call_expression function: (identifier) @_new arguments: (argument_list . [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)] .)) .))
  (#eq? @_new "new") (#match? @type "^\\w+(\\.\\w+)?$"))
; var 로 선언하며 담은 값도 같다(var x = T{}, var x = &T{}, var x = new(T)). 괄호로 묶은 선언도 읽는다. 타입 단언은 var 로 받는 일이 드물어 읽지 않는다.
((var_declaration [
  (var_spec . name: (identifier) @typed !type value: (expression_list . [(composite_literal type: [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)]) (unary_expression operator: "&" operand: (composite_literal type: [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)]))] .))
  (var_spec_list (var_spec . name: (identifier) @typed !type value: (expression_list . [(composite_literal type: [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)]) (unary_expression operator: "&" operand: (composite_literal type: [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)]))] .)))
]) @_in (#match? @type "^\\w+(\\.\\w+)?$") (#has-parent? @_in "statement_list"))
((var_declaration [
  (var_spec . name: (identifier) @typed !type value: (expression_list . (call_expression function: (identifier) @_new arguments: (argument_list . [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)] .)) .))
  (var_spec_list (var_spec . name: (identifier) @typed !type value: (expression_list . (call_expression function: (identifier) @_new arguments: (argument_list . [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)] .)) .)))
]) @_in (#eq? @_new "new") (#match? @type "^\\w+(\\.\\w+)?$") (#has-parent? @_in "statement_list"))
((short_var_declaration left: (expression_list . (identifier) @typed) right: (expression_list . (type_assertion_expression type: [
  (type_identifier) @type
  (qualified_type) @type
  (generic_type type: [(type_identifier) (qualified_type)] @type)
  (pointer_type [(type_identifier) (qualified_type)] @type)
  (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
]) .)) (#match? @type "^\\w+(\\.\\w+)?$"))
; 타입 스위치가 받는 이름(switch v := x.(type))은 타입을 하나만 적은 case 안에서 그 타입이다(@narrowed). 그 case 가 이름을 그 타입으로 다시 묶는다(@narrowed.at).
; 타입을 여럿 적은 case, default, case nil 에서는 x 의 타입 그대로라 읽지 않는다. 읽는 꼴과 가리는 이름은 := 로 받은 타입 단언과 같다.
; 타입 바로 뒤가 쌍점이어야 하나만 적은 것이다. 사이에 주석이 끼면(case T /* c */, U:) 뒤에 타입이 더 있는지 알 수 없어 읽지 않는다.
((type_switch_statement alias: (expression_list . (identifier) @narrowed .) (type_case . type: [
  (type_identifier) @type
  (qualified_type) @type
  (generic_type type: [(type_identifier) (qualified_type)] @type)
  (pointer_type [(type_identifier) (qualified_type)] @type)
  (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
] @narrowed.at . ":")) (#match? @type "^\\w+(\\.\\w+)?$") (#not-eq? @type "nil"))
; 이름 없는 인터페이스를 타입으로 적은 이름(x, ok := y.(interface{ M() }), 매개변수, var x interface{ M() }, case interface{ M() }:)은 그 인터페이스의 값이다(@type.inline).
; 그 이름을 거쳐 부른 메서드가 그 인터페이스에 바로 적혀 있으면 그 정의다. 끼워 넣은 인터페이스의 메서드는 읽지 않는다.
(short_var_declaration left: (expression_list . (identifier) @typed) right: (expression_list . (type_assertion_expression type: (interface_type) @type.inline) .))
(parameter_declaration name: (identifier) @typed type: (interface_type) @type.inline)
((var_declaration (var_spec name: (identifier) @typed type: (interface_type) @type.inline)) @_in (#has-parent? @_in "statement_list"))
(type_switch_statement alias: (expression_list . (identifier) @narrowed .) (type_case . type: (interface_type) @type.inline @narrowed.at . ":"))

; 그릇으로 적힌 타입(슬라이스, 배열, 맵, 채널). 적힌 글자 그대로 타입의 이름 자리에 서고(@type.held), 그 글자가 주인인 줄 하나가 원소의 타입을 적는다.
; 원소를 꺼내는 걸음은 둘이다. 자리로 꺼내는 것(@type.each: 슬라이스, 배열, 맵의 값)과 받아서 꺼내는 것(@type.sent: 채널)이다.
; 원소의 타입을 읽는 꼴은 매개변수와 같고(T, *T, p.T, T[K]) 원소가 다시 그릇이면 그 그릇의 글자다. 겹친 그릇([][]T, map[K][]T)은 겹마다 한 줄이다.
; 원소가 미리 선언된 타입이거나 읽지 못하는 꼴([]byte, []func(), []*[]T, []struct{})인 그릇은 줄이 없고, 엔진이 그 그릇을 읽지 않는다.
; 맵의 열쇠, 문자열의 글자, 배열의 포인터(*[N]T)는 읽지 않는다.
([(slice_type element: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held (struct_type) @type.held
  ]) (array_type element: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held (struct_type) @type.held
  ]) (implicit_length_array_type element: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held (struct_type) @type.held
  ]) (map_type value: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held (struct_type) @type.held
  ])] @type.each
  (#match? @type "^\\w+(\\.\\w+)?$") (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))
((channel_type value: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held (struct_type) @type.held
  ]) @type.sent
  (#match? @type "^\\w+(\\.\\w+)?$") (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))
; 그릇의 원소로 적은 이름 없는 구조체([]struct{ f T })는 구조체의 글자에서 필드의 이름으로 한 걸음에 필드의 타입으로 간다. 표로 쓴 시험이 이 꼴이다.
; 끼워 넣은 타입(struct{ T })과 포인터의 원소([]*struct{})는 읽지 않는다. 이름 붙인 구조체의 몸통은 필드의 줄이 따로 있어 여기서 읽지 않는다.
((_ element: (struct_type (field_declaration_list (field_declaration name: (field_identifier) @type.key type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held
  ]))) @type.part)
  (#match? @type "^\\w+(\\.\\w+)?$") (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))
((_ value: (struct_type (field_declaration_list (field_declaration name: (field_identifier) @type.key type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held
  ]))) @type.part)
  (#match? @type "^\\w+(\\.\\w+)?$") (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))
; 그릇으로 적은 매개변수와 함수 안의 var. 그 이름에서 꺼낸 원소는 같은 파일에서 푼다. 함수 타입으로 적은 것(f func() *T)도 같은 자리에 선다.
(parameter_declaration name: (identifier) @typed type: [(slice_type) (array_type) (map_type) (channel_type) (function_type)] @type.held)
((var_declaration (var_spec name: (identifier) @typed type: [(slice_type) (array_type) (map_type) (channel_type) (function_type)] @type.held)) @_in (#has-parent? @_in "statement_list"))
((var_declaration (var_spec_list (var_spec name: (identifier) @typed type: [(slice_type) (array_type) (map_type) (channel_type) (function_type)] @type.held))) @_in (#has-parent? @_in "statement_list"))
; 함수 타입은 부르면 값을 내는 그릇이다(@type.called). 그 값은 적힌 첫 결과의 타입이다. 읽는 꼴과 가리는 이름은 함수의 반환 타입과 같다.
; 그 타입으로 적은 이름을 부른 값(f().m(), x := f())은 그 이름에서 부르는 걸음(@hop.called)을 거친 값이다. 이름이 매개변수나 함수 안의 변수일 때만이다.
; 이름 붙인 함수 타입(type F func() *T)의 값을 부른 것은 F 가 조상으로 적은 함수 타입의 글자에서 같은 걸음을 거친다. F 의 메서드와 F 를 부른 값의 메서드는 다른 것이다.
((function_type result: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (parameter_list . (parameter_declaration type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))]))
  ]) @type.called
  (#match? @type "^\\w+(\\.\\w+)?$") (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))
; 가변 매개변수(xs ...*T)는 함수 안에서 슬라이스다. 그릇의 글자가 따로 없어 매개변수 마디의 글자를 쓴다.
((variadic_parameter_declaration type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
  ]) @type.each
  (#match? @type "^\\w+(\\.\\w+)?$") (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))
(variadic_parameter_declaration name: (identifier) @typed) @type.held
; 이름 하나를 선언하며 담은 그릇의 리터럴([]*T{}, map[K]T{})과 make 도 그 그릇이다. 타입을 인자로 받는 것은 미리 선언된 make 뿐이라 이름이 같은 다른 함수와 섞이지 않는다.
(short_var_declaration left: (expression_list . (identifier) @typed .) right: (expression_list . (composite_literal type: [(slice_type) (array_type) (implicit_length_array_type) (map_type)] @type.held) .))
((short_var_declaration left: (expression_list . (identifier) @typed .) right: (expression_list . (call_expression function: (identifier) @_make arguments: (argument_list . [(slice_type) (map_type) (channel_type)] @type.held)) .)) (#eq? @_make "make"))
; 이름 붙인 그릇을 make 로 만든 것(x := make(Ts, n))은 그 타입이다.
((short_var_declaration left: (expression_list . (identifier) @typed .) right: (expression_list . (call_expression function: (identifier) @_make arguments: (argument_list . [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)])) .))
  (#eq? @_make "make") (#match? @type "^\\w+(\\.\\w+)?$"))
((var_declaration [
  (var_spec . name: (identifier) @typed !type value: (expression_list . (composite_literal type: [(slice_type) (array_type) (implicit_length_array_type) (map_type)] @type.held) .))
  (var_spec_list (var_spec . name: (identifier) @typed !type value: (expression_list . (composite_literal type: [(slice_type) (array_type) (implicit_length_array_type) (map_type)] @type.held) .)))
]) @_in (#has-parent? @_in "statement_list"))
((var_declaration [
  (var_spec . name: (identifier) @typed !type value: (expression_list . (call_expression function: (identifier) @_make arguments: (argument_list . [(slice_type) (map_type) (channel_type)] @type.held)) .))
  (var_spec_list (var_spec . name: (identifier) @typed !type value: (expression_list . (call_expression function: (identifier) @_make arguments: (argument_list . [(slice_type) (map_type) (channel_type)] @type.held)) .)))
]) @_in (#eq? @_make "make") (#has-parent? @_in "statement_list"))
; 원소를 꺼내는 식. xs[i] 는 xs 에서 자리로 꺼낸 원소다. 맵이면 값이고(m[k]) 둘째 이름을 같이 받아도(v, ok := m[k]) 첫 이름이 값이다.
; 타입 인자를 적은 것(F[T])도 문법은 같은 마디로 읽지만, 타입과 함수에는 원소를 적은 줄이 없어 이어지지 않는다.
; 자른 것(xs[a:b])은 원소가 자르기 전과 같다. 슬라이스와 이름 붙인 슬라이스는 타입도 그대로고, 배열을 자른 슬라이스는 원소만 같다. 원소를 꺼내는 자리에서만 건너뛴다.
(slice_expression operand: (_) @chain.of) @chain.same
(slice_expression operand: (identifier) @base.name)
(index_expression operand: (_) @hop.of) @hop.each
(index_expression operand: (identifier) @base.name)
(call_expression function: (selector_expression operand: (index_expression) @receiver field: (field_identifier) @name)) @reference.call
(short_var_declaration left: (expression_list . (identifier) @valued) right: (expression_list . (index_expression) @value .))
; 채널에서 받은 값(<-ch)은 받아서 꺼낸 원소다. 받아 선언한 이름(v := <-ch, v, ok := <-ch, case v := <-ch)과 이름 하나로 채널을 돈 range 의 이름이 그렇다.
; 이름 하나로 돈 range 는 채널일 때만 원소다. 슬라이스와 맵에는 받아서 꺼내는 줄이 없어 자리와 열쇠가 원소로 읽히지 않는다.
; 괄호로 싸서 바로 부른 것((<-ch).m())은 읽지 않는다.
(unary_expression operator: "<-" operand: (_) @hop.of) @hop.sent
(unary_expression operator: "<-" operand: (identifier) @base.name)
(short_var_declaration left: (expression_list . (identifier) @valued) right: (expression_list . (unary_expression operator: "<-") @value .))
(receive_statement left: (expression_list . (identifier) @valued) ":=" right: (unary_expression operator: "<-") @value)
(range_clause left: (expression_list . (identifier) @valued.sent .) ":=" right: (_) @value)
; 그릇의 리터럴을 바로 돈 range(for _, v := range []T{a, b})의 둘째 이름은 그 리터럴에 적힌 원소의 타입이다.
((range_clause left: (expression_list . (_) . (identifier) @typed .) ":=" right: (composite_literal type: (_ element: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held (struct_type) @type.held
  ])))
  (#match? @type "^\\w+(\\.\\w+)?$") (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))
((range_clause left: (expression_list . (_) . (identifier) @typed .) ":=" right: (composite_literal type: (map_type value: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held (struct_type) @type.held
  ])))
  (#match? @type "^\\w+(\\.\\w+)?$") (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))
; range 의 둘째 이름은 돈 값에서 자리로 꺼낸 원소다(슬라이스, 배열, 맵). := 로 적었을 때만 새 이름이다.
; 첫 이름은 자리나 열쇠라 읽지 않는다. 이름 하나로 돈 것(for x := range xs)도 채널이 아니면 자리나 열쇠다.
; 정수와 함수를 도는 range 의 이름은 그 타입에 원소를 적은 줄이 없어 이어지지 않는다.
(range_clause left: (expression_list . (_) . (identifier) @valued.each .) ":=" right: (_) @value)
(range_clause right: (identifier) @base.name)

; 패키지 맨 바깥의 변수에 적힌 타입. 읽는 꼴은 함수 안의 변수와 같다. 값에 적힌 타입(var x = T{}, var x = &T{}, var x = new(T))도 읽는다.
; 같은 파일에서는 그 이름을 거친 호출의 via 가 되고, 같은 패키지의 다른 파일에서 따라오게 주인이 빈 글자인 줄로도 적는다.
; 변수의 조상으로도 적는다(@extends). 다른 패키지는 그 변수를 `p.X` 로 적고, 걸음은 그 이름을 타입 이름과 같은 줄로 찾아와 조상으로 올라간다.
; 조상을 적은 마디는 정의 마디다. 괄호로 묶지 않은 선언은 var 가 선 줄이고, 묶은 선언은 그 안의 한 줄이다. 한 줄에 이름이 여럿이면(var a, b T) 첫 이름만 조상을 적는다.
; 미리 선언된 타입 이름은 읽지 않는다. 그 타입의 변수를 거쳐 부르는 메서드가 저장소에 없고, 적으면 파일마다 패키지에서 찾지 못할 줄이 는다.
((var_declaration [
  (var_spec name: (identifier) @typed type: [
    (type_identifier) @type
    (qualified_type) @type
    (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type)
    (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
  ])
  (var_spec_list (var_spec name: (identifier) @typed type: [
    (type_identifier) @type
    (qualified_type) @type
    (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type)
    (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
  ]) @extends)
]) @extends @_in (#match? @type "^\\w+(\\.\\w+)?$") (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr") (#has-parent? @_in "source_file"))
((var_declaration [
  (var_spec . name: (identifier) @typed !type value: (expression_list . [(composite_literal type: [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)]) (unary_expression operator: "&" operand: (composite_literal type: [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)]))] .))
  (var_spec_list (var_spec . name: (identifier) @typed !type value: (expression_list . [(composite_literal type: [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)]) (unary_expression operator: "&" operand: (composite_literal type: [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)]))] .)) @extends)
]) @extends @_in (#match? @type "^\\w+(\\.\\w+)?$") (#has-parent? @_in "source_file"))
((var_declaration [
  (var_spec . name: (identifier) @typed !type value: (expression_list . (call_expression function: (identifier) @_new arguments: (argument_list . [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)] .)) .))
  (var_spec_list (var_spec . name: (identifier) @typed !type value: (expression_list . (call_expression function: (identifier) @_new arguments: (argument_list . [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)] .)) .)) @extends)
]) @extends @_in (#eq? @_new "new") (#match? @type "^\\w+(\\.\\w+)?$") (#has-parent? @_in "source_file"))
; 패키지 맨 바깥의 변수를 그릇으로 적은 것(var xs []*T, var xs = []*T{})도 같다. 그릇의 글자가 그 변수의 타입이고 조상이다.
((var_declaration [
  (var_spec name: (identifier) @typed type: [(slice_type) (array_type) (map_type) (channel_type)] @type.held)
  (var_spec_list (var_spec name: (identifier) @typed type: [(slice_type) (array_type) (map_type) (channel_type)] @type.held) @extends)
]) @extends @_in (#has-parent? @_in "source_file"))
((var_declaration [
  (var_spec . name: (identifier) @typed !type value: (expression_list . (composite_literal type: [(slice_type) (array_type) (implicit_length_array_type) (map_type)] @type.held) .))
  (var_spec_list (var_spec . name: (identifier) @typed !type value: (expression_list . (composite_literal type: [(slice_type) (array_type) (implicit_length_array_type) (map_type)] @type.held) .)) @extends)
]) @extends @_in (#has-parent? @_in "source_file"))

; 함수, 메서드, 인터페이스에 적힌 메서드가 돌려주는 첫 값의 타입. 읽는 꼴과 가리는 이름은 매개변수와 같다.
; 결과가 여럿이면((T, error)) 첫 결과만 읽는다. 이름 붙인 결과도 같다. 함수 리터럴과 함수 타입의 결과는 읽지 않는다.
; 미리 선언된 타입 이름(error, string, int)은 읽지 않는다. 반환 타입의 절반이 그 이름이고, 적어 두면 파일마다 패키지에서 찾지 못할 줄이 하나씩 는다.
; ponytail: 패키지가 그 이름을 다시 선언했으면(type error struct{}) 그 타입을 돌려주는 함수의 값은 따라가지 못한다. 연결이 빠질 뿐 잘못 잇지는 않는다.
;   그런 패키지가 재는 저장소에 보이면 이 목록을 지우고 줄 수를 다시 잰다.
([
  (function_declaration result: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (parameter_list . (parameter_declaration type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))]))
  ])
  (method_declaration result: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (parameter_list . (parameter_declaration type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))]))
  ])
  (method_elem result: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (parameter_list . (parameter_declaration type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))]))
  ])
] @returns (#match? @type "^\\w+(\\.\\w+)?$")
  (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))
; 이름 붙인 타입으로 바꾼 값(T(x), p.T(x), T[K](x))은 그 타입이다. 변환은 문법이 호출로 읽으므로, 타입의 정의가 자기 이름을 돌려준다고 적는다.
; 그 값을 담은 변수(x := T(y))와 그 값을 바로 거친 호출(T(y).m())이 호출이 돌려준 값과 같은 길로 그 타입의 메서드를 찾는다. 부른 이름이 타입의 정의로 이어질 때만이다.
; 마디는 타입의 정의 마디와 같다. 별칭(type A = B)은 적지 않는다. 함수 안에서 선언한 타입은 위와 같이 가려져 적히지 않는다.
((type_declaration (type_spec name: (type_identifier) @type)) @returns (#not-match? @returns "^type\\s*\\("))
(type_declaration "(" (type_spec name: (type_identifier) @type) @returns)
; 함수 리터럴 하나를 바로 담아 선언한 이름(f := func() *T {}, var f = func() T {})은 함수고, 그 이름을 부른 값은 리터럴에 적힌 첫 결과의 타입이다.
; 변수의 타입은 선언에서 정해지므로 뒤에 다른 함수를 담아도(f = g) 결과의 타입은 그대로다. 마디는 그 이름의 정의 마디와 같다.
; 이름 둘에 리터럴 둘을 담은 것(a, b := func() T {}, func() U {})은 두 이름의 정의 마디가 같아 읽지 않는다.
([
  (short_var_declaration left: (expression_list . (identifier) .) right: (expression_list . (func_literal result: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (parameter_list . (parameter_declaration type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))]))
  ]) .)) @returns
  (var_declaration (var_spec value: (expression_list . (func_literal result: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (parameter_list . (parameter_declaration type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))]))
  ]) .))) @returns
  (var_spec_list (var_spec value: (expression_list . (func_literal result: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (parameter_list . (parameter_declaration type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))]))
  ]) .)) @returns)
] (#match? @type "^\\w+(\\.\\w+)?$")
  (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))
; 표준 라이브러리의 함수를 이름으로 읽는 규칙은 이 묶음 하나다. 나머지 규칙은 저장소의 소스에 적힌 것만 읽는다. 빼려면 이 묶음과 @returns.imported 역할을 지운다.
; sync.OnceValue(func() T {}) 나 sync.OnceValues(func() (T, error) {}) 하나로 선언한 패키지 맨 바깥의 변수를 부른 값은 그 리터럴에 적힌 첫 결과의 타입이다.
; 두 함수는 받은 함수와 결과가 같은 함수를 돌려준다(Go 1.21 의 sync 패키지, Go 1 호환성 약속). sync 가 이 파일이 "sync" 경로로 가져온 패키지일 때만 읽는다(@returns.imported).
; 다른 이름을 붙여 가져왔거나(s "sync") 경로가 다른 패키지면(x/sync) 읽지 않는다. 함수 안에서 선언한 변수는 정의가 아니라서 읽히지 않는다. 리터럴이 아닌 인자(sync.OnceValue(f))도 읽지 않는다.
([
  (var_declaration (var_spec . name: (identifier) !type value: (expression_list . (call_expression function: (selector_expression operand: (identifier) @returns.imported field: (field_identifier) @_once) arguments: (argument_list . (func_literal result: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (parameter_list . (parameter_declaration type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))]))
  ]) .)) .))) @returns
  (var_spec_list (var_spec . name: (identifier) !type value: (expression_list . (call_expression function: (selector_expression operand: (identifier) @returns.imported field: (field_identifier) @_once) arguments: (argument_list . (func_literal result: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (parameter_list . (parameter_declaration type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))]))
  ]) .)) .)) @returns)
] (#eq? @returns.imported "sync") (#any-of? @_once "OnceValue" "OnceValues") (#match? @type "^\\w+(\\.\\w+)?$")
  (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))
; 첫 결과를 그릇으로 적은 것도 같다. 그 호출이 돌려준 값에서 꺼낸 원소(f()[i].m(), range f())는 걸음이 그 그릇의 글자에서 원소의 타입으로 간다.
; 결과 자리의 갈래 안에 갈래를 또 두면 문법 라이브러리가 안쪽의 첫 꼴만 맞춘다. 그래서 그릇의 꼴을 바깥 갈래에 풀어 적는다.
[
  (function_declaration result: [(slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held (parameter_list . (parameter_declaration type: [(slice_type) (array_type) (map_type) (channel_type)] @type.held))])
  (method_declaration result: [(slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held (parameter_list . (parameter_declaration type: [(slice_type) (array_type) (map_type) (channel_type)] @type.held))])
  (method_elem result: [(slice_type) @type.held (array_type) @type.held (map_type) @type.held (channel_type) @type.held (parameter_list . (parameter_declaration type: [(slice_type) (array_type) (map_type) (channel_type)] @type.held))])
] @returns
; 호출 하나로 선언한 변수는 그 호출이 돌려준 첫 값이다(x := f(), x, err := f(), var x = f()). 왼쪽의 첫 이름만 받는다. 둘째부터는 둘째 결과라서 읽지 않는다.
; 값을 둘 이상 적은 선언(a, b := f(), g())과 타입을 같이 적은 var 는 읽지 않는다. 적힌 타입이 있으면 그 타입이다.
; 담는 문(x = f())은 선언이 아니라서 읽지 않는다. 변수의 타입은 선언에서 정해진 그대로다.
(short_var_declaration left: (expression_list . (identifier) @valued) right: (expression_list . (call_expression) @value .))
((var_declaration (var_spec . name: (identifier) @valued !type value: (expression_list . (call_expression) @value .))) @_in (#has-parent? @_in "statement_list"))
((var_declaration (var_spec_list (var_spec . name: (identifier) @valued !type value: (expression_list . (call_expression) @value .)))) @_in (#has-parent? @_in "statement_list"))
; 패키지 맨 바깥에서 호출 하나로 선언한 변수(var x = f())도 같다. 같은 파일에서 그 이름을 거친 호출만 따라간다. 다른 파일에서 읽을 타입이 적혀 있지 않다.
((var_declaration [
  (var_spec . name: (identifier) @valued !type value: (expression_list . (call_expression) @value .))
  (var_spec_list (var_spec . name: (identifier) @valued !type value: (expression_list . (call_expression) @value .)))
]) @_in (#has-parent? @_in "source_file"))
; 필드 하나를 담아 선언한 변수는 그 필드다(x := s.f, var x = s.f). 그 이름을 거친 호출은 s 의 타입에서 f 를 거친 호출로 읽는다.
; 주소를 뗀 것(&s.f), 원소(s.fs[0]), 괄호로 싼 것은 읽지 않는다.
(short_var_declaration left: (expression_list . (identifier) @valued .) right: (expression_list . (selector_expression) @value .))
((var_declaration (var_spec . name: (identifier) @valued !type value: (expression_list . (selector_expression) @value .))) @_in (#has-parent? @_in "statement_list"))
((var_declaration (var_spec_list (var_spec . name: (identifier) @valued !type value: (expression_list . (selector_expression) @value .)))) @_in (#has-parent? @_in "statement_list"))

; 이름 붙인 구조체의 필드. 패키지 맨 바깥에서 선언한 구조체의 것만 읽는다. 걸음은 타입을 (파일, 이름)으로 가리키는데 함수 안에서 선언한 타입은 그 이름이 패키지의 타입과 겹칠 수 있다.
; 필드를 담는 마디(@members)는 그 부모가 정의 마디인 것이다. 괄호로 묶지 않은 선언은 type 이 선 줄이 정의고, 묶은 선언은 그 안의 한 줄이 정의다.
((type_declaration (type_spec type: (struct_type)) @members) @_whole @_in (#not-match? @_whole "^type\\s*\\(") (#has-parent? @_in "source_file"))
((type_declaration "(" (type_spec type: (struct_type) @members)) @_in (#has-parent? @_in "source_file"))
; 필드는 이름마다 한 줄이다(a, b T 는 둘). 타입을 읽는 꼴과 가리는 이름은 매개변수와 같다. 구조체에 바로 적은 필드만이고, 필드의 타입으로 적은 이름 없는 구조체 안의 것은 읽지 않는다.
; 타입을 읽지 못한 필드(슬라이스, 맵, 함수 타입, 타입 매개변수)도 타입이 빈 줄로 적는다. 그 줄이 있어야 걸음이 거기서 멈춘다.
; 줄이 없으면 그 이름의 메서드를 끼워 넣은 타입에서 찾고(s.M() 의 M 이 함수 타입 필드일 때), 필드를 거친 길의 나머지를 끼워 넣은 타입에서 읽는다.
; 미리 선언된 타입 이름(string, int, error)은 반환 타입과 같은 까닭으로 읽지 않는다. 필드의 절반이 그 이름이다.
((type_declaration (type_spec type: (struct_type (field_declaration_list (field_declaration name: (field_identifier) @field))))) @_in (#has-parent? @_in "source_file"))
((type_declaration (type_spec type: (struct_type (field_declaration_list (field_declaration name: (field_identifier) @field type: [
    (type_identifier) @type
    (qualified_type) @type
    (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type)
    (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
  ]))))) @_in
  (#match? @type "^\\w+(\\.\\w+)?$")
  (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr") (#has-parent? @_in "source_file"))
; 그릇으로 적은 필드는 그 그릇의 글자가 타입이다. 필드를 거쳐 꺼낸 원소(s.fs[i].m(), range s.fs)는 걸음이 그 글자에서 원소의 타입으로 간다.
((type_declaration (type_spec type: (struct_type (field_declaration_list (field_declaration name: (field_identifier) @field type: [(slice_type) (array_type) (map_type) (channel_type)] @type.held))))) @_in (#has-parent? @_in "source_file"))
; 함수 타입으로 적은 필드(f func() *T)를 부른 값(s.f())은 그 함수 타입에 적힌 첫 결과의 타입이다(@field.call). 필드 이름 뒤에 () 를 붙인 줄로 적고, 걸음이 s 의 타입에서 그 줄로 간다.
; 한 타입에 이름이 같은 필드와 메서드는 같이 있을 수 없어서, 그 타입에 선 걸음이 그 이름을 부르면 이 필드를 부른 것이다.
; 이름 붙인 구조체에 바로 적은 필드만이다. 함수 안에서 선언한 구조체는 필드를 담는 마디(@members)가 없어 적히지 않는다. 이름 붙인 함수 타입의 필드(f F)는 읽지 않는다.
((type_spec type: (struct_type (field_declaration_list (field_declaration name: (field_identifier) @field.call type: (function_type result: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (parameter_list . (parameter_declaration type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))]))
  ])))))
  (#match? @type "^\\w+(\\.\\w+)?$")
  (#not-any-of? @type "any" "bool" "byte" "comparable" "complex128" "complex64" "error" "float32" "float64" "int" "int16" "int32" "int64" "int8" "rune" "string" "uint" "uint16" "uint32" "uint64" "uint8" "uintptr"))

; 끼워 넣은 타입(struct { T }, struct { *p.T }, struct { T[K] }). 그 타입의 마지막 이름으로 부르는 필드고(s.T.m()), 조상이기도 하다(@extends.nested). 문법은 앞의 * 를 타입 밖에 둔다.
; 조상을 적은 마디는 정의 마디다. 괄호로 묶지 않은 선언과 묶은 선언을 따로 적는다.
; 여럿을 끼워 넣어도 모두 적는다. Go 는 그 가운데 가장 얕은 곳의 메서드 하나를 고르고, 얕은 곳이 둘이면 고르지 않는다(`query.rs` 의 `shallowest`).
; 미리 선언된 이름(error)과 저장소 밖의 타입(sync.Mutex)을 끼워 넣은 것도 적는다. 그 타입이 그 이름의 메서드를 가졌는지 모르므로, 그보다 얕지 않은 곳의 메서드는 고르지 않는다.
((type_declaration (type_spec type: (struct_type (field_declaration_list (field_declaration !name type: [
    (type_identifier) @field @type
    (qualified_type name: (type_identifier) @field) @type
    (generic_type type: [(type_identifier) @field @type (qualified_type name: (type_identifier) @field) @type])
  ]))))) @extends.nested @_in
  (#not-match? @extends.nested "^type\\s*\\(") (#match? @type "^\\w+(\\.\\w+)?$") (#has-parent? @_in "source_file"))
((type_declaration "(" (type_spec type: (struct_type (field_declaration_list (field_declaration !name type: [
    (type_identifier) @field @type
    (qualified_type name: (type_identifier) @field) @type
    (generic_type type: [(type_identifier) @field @type (qualified_type name: (type_identifier) @field) @type])
  ])))) @extends.nested) @_in
  (#match? @type "^\\w+(\\.\\w+)?$") (#has-parent? @_in "source_file"))
; 그릇에 이름을 붙인 타입(type Ts []*T)은 그 그릇이 조상이다. 그 타입의 값에서 꺼낸 원소는 조상으로 올라가 원소의 타입으로 간다. 그 타입에 단 메서드는 그대로 그 타입의 것이다.
; 함수 타입에 이름을 붙인 타입(type F func() *T)도 같다. 그 타입의 값을 부른 값(n().m())은 조상으로 올라가 적힌 첫 결과의 타입으로 간다. 타입 이름을 부른 것(F(x))은 바꿔 적은 것이라 F 그대로다.
; 타입 매개변수를 받는 타입은 적지 않는다. F[T] 를 문법이 원소를 꺼내는 식으로 읽어서, 적으면 타입 인자를 적은 자리(p.F[int].m())를 원소로 읽는다.
; 다른 이름을 붙인 것(type A = []T)과 이름 붙인 그릇에 다시 이름을 붙인 것(type U Ts)은 읽지 않는다.
((type_declaration (type_spec !type_parameters type: [(slice_type) (array_type) (map_type) (channel_type) (function_type)] @type.held)) @extends @_in (#not-match? @extends "^type\\s*\\(") (#has-parent? @_in "source_file"))
((type_declaration "(" (type_spec !type_parameters type: [(slice_type) (array_type) (map_type) (channel_type) (function_type)] @type.held) @extends) @_in (#has-parent? @_in "source_file"))
; 구조체도 인터페이스도 아닌 타입에 이름을 붙인 것(type X Y, type X p.Y, type X (Y))과 별칭(type X = Y)은 Y 의 필드와 Y 가 끼워 넣은 타입을 그대로 가진다.
; 그것을 읽지 않으므로 이름을 읽지 못한 조상으로 적는다(@type 없는 @extends). 걸음은 그 줄로 올라가지 않고, 깊이로 고르는 자리는 그 타입에 모르는 멤버가 있다고 본다.
; 메서드밖에 가질 수 없는 꼴(포인터, 슬라이스, 배열, 맵, 채널, 함수 타입)은 적지 않는다. 미리 선언된 이름(type X int)은 패키지가 다시 선언할 수 있어 적는다.
((type_declaration (type_spec type: (_) @_of)) @extends @_in (#not-match? @extends "^type\\s*\\(") (#not-match? @_of "^((struct|interface|func|map|chan)\\b|[*\\[<])") (#has-parent? @_in "source_file"))
((type_declaration "(" (type_spec type: (_) @_of) @extends) @_in (#not-match? @_of "^((struct|interface|func|map|chan)\\b|[*\\[<])") (#has-parent? @_in "source_file"))
((type_declaration (type_alias)) @extends @_in (#not-match? @extends "^type\\s*\\(") (#has-parent? @_in "source_file"))
((type_declaration "(" (type_alias) @extends) @_in (#has-parent? @_in "source_file"))
; 별칭이 이름 하나를 가리키면(type X = Y, = *Y, = (Y), = p.Y, = Y[K]) X 는 그 타입과 같은 타입이다(@extends.same). X 의 값에서 부른 멤버는 그 타입에서 찾고,
; Y 가 같은 패키지의 타입이면 X 로 적은 메서드(func (X) M())는 Y 의 메서드다. 포인터에 붙인 이름(= *Y)의 값도 Y 의 메서드를 부른다.
; 타입 매개변수를 받는 별칭과 그 밖의 꼴(= struct{}, = []Y, = func())은 위의 읽지 못한 조상으로 남는다. 타입 매개변수를 받는 별칭으로는 메서드를 적지 못한다.
((type_declaration (type_alias !type_parameters type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (parenthesized_type [(type_identifier) @type (pointer_type (type_identifier) @type)])
  ])) @extends.same @_in (#not-match? @extends.same "^type\\s*\\(") (#match? @type "^\\w+(\\.\\w+)?$") (#has-parent? @_in "source_file"))
((type_declaration "(" (type_alias !type_parameters type: [
    (type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)
    (pointer_type [(type_identifier) (qualified_type)] @type) (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @type))
    (parenthesized_type [(type_identifier) @type (pointer_type (type_identifier) @type)])
  ]) @extends.same) @_in (#match? @type "^\\w+(\\.\\w+)?$") (#has-parent? @_in "source_file"))
; 인터페이스에 끼워 넣은 인터페이스도 조상이다. 타입을 여럿 이은 것(A | B)과 ~T 는 메서드를 물려주지 않는다.
; 미리 선언된 이름(error)을 끼워 넣은 것도 적는다. 적지 않으면 깊이로 고르는 자리가 error 의 메서드를 모르고 더 깊은 곳의 같은 이름 메서드를 고른다.
((type_declaration (type_spec type: (interface_type (type_elem . [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)] .)))) @extends @_in
  (#not-match? @extends "^type\\s*\\(") (#match? @type "^\\w+(\\.\\w+)?$") (#has-parent? @_in "source_file"))
((type_declaration "(" (type_spec type: (interface_type (type_elem . [(type_identifier) @type (qualified_type) @type (generic_type type: [(type_identifier) (qualified_type)] @type)] .))) @extends) @_in
  (#match? @type "^\\w+(\\.\\w+)?$") (#has-parent? @_in "source_file"))

; 호출하는 곳. 부르는 식에서 괄호와 타입 인자를 벗긴 것이 이름 하나거나 선택 식일 때만이다.
; 그 자리에서 부른 함수 리터럴, 원소를 부른 호출(fs[0]()), 호출이 돌려준 값을 부른 호출, 이름 없는 타입으로의 변환([]byte(s))은 어느 규칙에도 걸리지 않는다.
; 열쇠의 줄은 마지막 이름이 적힌 줄이다. 선택 식의 대상이 이름 하나면 그 이름을 적어 둔다.
; 이름 하나와 선택 식으로 부른 호출은 값을 내는 호출로도 적는다(@chain.call). 그 값을 담은 변수나 그 값을 바로 거친 호출(f().m(), x.m().n())이 이 호출의 반환 타입을 따른다.
; 선택 식의 대상이 호출이면 그 호출을 대상으로 적는다. 괄호로 싼 호출((f()).m())과 주소를 따라간 호출((*f()).m())은 읽지 않는다.
;
; 대괄호 하나를 낀 호출 X[i](...) 은 타입 인자를 적은 호출인지 원소를 부른 호출인지 문법만으로는 모른다. 문법은 i 의 꼴과 인자 수에 따라 셋으로 읽는다.
; - i 가 다른 패키지의 이름(a.b)이면 b 가 대문자로 시작할 때만 타입이다. 다른 패키지에서는 내보낸 이름만 보인다. C.int 같은 cgo 의 타입은 예외다.
;   아닌 것은 값(c.index)이라 원소를 부른 호출이다. @_types 의 조건이 그것을 뺀다.
; - i 가 이름 하나면 타입 인자로 본다. 여섯 저장소에서는 타입 인자인 쪽이 116곳, 원소인 쪽이 6곳이었다.
;   원소를 부른 것이라도 X 가 매개변수나 지역 변수면 범위 규칙에 걸려 남지 않는다. X 가 패키지 맨 바깥의 변수일 때만 자리로 남는다.
; - X 가 선택 식(a.f)이면 a 가 패키지고 f 가 대문자로 시작할 때만 타입 인자를 받는다. 타입 인자를 받는 것은 패키지 맨 바깥의 함수와 타입뿐이고 메서드와 필드는 받지 못한다.
;   아닌 것(t.cleanups[i]())은 원소를 부른 호출이다.

; 이름 하나(f(), new(T)). 변환 T(x) 도 문법이 호출로 읽는다. 타입 인자를 적은 것(f[K, V](), f[pkg.T]())도 여기다.
(call_expression function: (identifier) @name @chain.name @hop.of !type_arguments) @reference.call @chain.call @hop.called
((call_expression function: (identifier) @name @chain.name type_arguments: (_) @_types) @reference.call @chain.call
  (#not-match? @_types "^\\[\\s*(\\w\\w+|[^C\\W])\\s*\\.\\s*[^\\p{Lu}\\W]\\w*\\s*\\]$"))
; 선택 식(a.f(), pkg.F(), pkg.T(x), a.f[K, V]()). 대상이 선택 식이면(s.f.m()) 필드를 거친 호출이다. 맨 앞의 이름에서 필드를 하나씩 거친다(@hop).
(selector_expression operand: (_) @hop.of field: (field_identifier) @hop.key) @hop
(selector_expression operand: (identifier) @base.name)
(call_expression function: (selector_expression operand: [(identifier) @receiver @base.name (call_expression) @receiver (selector_expression) @receiver]? field: (field_identifier) @name @chain.name) !type_arguments) @reference.call @chain.call
((call_expression function: (selector_expression operand: [(identifier) @receiver @base.name (call_expression) @receiver (selector_expression) @receiver]? field: (field_identifier) @name @chain.name) type_arguments: (_) @_types) @reference.call @chain.call
  (#not-match? @_types "^\\[\\s*(\\w\\w+|[^C\\W])\\s*\\.\\s*[^\\p{Lu}\\W]\\w*\\s*\\]$"))
; 타입 단언을 바로 거친 호출(x.(T).m(), x.(*p.T).m(), x.(T).f.m())의 대상은 그 단언에 적힌 타입의 값이다. 읽는 꼴과 가리는 이름은 := 로 받은 타입 단언과 같다.
; 호출은 위의 규칙이 이미 적는다. 여기서는 그 대상만 더 읽는다. 같은 자리에 둘이 걸리면 대상을 읽은 쪽이 남는다.
(call_expression function: (selector_expression operand: (type_assertion_expression) @receiver field: (field_identifier) @name)) @reference.call
((selector_expression operand: (type_assertion_expression type: [
  (type_identifier) @base.type
  (qualified_type) @base.type
  (generic_type type: [(type_identifier) (qualified_type)] @base.type)
  (pointer_type [(type_identifier) (qualified_type)] @base.type)
  (pointer_type (generic_type type: [(type_identifier) (qualified_type)] @base.type))
]) @base.at) (#match? @base.type "^\\w+(\\.\\w+)?$"))
; 리터럴을 바로 거친 호출(T{}.m(), (T{}).m(), (&T{}).m())의 대상은 그 리터럴에 적힌 타입의 값이다. 읽는 꼴과 가리는 이름은 := 로 담은 리터럴과 같다.
; 슬라이스, 배열, 맵, 이름 없는 구조체의 리터럴은 읽지 않는다.
(call_expression function: (selector_expression operand: [
  (composite_literal)
  (parenthesized_expression . (composite_literal) .)
  (parenthesized_expression . (unary_expression operator: "&" operand: (composite_literal)) .)
] @receiver field: (field_identifier) @name)) @reference.call
((selector_expression operand: [
  (composite_literal type: [(type_identifier) @base.new (qualified_type) @base.new (generic_type type: [(type_identifier) (qualified_type)] @base.new)])
  (parenthesized_expression . (composite_literal type: [(type_identifier) @base.new (qualified_type) @base.new (generic_type type: [(type_identifier) (qualified_type)] @base.new)]) .)
  (parenthesized_expression . (unary_expression operator: "&" operand: (composite_literal type: [(type_identifier) @base.new (qualified_type) @base.new (generic_type type: [(type_identifier) (qualified_type)] @base.new)])) .)
] @base.at) (#match? @base.new "^\\w+(\\.\\w+)?$"))
; 괄호로 싼 것((f)(x), (a.f)(x)). 이름 하나는 괄호 마디를 호출로 적어야 이름만으로 부른 것으로 읽힌다. 괄호 한 겹만 읽는다.
(call_expression function: (parenthesized_expression (identifier) @name) @reference.call)
(call_expression function: (parenthesized_expression (selector_expression field: (field_identifier) @name))) @reference.call
; 타입 인자 하나를 적고 인자 없이, 또는 인자 둘 이상으로 부른 호출(f[T](), a.f[T](x, y), f[*T]())은 문법이 원소를 읽는 식으로 읽는다.
(call_expression function: (index_expression operand: (identifier) @name index: [(identifier) (unary_expression operator: "*")]) @reference.call)
((call_expression function: (index_expression operand: (selector_expression operand: (identifier) @receiver @base.name field: (field_identifier) @name) index: [(identifier) (unary_expression operator: "*")])) @reference.call
  (#match? @name "^\\p{Lu}"))
; 타입 인자를 적고 인자 하나로 부른 호출(f[T](x), a.f[T](x))과 타입 인자를 적은 타입으로의 변환(Vec[int](x))은 문법이 변환으로 읽는다.
((type_conversion_expression type: (generic_type type: (type_identifier) @name type_arguments: (_) @_types) @reference.call)
  (#not-match? @_types "^\\[\\s*(\\w\\w+|[^C\\W])\\s*\\.\\s*[^\\p{Lu}\\W]\\w*\\s*\\]$"))
((type_conversion_expression type: (generic_type type: (qualified_type package: (package_identifier) @receiver @base.name name: (type_identifier) @name) type_arguments: (_) @_types)) @reference.call
  (#match? @name "^\\p{Lu}") (#not-match? @_types "^\\[\\s*(\\w\\w+|[^C\\W])\\s*\\.\\s*[^\\p{Lu}\\W]\\w*\\s*\\]$"))
; 타입 인자를 적은 호출도 값을 낸다(@chain.call). 문법이 원소를 읽는 식이나 변환으로 읽은 위의 두 꼴이다. 그 값을 담은 변수(x := f[T](a))와 그 값을 바로 거친 호출(f[T](a).m())이 그 이름이 이어진 정의의 반환 타입을 따른다.
; 그 이름이 함수가 아니면(원소를 부른 fs[i](), 타입으로 바꾼 Vec[int](x)) 이어진 정의에 반환 타입이 없어 따라가지 않는다. 위에서 호출로 적지 않은 꼴은 값을 낸 호출을 찾지 못한다.
(call_expression function: (index_expression operand: [(identifier) @chain.name (selector_expression field: (field_identifier) @chain.name)])) @chain.call
(type_conversion_expression type: (generic_type type: [(type_identifier) @chain.name (qualified_type name: (type_identifier) @chain.name)])) @chain.call
(short_var_declaration left: (expression_list . (identifier) @valued) right: (expression_list . (type_conversion_expression type: (generic_type)) @value .))
((var_declaration (var_spec . name: (identifier) @valued !type value: (expression_list . (type_conversion_expression type: (generic_type)) @value .))) @_in (#has-parent? @_in "statement_list"))
(call_expression function: (selector_expression operand: (type_conversion_expression type: (generic_type)) @receiver field: (field_identifier) @name)) @reference.call
; 문법 0.25.0 은 Go 1.26 의 new(식)을 모른다. new(T(1)) 은 new(T) 가 돌려준 값을 부른 것으로, new(a.f()) 는 new(a.f) 뒤의 오류로,
; new(T(x)) 는 오류 마디 T 뒤의 타입 (x) 로 읽는다. 그 세 꼴에서 안쪽 호출의 이름을 읽는다. 올바른 Go 에는 없는 꼴이다.
; 문법이 new(식)을 읽게 되면 지운다. 그때는 위의 규칙이 안쪽 호출을 읽는다.
((call_expression function: (call_expression function: (identifier) @_new arguments: (argument_list . (type_identifier) @name .) @reference.call)) (#eq? @_new "new"))
((call_expression function: (call_expression function: (identifier) @_new arguments: (argument_list . (qualified_type package: (package_identifier) @receiver @base.name name: (type_identifier) @name) .)) @reference.call) (#eq? @_new "new"))
((call_expression function: (identifier) @_new arguments: (argument_list . (type_identifier) @name . (ERROR)) @reference.call) (#eq? @_new "new"))
((call_expression function: (identifier) @_new arguments: (argument_list . (qualified_type package: (package_identifier) @receiver @base.name name: (type_identifier) @name) . (ERROR))) @reference.call (#eq? @_new "new"))
((call_expression function: (identifier) @_new arguments: (argument_list . (ERROR . (identifier) @name .) @reference.call . (parenthesized_type) .)) (#eq? @_new "new"))

; import 문. 경로와, 적었을 때의 이름이다(붙인 이름, 점, 밑줄).
(import_spec
  name: [(package_identifier) (dot) (blank_identifier)]? @import.alias
  path: [(interpreted_string_literal (interpreted_string_literal_content) @import.module) (raw_string_literal (raw_string_literal_content) @import.module)])
