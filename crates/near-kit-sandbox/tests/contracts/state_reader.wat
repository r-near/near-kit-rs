;; A view that returns the value stored under the key it gets as input, or
;; nothing if there is none. Built into state_reader.wasm with `wat2wasm`.
(module
  (import "env" "input" (func $input (param i64)))
  (import "env" "storage_read"
    (func $storage_read (param i64 i64 i64) (result i64)))
  (import "env" "read_register" (func $read_register (param i64 i64)))
  (import "env" "register_len" (func $register_len (param i64) (result i64)))
  (import "env" "value_return" (func $value_return (param i64 i64)))
  (memory (export "memory") 1)
  (func (export "read")
    (call $input (i64.const 0))
    ;; A key length of u64::MAX reads the key from register 0.
    (if (i64.eq
          (call $storage_read (i64.const -1) (i64.const 0) (i64.const 1))
          (i64.const 1))
      (then
        (call $read_register (i64.const 1) (i64.const 0))
        (call $value_return (call $register_len (i64.const 1)) (i64.const 0)))))
)
