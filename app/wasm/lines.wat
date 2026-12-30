;; JSON parameter line followed by UTF-8. Keys are encoded in form order.
(module
 (@custom "rook.form.v1" "[{\"name\":\"lines\",\"kind\":\"integer\",\"required\":true,\"minimum\":1,\"maximum\":999},{\"name\":\"side\",\"kind\":\"string\",\"required\":true,\"choices\":[\"first\",\"last\"]}]")
 (memory (export "memory") 1)
 (func (export "rook_text_v1") (param $size i32) (result i32)
  (local $p i32) (local $n i32) (local $c i32) (local $last i32)
  (local $start i32) (local $end i32)
  ;; Header contains only one number and 'last' is the only value with an 'a'.
  (block $header (loop $read
    (if (i32.ge_u (local.get $p) (local.get $size)) (then unreachable))
    (local.set $c (i32.load8_u (local.get $p)))
    (local.set $p (i32.add (local.get $p) (i32.const 1)))
    (br_if $header (i32.eq (local.get $c) (i32.const 10)))
    (if (i32.lt_u (i32.sub (local.get $c) (i32.const 48)) (i32.const 10))
      (then (local.set $n (i32.add (i32.mul (local.get $n) (i32.const 10)) (i32.sub (local.get $c) (i32.const 48))))))
    (if (i32.eq (local.get $c) (i32.const 97)) (then (local.set $last (i32.const 1))))
    (br $read)))
  (local.set $start (local.get $p))
  (local.set $end (local.get $size))
  (if (i32.eq (local.get $start) (local.get $size)) (then (return (i32.const 0))))
  (if (local.get $last)
   (then
    (local.set $p (i32.sub (local.get $size) (i32.const 1)))
    (block $done (loop $back
      (br_if $done (i32.le_u (local.get $p) (local.get $start)))
      (local.set $p (i32.sub (local.get $p) (i32.const 1)))
      (if (i32.eq (i32.load8_u (local.get $p)) (i32.const 10))
       (then
        (local.set $n (i32.sub (local.get $n) (i32.const 1)))
        (if (i32.eqz (local.get $n))
          (then (local.set $start (i32.add (local.get $p) (i32.const 1))) (br $done)))))
      (br $back))))
   (else
    (block $done (loop $forward
      (br_if $done (i32.ge_u (local.get $p) (local.get $size)))
      (local.set $c (i32.load8_u (local.get $p)))
      (local.set $p (i32.add (local.get $p) (i32.const 1)))
      (if (i32.eq (local.get $c) (i32.const 10))
       (then
        (local.set $n (i32.sub (local.get $n) (i32.const 1)))
        (if (i32.eqz (local.get $n))
          (then (local.set $end (local.get $p)) (br $done)))))
      (br $forward)))))
  (local.set $n (i32.sub (local.get $end) (local.get $start)))
  (memory.copy (i32.const 0) (local.get $start) (local.get $n))
  (local.get $n)))
