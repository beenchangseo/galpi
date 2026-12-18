; Java 의 정의, 호출하는 곳, package 문과 import 문을 읽는 규칙이다. 문법 라이브러리가 싣고 있는 규칙은 쓰지 않는다.
; 호출하는 곳을 세는 계약은 measure/truth-java/Truth.java 머리에 있다. 이 규칙은 그 계약과 같은 자리를 같은 열쇠로 적는다.
; 열쇠는 이름이 적힌 줄, 이름, 이름만으로 불렀는지다. 엔진은 이름 마디의 부모가 @reference.call 마디일 때 이름만으로 부른 호출로 읽는다.
; Java 의 a.f() 는 이름 f 의 부모가 호출 마디 자체라서, 대상을 거친 꼴은 인자 목록을 @reference.call 로 적어 그 판정을 거짓으로 만든다.
; 아직 잇지 않는다. 범위, 대상, 적힌 타입은 읽지 않는다.

; 정의. 타입(class, interface, enum, record, 어노테이션 타입), 메서드, 생성자다. 정답(javac)이 정의로 치는 것과 같다.
; 선언의 첫 줄은 어노테이션과 꾸밈말이 시작한 줄이다. 문서 주석은 선언 마디 밖에 있어 들지 않는다. 끝 줄은 닫는 중괄호나 세미콜론의 줄이다.
; record 의 구성 요소와 enum 상수는 정의가 아니다. 정답도 정의로 치지 않는다(구성 요소는 RecordComponent 이고 정의가 아니다, enum 상수는 필드다).
(class_declaration name: (identifier) @name) @definition.class
(interface_declaration name: (identifier) @name) @definition.interface
(enum_declaration name: (identifier) @name) @definition.enum
(record_declaration name: (identifier) @name) @definition.record
(annotation_type_declaration name: (identifier) @name) @definition.annotation
(method_declaration name: (identifier) @name) @definition.method
; 어노테이션 타입에 적은 요소(String value() default "")는 javac 가 메서드로 본다.
(annotation_type_element_declaration name: (identifier) @name) @definition.method
(constructor_declaration name: (identifier) @name) @definition.constructor
; record 의 간결한 생성자(R { ... })도 생성자다.
(compact_constructor_declaration name: (identifier) @name) @definition.constructor

; 멤버. 타입의 몸통 바로 아래 정의가 그 타입의 멤버다. enum 은 상수 뒤의 선언 묶음이 한 겹 더 있다.
; 이름 없는 클래스(new T() { })와 enum 상수의 몸통도 class_body 지만, 그 위가 정의가 아니라 주인이 없다.
[(class_body) (interface_body) (annotation_type_body) (enum_body)] @members
(enum_body_declarations) @members.through
; static 으로 적은 메서드와 클래스는 타입 이름에서 부르는 멤버다. 생성자도 인스턴스가 아니라 타입 이름(new T())으로 부른다.
; 안에 적은 interface, enum, record, 어노테이션 타입과 인터페이스 안의 클래스는 static 을 적지 않아도 static 이다.
(method_declaration (modifiers "static")) @static
(class_declaration (modifiers "static")) @static
[(constructor_declaration) (compact_constructor_declaration) (interface_declaration) (enum_declaration) (record_declaration) (annotation_type_declaration)] @static
(interface_body (class_declaration) @static)
(annotation_type_body (class_declaration) @static)

; 호출하는 곳. 이름 하나로 부른 메서드(f())는 이름만으로 부른 호출이다.
(method_invocation !object name: (identifier) @name) @reference.call
; 대상을 거친 메서드(a.f(), super.f(), T.super.f(), a.<T>f()). 열쇠의 줄은 이름 f 의 줄이다.
(method_invocation object: (_) name: (identifier) @name arguments: (argument_list) @reference.call)
; 다른 생성자를 부르는 첫 문. this(...), super(...) 는 이름만으로 부른 호출이고 바깥 객체를 거친 outer.super(...) 는 아니다.
(explicit_constructor_invocation !object constructor: (_) @name) @reference.call
(explicit_constructor_invocation object: (_) constructor: (_) @name arguments: (argument_list) @reference.call)
; new T(...). 이름은 타입의 마지막 이름이다. 타입 인자(T<A>, T<>)와 어노테이션(new @A T())은 벗긴다. 이름 없는 클래스를 만드는 것도 자리다.
; 타입을 이름 하나로 적었으면 이름만으로 부른 호출이다. 타입 인자를 적은 꼴은 이름의 부모가 generic_type 이라 그 마디를 @reference.call 로 적는다.
; 바깥 객체를 거쳐 만든 것(outer.new T())은 마디가 new 로 시작하지 않는다. 이름만으로 부른 호출이 아니다.
((object_creation_expression type: (type_identifier) @name) @reference.call (#match? @reference.call "^new"))
((object_creation_expression type: (generic_type . (type_identifier) @name) @reference.call) @_new (#match? @_new "^new"))
((object_creation_expression type: [(type_identifier) @name (generic_type . (type_identifier) @name)] arguments: (argument_list) @reference.call) @_new (#not-match? @_new "^new"))
; 이름에 점을 적은 타입(new a.b.T(), new Outer.Inner<A>())은 이름만으로 부른 호출이 아니다.
(object_creation_expression type: [
  (scoped_type_identifier (type_identifier) @name .)
  (generic_type (scoped_type_identifier (type_identifier) @name .))
] arguments: (argument_list) @reference.call)
; 자리가 아닌 것: 메서드 참조(T::f, T::new), 어노테이션, 인자를 적은 enum 상수(RED("r")), 배열을 만드는 식(new T[n]). 규칙을 두지 않는다.

; 파일이 속한 패키지. 맨 바깥 타입과 함께 내보내는 이름이 된다(`extract.rs` 의 `type_facts`). 앞에 붙은 어노테이션(package-info.java)은 읽지 않는다.
(package_declaration [(identifier) (scoped_identifier)] @package)

; import 문. 적힌 이름과, 끝의 `.*` 와, static 이다.
; Java 의 import 에는 붙이는 이름이 없다. 그 자리(@import.alias)에 static 낱말을 적어 static import 를 가른다(`extract.rs` 의 `type_facts`).
(import_declaration
  "static"? @import.alias
  [(identifier) (scoped_identifier)] @import.module
  (asterisk)? @import.star)
