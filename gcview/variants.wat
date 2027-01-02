;; Hand-written consumer for the WIT interface
;;
;;   variant event {
;;     crossing(tuple<u32, f32, level>),   // enum level { info, warning, alarm }
;;     quiet(checks),                      // flags checks { rising, falling }
;;     message(string),
;;     time(u64),
;;     end,
;;   }
;;   record sample { id: u32, event: event, comment: option<string>, position: list<f32, 3> }
;;   f: func(samples: list<sample>) -> ...
;;
;; The types are the canonical ones of component-model#773. There are several ways to find out the case of a variant,
;; `table`, `test`, `on_cast` and `on_fail` have the same result.
(module
  (type $string (array i8))
  (type $position (array f32))
  (type $tuple (struct (field i32) (field f32) (field i8)))
  (rec
    (type $event (sub (struct (field i8))))
    (type $crossing (sub final $event (struct (field i8) (field (ref $tuple)))))
    (type $quiet (sub final $event (struct (field i8) (field i8))))
    (type $message (sub final $event (struct (field i8) (field (ref $string)))))
    (type $time (sub final $event (struct (field i8) (field i64))))
    (type $end (sub final $event (struct (field i8)))))
  (rec
    (type $comment (sub (struct (field i8))))
    (type $none (sub final $comment (struct (field i8))))
    (type $some (sub final $comment (struct (field i8) (field (ref $string))))))
  (type $sample (struct (field i32) (field (ref $event)) (field (ref $comment)) (field (ref $position))))
  (type $samples (array (ref $sample)))
  (memory 1)

  ;; a number for the contents of each case
  (func $of_crossing (param $c (ref $crossing)) (result i32) (local $t (ref $tuple))
    local.get $c struct.get $crossing 1 local.set $t
    local.get $t struct.get $tuple 0 i32.const 31 i32.mul
    local.get $t struct.get $tuple 1 i32.reinterpret_f32 i32.add i32.const 31 i32.mul
    local.get $t struct.get_u $tuple 2 i32.add)
  (func $of_quiet (param $c (ref $quiet)) (result i32) local.get $c struct.get_u $quiet 1 i32.const 1000 i32.add)
  (func $of_message (param $c (ref $message)) (result i32) local.get $c struct.get $message 1 array.len i32.const 2000 i32.add)
  (func $of_time (param $c (ref $time)) (result i32)
    local.get $c struct.get $time 1 i64.const 32 i64.shr_u i32.wrap_i64 i32.const 31 i32.mul
    local.get $c struct.get $time 1 i32.wrap_i64 i32.add)

  (func $event (param $l (ref $samples)) (param $i i32) (result (ref $event))
    local.get $l local.get $i array.get $samples struct.get $sample 1)

  (func (export "kind") (param $l (ref $samples)) (param $i i32) (result i32)
    local.get $l local.get $i call $event struct.get_u $event 0)
  (func $table (export "table") (param $l (ref $samples)) (param $i i32) (result i32) (local $e (ref $event))
    local.get $l local.get $i call $event local.set $e
    block $invalid block $4 block $3 block $2 block $1 block $0
      local.get $e struct.get_u $event 0 br_table $0 $1 $2 $3 $4 $invalid
    end local.get $e ref.cast (ref $crossing) call $of_crossing return
    end local.get $e ref.cast (ref $quiet) call $of_quiet return
    end local.get $e ref.cast (ref $message) call $of_message return
    end local.get $e ref.cast (ref $time) call $of_time return
    end i32.const 4000 return
    end unreachable)
  (func (export "test") (param $l (ref $samples)) (param $i i32) (result i32) (local $e (ref $event))
    local.get $l local.get $i call $event local.set $e
    local.get $e ref.test (ref $crossing) if local.get $e ref.cast (ref $crossing) call $of_crossing return end
    local.get $e ref.test (ref $quiet) if local.get $e ref.cast (ref $quiet) call $of_quiet return end
    local.get $e ref.test (ref $message) if local.get $e ref.cast (ref $message) call $of_message return end
    local.get $e ref.test (ref $time) if local.get $e ref.cast (ref $time) call $of_time return end
    local.get $e ref.cast (ref $end) drop i32.const 4000)
  (func (export "on_cast") (param $l (ref $samples)) (param $i i32) (result i32)
    block $time (result (ref $time))
      block $message (result (ref $message))
        block $quiet (result (ref $quiet))
          block $crossing (result (ref $crossing))
            local.get $l local.get $i call $event
            br_on_cast $crossing (ref $event) (ref $crossing)
            br_on_cast $quiet (ref $event) (ref $quiet)
            br_on_cast $message (ref $event) (ref $message)
            br_on_cast $time (ref $event) (ref $time)
            ref.cast (ref $end) drop i32.const 4000 return
          end call $of_crossing return
        end call $of_quiet return
      end call $of_message return
    end call $of_time)
  (func (export "on_fail") (param $l (ref $samples)) (param $i i32) (result i32)
    local.get $l local.get $i call $event
    block $next (result (ref $event)) local.get $l local.get $i call $event br_on_cast_fail $next (ref $event) (ref $crossing) call $of_crossing return end drop
    block $next (result (ref $event)) local.get $l local.get $i call $event br_on_cast_fail $next (ref $event) (ref $quiet) call $of_quiet return end drop
    block $next (result (ref $event)) local.get $l local.get $i call $event br_on_cast_fail $next (ref $event) (ref $message) call $of_message return end drop
    block $next (result (ref $event)) local.get $l local.get $i call $event br_on_cast_fail $next (ref $event) (ref $time) call $of_time return end drop
    ref.cast (ref $end) drop i32.const 4000)

  ;; -1 without a comment
  (func (export "comment_len") (param $l (ref $samples)) (param $i i32) (result i32)
    block $none (result (ref $comment))
      local.get $l local.get $i array.get $samples struct.get $sample 2
      br_on_cast_fail $none (ref $comment) (ref $some) struct.get $some 1 array.len return
    end drop i32.const -1)
  ;; these trap if it is another case, or the index is too large
  (func (export "message_byte") (param $l (ref $samples)) (param $i i32) (param $j i32) (result i32)
    local.get $l local.get $i call $event ref.cast (ref $message) struct.get $message 1 local.get $j array.get_u $string)
  (func (export "time") (param $l (ref $samples)) (param $i i32) (result i64)
    local.get $l local.get $i call $event ref.cast (ref $time) struct.get $time 1)
  (func (export "position") (param $l (ref $samples)) (param $i i32) (param $j i32) (result i32)
    local.get $l local.get $i array.get $samples struct.get $sample 3 local.get $j array.get $position i32.reinterpret_f32)

  ;; `table` of all samples
  (func (export "all") (param $l (ref $samples)) (result i32) (local $i i32) (local $sum i32)
    block $done loop $next
      local.get $i local.get $l array.len i32.ge_u br_if $done
      local.get $l local.get $i call $table local.get $sum i32.add local.set $sum
      local.get $i i32.const 1 i32.add local.set $i br $next
    end end local.get $sum)
)
