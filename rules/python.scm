; Python 의 정의, 호출, 범위, 적힌 타입, import 를 읽는 규칙이다. 문법 라이브러리가 싣고 있는 규칙은 쓰지 않는다.

; 정의. 꾸민 함수(@d def f)는 꾸밈까지가 정의다. 클래스는 꾸며도 class 마디가 정의다. 멤버의 주인을 class 마디에서 찾는다.
(module (function_definition name: (identifier) @name) @definition.function)
(block (function_definition name: (identifier) @name) @definition.function)
(decorated_definition definition: (function_definition name: (identifier) @name)) @definition.function
(class_definition name: (identifier) @name) @definition.class
; 클래스 몸통 바로 아래의 함수는 메서드다.
(class_definition body: (block [
  (function_definition name: (identifier) @name) @definition.method
  (decorated_definition definition: (function_definition name: (identifier) @name)) @definition.method
]))
; 클래스 몸통의 조건문 안에 적은 함수도 메서드다(if TYPE_CHECKING: 아래의 선언).
(class_definition body: (block (if_statement [
  (block [
    (function_definition name: (identifier) @name) @definition.method
    (decorated_definition definition: (function_definition name: (identifier) @name)) @definition.method
  ])
  (_ (block [
    (function_definition name: (identifier) @name) @definition.method
    (decorated_definition definition: (function_definition name: (identifier) @name)) @definition.method
  ]))
])))
; 파일 맨 바깥의 변수는 정의다. 조건문과 try 안에서 담은 것도 모듈의 변수다.
(module (expression_statement (assignment left: (identifier) @name) @definition.variable))
(module (if_statement consequence: (block (expression_statement (assignment left: (identifier) @name) @definition.variable))))
(module (if_statement alternative: (_ (block (expression_statement (assignment left: (identifier) @name) @definition.variable)))))
(module (try_statement (block (expression_statement (assignment left: (identifier) @name) @definition.variable))))
(module (try_statement (_ (block (expression_statement (assignment left: (identifier) @name) @definition.variable)))))

; 범위. 함수, lambda, 컴프리헨션이 범위다. 조건문과 반복문은 범위가 아니다.
[(function_definition) (lambda) (list_comprehension) (set_comprehension) (dictionary_comprehension) (generator_expression)] @local.scope
; 클래스 몸통에서 묶은 이름은 그 안의 함수에서 보이지 않는다. 메서드 안의 open() 은 같은 클래스의 메서드 open 이 아니다.
(class_definition) @local.scope.own

; 선언한 이름은 그 선언을 감싼 범위에 묶인다.
(function_definition name: (identifier) @local.declaration)
(class_definition name: (identifier) @local.declaration)
; 값을 담아 묶는 이름. 놓치면 안쪽에서 다시 묶은 이름을 부른 호출을 바깥의 정의로 잘못 잇는다.
(parameters [
  (identifier) @local.definition
  (typed_parameter (identifier) @local.definition)
  (default_parameter name: (identifier) @local.definition)
  (typed_default_parameter name: (identifier) @local.definition)
  (list_splat_pattern (identifier) @local.definition)
  (dictionary_splat_pattern (identifier) @local.definition)
  (typed_parameter (list_splat_pattern (identifier) @local.definition))
  (typed_parameter (dictionary_splat_pattern (identifier) @local.definition))
])
(lambda_parameters [
  (identifier) @local.definition
  (default_parameter name: (identifier) @local.definition)
  (list_splat_pattern (identifier) @local.definition)
  (dictionary_splat_pattern (identifier) @local.definition)
])
(assignment left: (identifier) @local.definition)
(augmented_assignment left: (identifier) @local.definition)
(named_expression name: (identifier) @local.definition)
(for_statement left: (identifier) @local.definition)
(for_in_clause left: (identifier) @local.definition)
; a, b = x 와 for a, (b, c) in xs 와 [a, *rest] = x
[(pattern_list (identifier) @local.definition) (tuple_pattern (identifier) @local.definition) (list_pattern (identifier) @local.definition)]
[(pattern_list (list_splat_pattern (identifier) @local.definition)) (tuple_pattern (list_splat_pattern (identifier) @local.definition)) (list_pattern (list_splat_pattern (identifier) @local.definition))]
; with f() as x 와 except E as x
(as_pattern alias: (as_pattern_target (identifier) @local.definition))
; match 의 case 가 묶는 이름. 점 없는 이름 하나는 값을 견주는 것이 아니라 받는 이름이다.
(case_pattern (dotted_name . (identifier) @local.definition .))
(keyword_pattern (dotted_name . (identifier) @local.definition .))
(splat_pattern (identifier) @local.definition)
(as_pattern (case_pattern) (identifier) @local.definition)

