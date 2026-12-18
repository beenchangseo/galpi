; JSX 에서 컴포넌트를 쓰는 것은 그 함수를 부르는 것으로 센다. 소문자로 시작하는 이름은 HTML 요소다.

((jsx_opening_element name: (identifier) @name) @reference.call
 (#match? @name "^[A-Z]"))
((jsx_self_closing_element name: (identifier) @name) @reference.call
 (#match? @name "^[A-Z]"))
