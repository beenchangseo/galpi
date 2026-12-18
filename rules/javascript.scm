; 문법 라이브러리가 싣고 있는 규칙(tags.scm, locals.scm)에 더하는 규칙이다. JavaScript 와 TypeScript 가 같이 쓴다.

; 선언한 이름은 그 선언을 감싼 범위에 묶인다.
(function_declaration name: (identifier) @local.declaration)
(generator_function_declaration name: (identifier) @local.declaration)
(class_declaration name: (_) @local.declaration)

; 문법 묶음의 범위 규칙이 놓치는 이름이다. 놓치면 안쪽에서 다시 묶은 이름을 부른 호출을 바깥의 정의로 잘못 잇는다.
; const { f } = x 와 function g({ f }) {}
(shorthand_property_identifier_pattern) @local.definition
; f => f()
(arrow_function parameter: (identifier) @local.definition)
; (...fs) => 와 [a, ...rest]
(rest_pattern (identifier) @local.definition)
(catch_clause parameter: (identifier) @local.definition)
; for (const f of fs) f()
(for_in_statement left: (identifier) @local.definition)

; 이름 붙은 함수식의 이름은 그 함수 안에서 자기를 가리킨다.
(function_expression name: (identifier) @local.definition)

; 반복문과 catch 에서 묶은 이름은 그 안에서만 통한다.
[(for_statement) (for_in_statement) (catch_clause)] @local.scope

; 파일 맨 바깥의 변수는 정의다. 함수를 감싸 담은 변수(memo(F), styled.div`..`)를 부른 호출과, 객체에 담은 함수를 부른 호출을 잇는 데 쓴다.
(program [
  (lexical_declaration (variable_declarator name: (identifier) @name) @definition.variable)
  (variable_declaration (variable_declarator name: (identifier) @name) @definition.variable)
  (export_statement declaration: [
    (lexical_declaration (variable_declarator name: (identifier) @name) @definition.variable)
    (variable_declaration (variable_declarator name: (identifier) @name) @definition.variable)
  ])
])

; 대상을 거쳐 부른 호출. 대상(a.f() 의 a)은 아래 "대상의 사슬"로 읽는다.
(call_expression
  function: (member_expression object: (_) @receiver property: (property_identifier) @name)
  arguments: (_) @reference.call)
(new_expression
  constructor: (member_expression object: (identifier) @receiver) @name) @reference.class