; 호출. 이름만으로 부른 것과 대상을 거쳐 부른 것이다. 괄호 없는 꾸밈(@f)은 호출이 아니다.
(call function: (identifier) @name) @reference.call
(call function: (attribute object: (_) @receiver attribute: (identifier) @name)) @reference.call

; 대상의 사슬. a.b.c.f() 의 대상은 a 에서 속성 b, c 를 차례로 거친 값이고, a[i] 는 a 의 원소다.
; 사슬의 처음은 이름 하나, super(), 함수가 돌려준 값이다. 메서드의 첫 매개변수(self, cls)는 아래 "메서드" 규칙이 그 클래스로 읽는다.
(attribute object: (_) @hop.of attribute: (identifier) @hop.key) @hop
(subscript value: (_) @hop.of) @hop
(attribute object: (identifier) @base.name)
(subscript value: (identifier) @base.name)
; super(T, self) 는 T 다음의 조상에서 찾는다. 인자 없는 super() 만 읽는다.
((call function: (identifier) @base.super arguments: (argument_list "(" . ")")) @base.at (#eq? @base.super "super"))
; 사슬이 값을 담는 자리에서 바로 시작할 때(x = y, for x in xs, with y as x, (x).f(), await x).
(assignment right: (identifier) @base.name)
(with_item value: (as_pattern . (identifier) @base.name))
(for_statement right: (identifier) @base.name)
(parenthesized_expression (identifier) @base.name)
(await (identifier) @base.name)

; 값을 낸 호출. 호출 마디와 그 호출의 이름이다. await 와 괄호는 안의 값과 같다.
(call function: [(identifier) @chain.name (attribute attribute: (identifier) @chain.name)]) @chain.call
(await (_) @chain.of) @chain.same
(parenthesized_expression (_) @chain.of) @chain.same

; 메서드. 클래스 몸통 바로 아래의 정의는 멤버다. 인스턴스에서도(self.f()), 클래스 이름에서도(C.f()) 부른다.
(class_definition body: (block) @members.shared)
(class_definition body: (block (if_statement [(block) @members.through (_ (block) @members.through)])))
; 메서드의 첫 매개변수는 그 클래스의 인스턴스(self)거나 클래스(cls)다. 꾸민 메서드는 @staticmethod 일 수 있어 관례의 이름일 때만 그렇게 읽는다.
(class_definition body: (block (function_definition parameters: (parameters . (identifier) @this.name)) @this.scope))
((class_definition body: (block (decorated_definition definition: (function_definition parameters: (parameters . (identifier) @this.name))) @this.scope))
  (#any-of? @this.name "self" "cls" "mcs" "mcls" "metacls" "klass"))
((class_definition body: (block (if_statement [
  (block [
    (function_definition parameters: (parameters . (identifier) @this.name)) @this.scope
    (decorated_definition definition: (function_definition parameters: (parameters . (identifier) @this.name))) @this.scope
  ])
  (_ (block [
    (function_definition parameters: (parameters . (identifier) @this.name)) @this.scope
    (decorated_definition definition: (function_definition parameters: (parameters . (identifier) @this.name))) @this.scope
  ]))
]))) (#any-of? @this.name "self" "cls" "mcs" "mcls" "metacls" "klass"))

; 적힌 타입. 이름 하나로 읽는 꼴은 T, m.T, "T", T | None, None | T, Optional[T], T[...] 다.
; Optional 처럼 안의 타입을 그대로 감싼 것(@_wrap)은 안의 타입으로 읽는다. 점으로 이은 이름(m.T)은 엔진이 import 로 푼다.
(typed_parameter (identifier) @typed type: (type [
  (identifier) @type
  (attribute) @type
  (string (string_content) @type)
  (binary_operator left: [(identifier) (attribute)] @type right: (none))
  (binary_operator left: (none) right: [(identifier) (attribute)] @type)
  (generic_type (identifier) @_wrap (type_parameter . (type [(identifier) (attribute)] @type)))
  (subscript value: (attribute attribute: (identifier) @_wrap) subscript: [(identifier) (attribute)] @type)
  (generic_type . (identifier) @type)
  (subscript value: (attribute) @type)
]) (#any-of? @_wrap "Optional" "ClassVar" "Final" "Annotated" "Required" "NotRequired" "ReadOnly" "InitVar")
  (#match? @type "^[A-Za-z_][A-Za-z0-9_]*([.][A-Za-z_][A-Za-z0-9_]*)*$") (#not-match? @type "(^|[.])(Optional|ClassVar|Final|Annotated|Required|NotRequired|ReadOnly|InitVar)$"))
(typed_default_parameter name: (identifier) @typed type: (type [
  (identifier) @type
  (attribute) @type
  (string (string_content) @type)
  (binary_operator left: [(identifier) (attribute)] @type right: (none))
  (binary_operator left: (none) right: [(identifier) (attribute)] @type)
  (generic_type (identifier) @_wrap (type_parameter . (type [(identifier) (attribute)] @type)))
  (subscript value: (attribute attribute: (identifier) @_wrap) subscript: [(identifier) (attribute)] @type)
  (generic_type . (identifier) @type)
  (subscript value: (attribute) @type)
]) (#any-of? @_wrap "Optional" "ClassVar" "Final" "Annotated" "Required" "NotRequired" "ReadOnly" "InitVar")
  (#match? @type "^[A-Za-z_][A-Za-z0-9_]*([.][A-Za-z_][A-Za-z0-9_]*)*$") (#not-match? @type "(^|[.])(Optional|ClassVar|Final|Annotated|Required|NotRequired|ReadOnly|InitVar)$"))
(assignment left: (identifier) @typed type: (type [
  (identifier) @type
  (attribute) @type
  (string (string_content) @type)
  (binary_operator left: [(identifier) (attribute)] @type right: (none))
  (binary_operator left: (none) right: [(identifier) (attribute)] @type)
  (generic_type (identifier) @_wrap (type_parameter . (type [(identifier) (attribute)] @type)))
  (subscript value: (attribute attribute: (identifier) @_wrap) subscript: [(identifier) (attribute)] @type)
  (generic_type . (identifier) @type)
  (subscript value: (attribute) @type)
]) (#any-of? @_wrap "Optional" "ClassVar" "Final" "Annotated" "Required" "NotRequired" "ReadOnly" "InitVar")
  (#match? @type "^[A-Za-z_][A-Za-z0-9_]*([.][A-Za-z_][A-Za-z0-9_]*)*$") (#not-match? @type "(^|[.])(Optional|ClassVar|Final|Annotated|Required|NotRequired|ReadOnly|InitVar)$"))
; 클래스를 불러 만든 값을 담은 이름(x = T())은 T 의 인스턴스다. 대문자로 시작하는 이름만 클래스로 읽는다.
; 소문자 이름을 부른 값은 함수가 돌려준 값으로 읽는다(아래 "값을 담은 이름").
; 타입을 적은 이름(x: T = U())은 적은 타입이 먼저다.
((assignment left: (identifier) @typed !type right: (call function: (identifier) @type)) (#match? @type "^_*[A-Z]"))
; 값을 담은 이름. 타입은 그 값을 낸 호출이 이어진 정의가 돌려주는 타입이다.
(assignment left: (identifier) @valued right: (_) @value)
; with f() as x 의 x 는 f() 가 돌려준 값의 __enter__() 가 돌려준 값이다. async with 는 __aenter__() 다.
(with_statement . "with" (with_clause (with_item value: (as_pattern (_) @value alias: (as_pattern_target (identifier) @valued.via.__enter__)))))
(with_statement . "async" (with_clause (with_item value: (as_pattern (_) @value alias: (as_pattern_target (identifier) @valued.via.__aenter__)))))
; __enter__ 가 돌려주는 타입. 적은 타입, Self, 적지 않고 self 를 돌려주는 것이다.
((function_definition name: (identifier) @field.call return_type: (type [
  (identifier) @type
  (attribute) @type
  (string (string_content) @type)
  (generic_type . (identifier) @type)
  (subscript value: (attribute) @type)
])) (#any-of? @field.call "__enter__" "__aenter__")
  (#match? @type "^[A-Za-z_][A-Za-z0-9_]*([.][A-Za-z_][A-Za-z0-9_]*)*$") (#not-match? @type "(^|[.])Self$"))
((class_definition name: (identifier) @type body: (block (function_definition name: (identifier) @field.call return_type: (type [
  (identifier) @_self
  (string (string_content) @_self)
  (attribute attribute: (identifier) @_self)
])))) (#any-of? @field.call "__enter__" "__aenter__") (#eq? @_self "Self"))
((class_definition name: (identifier) @type body: (block (function_definition name: (identifier) @field.call !return_type
  body: (block (return_statement (identifier) @_self) .))))
  (#any-of? @field.call "__enter__" "__aenter__") (#eq? @_self "self"))

; 속성. 클래스 몸통에 적은 것(x: T)과 메서드 안에서 self 나 cls 에 담은 것(self.x = v)이다.
; 타입을 읽지 못해도 이름을 적어 둔다. 그 이름의 멤버를 조상에서 찾지 않으려는 것이다.
(class_definition body: (block (expression_statement (assignment left: (identifier) @field))))
(class_definition body: (block (expression_statement (assignment left: (identifier) @field type: (type [
  (identifier) @type
  (attribute) @type
  (string (string_content) @type)
  (binary_operator left: [(identifier) (attribute)] @type right: (none))
  (binary_operator left: (none) right: [(identifier) (attribute)] @type)
  (generic_type (identifier) @_wrap (type_parameter . (type [(identifier) (attribute)] @type)))
  (subscript value: (attribute attribute: (identifier) @_wrap) subscript: [(identifier) (attribute)] @type)
  (generic_type . (identifier) @type)
  (subscript value: (attribute) @type)
])))) (#any-of? @_wrap "Optional" "ClassVar" "Final" "Annotated" "Required" "NotRequired" "ReadOnly" "InitVar")
  (#match? @type "^[A-Za-z_][A-Za-z0-9_]*([.][A-Za-z_][A-Za-z0-9_]*)*$") (#not-match? @type "(^|[.])(Optional|ClassVar|Final|Annotated|Required|NotRequired|ReadOnly|InitVar)$"))
((assignment left: (attribute object: (identifier) @_self attribute: (identifier) @field)) (#any-of? @_self "self" "cls"))
((assignment left: (attribute object: (identifier) @_self attribute: (identifier) @field) type: (type [
  (identifier) @type
  (attribute) @type
  (string (string_content) @type)
  (binary_operator left: [(identifier) (attribute)] @type right: (none))
  (binary_operator left: (none) right: [(identifier) (attribute)] @type)
  (generic_type (identifier) @_wrap (type_parameter . (type [(identifier) (attribute)] @type)))
  (subscript value: (attribute attribute: (identifier) @_wrap) subscript: [(identifier) (attribute)] @type)
  (generic_type . (identifier) @type)
  (subscript value: (attribute) @type)
])) (#any-of? @_self "self" "cls") (#any-of? @_wrap "Optional" "ClassVar" "Final" "Annotated" "Required" "NotRequired" "ReadOnly" "InitVar")
  (#match? @type "^[A-Za-z_][A-Za-z0-9_]*([.][A-Za-z_][A-Za-z0-9_]*)*$") (#not-match? @type "(^|[.])(Optional|ClassVar|Final|Annotated|Required|NotRequired|ReadOnly|InitVar)$"))
((assignment left: (attribute object: (identifier) @_self attribute: (identifier) @field.valued) !type right: (call function: (identifier) @type))
  (#any-of? @_self "self" "cls") (#match? @type "^_*[A-Z]"))
((assignment left: (attribute object: (identifier) @_self attribute: (identifier) @field.valued) !type right: (call function: (attribute) @type))
  (#any-of? @_self "self" "cls") (#match? @type "^[A-Za-z_][A-Za-z0-9_]*([.][A-Za-z_][A-Za-z0-9_]*)*[.]_*[A-Z][A-Za-z0-9_]*$"))
; 클래스 몸통에서 클래스를 담은 속성(client_class = Client)은 부르면 그 클래스의 인스턴스가 나온다.
((class_definition body: (block (expression_statement (assignment left: (identifier) @field.call !type right: (identifier) @type))))
  (#match? @type "^_*[A-Z]"))
; 함수가 돌려준 값을 담은 속성. 같은 클래스 안의 self.x.f() 는 그 값을 낸 호출을 거친다.
((assignment left: (attribute object: (identifier) @_self attribute: (identifier) @valued) right: (_) @value) (#any-of? @_self "self" "cls"))
; @property 로 꾸민 메서드는 돌려주는 타입의 속성이다.
((decorated_definition
  (decorator [(identifier) @_property (attribute attribute: (identifier) @_property)])
  definition: (function_definition name: (identifier) @field return_type: (type [
    (identifier) @type
    (attribute) @type
    (string (string_content) @type)
    (binary_operator left: [(identifier) (attribute)] @type right: (none))
    (binary_operator left: (none) right: [(identifier) (attribute)] @type)
    (generic_type (identifier) @_wrap (type_parameter . (type [(identifier) (attribute)] @type)))
    (subscript value: (attribute attribute: (identifier) @_wrap) subscript: [(identifier) (attribute)] @type)
    (generic_type . (identifier) @type)
    (subscript value: (attribute) @type)
  ])))
  (#any-of? @_property "property" "cached_property") (#any-of? @_wrap "Optional" "ClassVar" "Final" "Annotated" "Required" "NotRequired" "ReadOnly" "InitVar")
  (#match? @type "^[A-Za-z_][A-Za-z0-9_]*([.][A-Za-z_][A-Za-z0-9_]*)*$") (#not-match? @type "(^|[.])(Optional|ClassVar|Final|Annotated|Required|NotRequired|ReadOnly|InitVar)$"))
; 조상. 이름으로 적은 것(Base, m.Base)과 타입 인자를 붙인 것(Base[T])이다. 멤버는 적은 차례대로 찾는다.
((class_definition superclasses: (argument_list [(identifier) @type (attribute) @type (subscript value: [(identifier) (attribute)] @type)])) @extends.ordered
  (#match? @type "^[A-Za-z_][A-Za-z0-9_]*([.][A-Za-z_][A-Za-z0-9_]*)*$"))

; 돌려주는 값. 적힌 반환 타입이 먼저다. 적지 않았으면 몸통의 return 이 하나일 때 그 값의 타입이다.
(function_definition) @returns.scope
(function_definition return_type: (_)) @returns.written
(function_definition return_type: (type [
  (identifier) @type
  (attribute) @type
  (string (string_content) @type)
  (binary_operator left: [(identifier) (attribute)] @type right: (none))
  (binary_operator left: (none) right: [(identifier) (attribute)] @type)
  (generic_type (identifier) @_wrap (type_parameter . (type [(identifier) (attribute)] @type)))
  (subscript value: (attribute attribute: (identifier) @_wrap) subscript: [(identifier) (attribute)] @type)
  (generic_type . (identifier) @type)
  (subscript value: (attribute) @type)
]) (#any-of? @_wrap "Optional" "ClassVar" "Final" "Annotated" "Required" "NotRequired" "ReadOnly" "InitVar")
  (#match? @type "^[A-Za-z_][A-Za-z0-9_]*([.][A-Za-z_][A-Za-z0-9_]*)*$") (#not-match? @type "(^|[.])(Optional|ClassVar|Final|Annotated|Required|NotRequired|ReadOnly|InitVar)$") (#not-match? @type "(^|[.])Self$")) @returns
; 클래스를 부르면 그 클래스의 인스턴스가 나온다.
(class_definition name: (identifier) @type) @returns
; Self 를 돌려준다고 적은 메서드는 그 클래스의 인스턴스를 돌려준다.
((class_definition name: (identifier) @type body: (block [
  (function_definition return_type: (type [(identifier) @_self (string (string_content) @_self) (attribute attribute: (identifier) @_self)])) @returns
  (decorated_definition definition: (function_definition return_type: (type [(identifier) @_self (string (string_content) @_self) (attribute attribute: (identifier) @_self)])) @returns)
])) (#eq? @_self "Self"))
(return_statement) @return
(return_statement (identifier) @returned) @return
((return_statement (call function: (identifier) @type)) @return (#match? @type "^_*[A-Z]"))
((return_statement (call function: (attribute) @type)) @return (#match? @type "^[A-Za-z_][A-Za-z0-9_]*([.][A-Za-z_][A-Za-z0-9_]*)*[.]_*[A-Z][A-Za-z0-9_]*$"))
(return_statement [(call) (await)] @returned.call) @return

; import. 엔진은 이것으로 가져오는 이름과 내보내는 이름을 만든다. 파일 맨 바깥에서 가져온 이름은 그 모듈의 이름이기도 하다.
(import_statement name: (dotted_name) @import.module)
(import_statement name: (aliased_import name: (dotted_name) @import.module alias: (identifier) @import.alias))
(import_from_statement module_name: (_) @import.from name: (dotted_name) @import.name)
(import_from_statement module_name: (_) @import.from name: (aliased_import name: (dotted_name) @import.name alias: (identifier) @import.alias))
(import_from_statement module_name: (_) @import.from (wildcard_import) @import.star)
