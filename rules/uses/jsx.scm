; A component's opening tag is a call (rules/jsx.scm), its closing tag repeats it, and any other element name is an HTML element.
(jsx_opening_element name: (identifier) @use.not)
(jsx_self_closing_element name: (identifier) @use.not)
(jsx_closing_element name: [(identifier) @use.not (member_expression object: (identifier) @use.not)])
(jsx_closing_element name: (member_expression property: (property_identifier) @use.not))
(jsx_namespace_name (identifier) @use.not)
