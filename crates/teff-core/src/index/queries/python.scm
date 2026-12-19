; Tag query for Python.

; --- definitions -------------------------------------------------------------

(function_definition
  name: (identifier) @name) @definition.function

(class_definition
  name: (identifier) @name) @definition.class

(module
  (expression_statement
    (assignment
      left: (identifier) @name) @definition.const))

; --- call sites --------------------------------------------------------------

(call
  function: (identifier) @name) @reference.call

(call
  function: (attribute
    object: (_) @receiver
    attribute: (identifier) @name)) @reference.call

; --- imports -----------------------------------------------------------------

(import_statement) @import

(import_from_statement) @import

; --- graph edges -------------------------------------------------------------

(function_definition) @test

(class_definition) @test

(class_definition) @impl
