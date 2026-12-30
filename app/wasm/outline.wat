;; Keep ATX headings beginning in column 1. This is a line filter, not a Markdown parser.
(module
 (memory (export "memory") 1)
 (func (export "rook_text_v1") (param $size i32) (result i32)
  (local $src i32) (local $dst i32) (local $start i32) (local $level i32)
  (block $done (loop $line
    (br_if $done (i32.ge_u (local.get $src) (local.get $size)))
    (local.set $start (local.get $src))
    (block $title (loop $prefix
      (br_if $title (i32.ge_u (local.get $src) (local.get $size)))
      (br_if $title (i32.ne (i32.load8_u (local.get $src)) (i32.const 35)))
      (local.set $src (i32.add (local.get $src) (i32.const 1)))
      (br $prefix)))
    (local.set $level (i32.sub (local.get $src) (local.get $start)))
    (if (i32.ne (i32.load8_u (local.get $src)) (i32.const 32))
      (then (local.set $level (i32.const 0))))
    (block $end (loop $scan
      (br_if $end (i32.ge_u (local.get $src) (local.get $size)))
      (local.set $src (i32.add (local.get $src) (i32.const 1)))
      (br_if $scan (i32.ne (i32.load8_u (i32.sub (local.get $src) (i32.const 1))) (i32.const 10)))))
    (if (i32.lt_u (i32.sub (local.get $level) (i32.const 1)) (i32.const 6))
     (then
      (memory.copy (local.get $dst) (local.get $start) (i32.sub (local.get $src) (local.get $start)))
      (local.set $dst (i32.add (local.get $dst) (i32.sub (local.get $src) (local.get $start))))))
    (br $line)))
  (local.get $dst)))
