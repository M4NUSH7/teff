; Tag query for TSX. Same node types as TypeScript plus JSX; definition
; and call captures match typescript.scm.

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
  name: (type_identifier) @name) @definition.class

(abstract_class_declaration
  name: (type_identifier) @name) @definition.class

(method_definition
  name: (property_identifier) @name) @definition.method

(abstract_method_signature
  name: (property_identifier) @name) @definition.method

; --- types -------------------------------------------------------------------

(interface_declaration
  name: (type_identifier) @name) @definition.interface

(method_signature
  name: (property_identifier) @name) @definition.method

(type_alias_declaration
  name: (type_identifier) @name) @definition.type_alias

(enum_declaration
  name: (identifier) @name) @definition.enum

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

(type_identifier) @type.use

(class_declaration) @impl

(abstract_class_declaration) @impl

(call_expression
  function: (identifier)) @test
