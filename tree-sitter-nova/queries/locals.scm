; Nova locals for tree-sitter-nova

; ---- scopes ---------------------------------------------------------------
(source_file) @local.scope
(block) @local.scope
(lambda_expression) @local.scope

; ---- definitions ----------------------------------------------------------
(let_statement name: (identifier) @local.definition)
(fn_declaration name: (identifier) @local.definition)
(parameter_list (identifier) @local.definition)
(for_statement first: (identifier) @local.definition)
(for_statement second: (identifier) @local.definition)
(try_statement exception: (identifier) @local.definition)
(struct_declaration name: (identifier) @local.definition)
(struct_field name: (identifier) @local.definition)

; ---- references -----------------------------------------------------------
(identifier) @local.reference
