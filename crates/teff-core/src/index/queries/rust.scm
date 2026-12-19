; Tag query for Rust. Capture contract: @definition.<kind>, @name,
; @reference.call with optional @receiver, @import with @import.source / name / alias.

; --- functions ---------------------------------------------------------------

(function_item
  name: (identifier) @name) @definition.function

; --- types -------------------------------------------------------------------

(struct_item
  name: (type_identifier) @name) @definition.struct

(enum_item
  name: (type_identifier) @name) @definition.enum

(trait_item
  name: (type_identifier) @name) @definition.trait

(type_item
  name: (type_identifier) @name) @definition.type_alias

(mod_item
  name: (identifier) @name) @definition.module

; --- values ------------------------------------------------------------------

(const_item
  name: (identifier) @name) @definition.const

(static_item
  name: (identifier) @name) @definition.const

; --- call sites --------------------------------------------------------------

(call_expression
  function: (identifier) @name) @reference.call

(call_expression
  function: (scoped_identifier
    path: (_) @receiver
    name: (identifier) @name)) @reference.call

(call_expression
  function: (field_expression
    value: (_) @receiver
    field: (field_identifier) @name)) @reference.call

; --- imports -----------------------------------------------------------------

(use_declaration) @import

; --- graph edges -------------------------------------------------------------

(type_identifier) @type.use

(impl_item) @impl

(function_item) @test