; 대상의 사슬. a.b.c.f() 의 대상은 a 에서 속성 b, c 를 차례로 거친 값이고, a[i] 는 a 의 원소다.
; 사슬의 처음은 this, super, 이름 하나, new T(), 함수가 돌려준 값(아래 "값을 낸 호출")이다. 그 밖의 식은 타입 없이는 무엇인지 알 수 없다.
; 속성의 타입, 원소의 타입, 조상은 적힌 이름으로 따라간다(typescript.scm 의 "적힌 타입").
(member_expression object: (_) @hop.of property: (property_identifier) @hop.key) @hop
(subscript_expression object: (_) @hop.of) @hop
(_ object: (this) @base.this)
(_ object: (super) @base.super)
(_ object: (identifier) @base.name)
(_ object: (new_expression constructor: (identifier) @base.new) @base.at)
; 배열을 그대로 돌려주는 내장 메서드(xs.slice(), xs.sort())의 원소는 xs 의 원소다. 원소를 읽는 자리에서만 그렇게 읽는다.
; 배열로 적은 것(T[])에서만 원소의 타입을 찾으므로, 같은 이름의 메서드를 가진 다른 타입에서는 이어지지 않는다.
; filter 는 넣지 않는다. 넘긴 함수가 타입을 좁히면(x is Sub, x instanceof Sub) 원소가 Sub 가 되고, Sub 가 같은 이름의 멤버를 다시 정의했으면 틀린다.
((call_expression function: (member_expression object: (_) @keep.of property: (property_identifier) @_keep)) @keep
  (#any-of? @_keep "slice" "reverse" "sort" "toSorted" "toReversed"))
; 사슬이 값을 담는 자리에서 바로 시작할 때(const x = y, for (const x of xs), (x).f()).
(variable_declarator value: (identifier) @base.name)
(variable_declarator value: (this) @base.this)
(for_in_statement right: (identifier) @base.name)
(parenthesized_expression (identifier) @base.name)
(await_expression (identifier) @base.name)

; 돌려주는 값. 반환 타입을 적지 않은 함수는 몸통의 return 이 하나이고 그 값이 new T() 이거나 타입을 아는 변수일 때 T 를 돌려준다.
; this 를 돌려주면 그 클래스의 인스턴스다(@type 이 "this"). 다른 호출의 값을 돌려주면 그 호출이 이어진 정의의 반환 타입이다(@returned.call).
; 화살표 함수의 몸통이 식 하나면 그 식이 return 하나다. 적힌 반환 타입은 typescript.scm 이 읽는다.
[
  (function_declaration)
  (function_expression)
  (arrow_function)
  (method_definition)
  (generator_function)
  (generator_function_declaration)
] @returns.scope
(return_statement) @return
(return_statement (new_expression constructor: (identifier) @type)) @return
(return_statement (identifier) @returned) @return
(arrow_function body: (new_expression constructor: (identifier) @type) @return)
(arrow_function body: (identifier) @returned @return)
(return_statement (this) @type) @return
(return_statement [(call_expression) (await_expression)] @returned.call) @return
(arrow_function body: [(call_expression) (await_expression)] @returned.call @return)
; 함수가 돌려준 객체의 속성이 정의면(return { f, k() {} }) 그 정의는 돌려준 값의 멤버다. 반환 타입을 적은 함수는 그 타입이 먼저다.
; 같은 파일에서 그 값을 거쳐 부른 호출(const { f } = make(); f(), make().k())을 그 정의로 바로 잇는다.
; 값을 따로 적은 속성(k: v)은 값이 함수일 때만 정의다. 정의가 아닌 값을 담은 return 이 하나라도 있으면 그 속성은 잇지 않는다.
; 속성 뒤에 펼친 값(...rest)이 있으면 그 값이 같은 이름을 덮어쓸 수 있다. 그 속성은 잇지 않는다.
(return_statement (object [
  (shorthand_property_identifier) @handed
  (pair key: (property_identifier) @handed.own)
  (method_definition name: (property_identifier) @handed.own)
  (spread_element) @handed.spread
]) @handed.in)
(arrow_function body: (parenthesized_expression (object [
  (shorthand_property_identifier) @handed
  (pair key: (property_identifier) @handed.own)
  (method_definition name: (property_identifier) @handed.own)
  (spread_element) @handed.spread
]) @handed.in))

; 값을 나눠 담은 이름(const { a, b: c } = x). 그 이름은 x 의 같은 이름 속성이다. x 는 "대상의 사슬"로 읽는다.
(variable_declarator name: (object_pattern (shorthand_property_identifier_pattern) @split) value: (_) @split.from)
(variable_declarator name: (object_pattern (pair_pattern key: (property_identifier) @split.key value: (identifier) @split)) value: (_) @split.from)
; for (const x of xs) 의 x 는 xs 의 원소다. 값을 담은 이름(const x = a.b)은 언어마다 따로 적는다(javascript-only.scm, typescript.scm).
(for_in_statement kind: _ left: (identifier) @valued.element operator: "of" right: (_) @value)

; 호출의 첫 인자의 타입. new T() 면 T, 이름 하나면 그 이름에 적힌 타입이다. 첫 인자의 타입을 돌려주는 함수(typescript.scm)를 부른 값의 타입이 된다.
(call_expression arguments: (arguments . (new_expression constructor: (identifier) @arg.new))) @arg
(call_expression arguments: (arguments . (identifier) @arg.name)) @arg

; 값을 낸 호출. 호출 마디와 그 호출의 이름이다. await 와 괄호는 안의 값과 같다.
; await 한 값은 Promise<T> 의 T 다. 돌려주는 타입을 적을 때 Promise<T> 를 T 로 읽으므로 같은 타입이다.
(call_expression function: [(identifier) @chain.name (member_expression property: (property_identifier) @chain.name)]) @chain.call
(await_expression (_) @chain.of) @chain.same
(parenthesized_expression (_) @chain.of) @chain.same

; this 가 새로 정해지는 자리다. 화살표 함수는 바깥의 this 를 그대로 쓴다.
[
  (function_declaration)
  (function_expression)
  (generator_function)
  (generator_function_declaration)
  (method_definition)
  (class_static_block)
] @this.scope

; export default 뒤에 이름 없이 적은 값은 default 라는 이름의 정의다. 이름이 있는 값(export default F)은 그 이름의 정의로 이어진다.
(export_statement "default" @name @local.declaration
  value: [(arrow_function) (function_expression) (generator_function)]) @definition.function
(export_statement "default" @name @local.declaration value: (class)) @definition.class
(export_statement "default" @name @local.declaration value: [(call_expression) (new_expression) (object)]) @definition.variable
; export default new T() 의 값은 T 의 인스턴스다(typescript.scm 의 "적힌 타입").
(export_statement "default" @typed value: (new_expression constructor: (identifier) @type))

; 이 마디 바로 아래의 정의는 멤버다. 주인은 이 마디를 몸통이나 값으로 둔 정의다(클래스, 객체를 담은 변수).
; 객체를 담은 변수는 언어마다 따로 적는다(javascript-only.scm, typescript.scm).
(class_body) @members
; static 을 붙인 멤버는 인스턴스가 아니라 클래스 이름에서 바로 부른다. 그 안의 this 는 클래스다.
[(method_definition "static") (class_static_block)] @static
