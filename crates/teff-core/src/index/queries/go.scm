; Tag query for Go.

; --- functions ---------------------------------------------------------------

(function_declaration
  name: (identifier) @name) @definition.function

(method_declaration
  name: (field_identifier) @name) @definition.method

; --- types -------------------------------------------------------------------

(type_declaration
  (type_spec
    name: (type_identifier) @name
    type: (struct_type)) @definition.struct)

(type_declaration
  (type_spec
    name: (type_identifier) @name
    type: (interface_type)) @definition.interface)

(type_declaration
  (type_spec
    name: (type_identifier) @name) @definition.type_alias)

; --- values ------------------------------------------------------------------

(const_spec
  name: (identifier) @name) @definition.const

(var_spec
  name: (identifier) @name) @definition.const

; --- call sites --------------------------------------------------------------

(call_expression
  function: (identifier) @name) @reference.call

(call_expression
  function: (selector_expression
    operand: (_) @receiver
    field: (field_identifier) @name)) @reference.call

; --- imports -----------------------------------------------------------------

(import_spec) @import

; --- graph edges -------------------------------------------------------------

(type_identifier) @type.use

(function_declaration) @test
