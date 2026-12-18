; Using a component in JSX counts as calling that function. Names starting with a lowercase letter are HTML elements.

((jsx_opening_element name: (identifier) @name) @reference.call
 (#match? @name "^[A-Z]"))
((jsx_self_closing_element name: (identifier) @name) @reference.call
 (#match? @name "^[A-Z]"))
