; Tag query for JavaScript. `.jsx` uses this grammar.

; --- functions ---------------------------------------------------------------

(function_declaration
  name: (identifier) @name) @definition.function

(generator_function_declaration
  name: (identifier) @name) @definition.function

(lexical_declaration
  (variable_declarator
    name: (identifier) @name
    value: [(arrow_function) (function_expression)])) @definition.function

; --- classes and their members -----------------------------------------------

(class_declaration
  name: (identifier) @name) @definition.class

(method_definition
  name: (property_identifier) @name) @definition.method

; --- values ------------------------------------------------------------------

(lexical_declaration
  (variable_declarator
    name: (identifier) @name)) @definition.const

; --- call sites --------------------------------------------------------------

(call_expression
  function: (identifier) @name) @reference.call

(call_expression
  function: (member_expression
    object: (_) @receiver
    property: (property_identifier) @name)) @reference.call

(new_expression
  constructor: (identifier) @name) @reference.call

; --- imports -----------------------------------------------------------------

(import_statement) @import

; --- graph edges -------------------------------------------------------------

(class_declaration) @impl

(call_expression
  function: (identifier)) @test
