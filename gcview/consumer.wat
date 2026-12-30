;; Hand-written consumer for the WIT interface
;;
;;   record reading {
;;     sensor: string,
;;     time: u64,
;;     temp: f32,
;;     door-open: bool,
;;     samples: list<u16>,
;;   }
;;   summarize: func(readings: list<reading>) -> ...
;;
;; Only standard Wasm 3.0 GC instructions are used. The lowering pass turns every
;; reference into the address of flat data in a shared memory block.
(module
  (type $string (array i8))
  (type $u16s (array i16))
  (type $reading (struct
    (field (ref $string)) (field i64) (field f32) (field i8) (field (ref $u16s))))
  (type $readings (array (ref $reading)))
  (memory 1)

  (func $count (export "count") (param $rs (ref $readings)) (result i32)
    local.get $rs
    array.len)

  ;; sum of all samples of all readings (list<record> with a nested list<u16>)
  (func $sum_samples (export "sum_samples") (param $rs (ref $readings)) (result i32)
    (local $i i32) (local $j i32) (local $sum i32) (local $s (ref $u16s))
    block $done
      loop $outer
        local.get $i
        local.get $rs
        array.len
        i32.ge_u
        br_if $done
        local.get $rs
        local.get $i
        array.get $readings
        struct.get $reading 4
        local.set $s
        i32.const 0
        local.set $j
        block $inner_done
          loop $inner
            local.get $j
            local.get $s
            array.len
            i32.ge_u
            br_if $inner_done
            local.get $sum
            local.get $s
            local.get $j
            array.get_u $u16s
            i32.add
            local.set $sum
            local.get $j
            i32.const 1
            i32.add
            local.set $j
            br $inner
          end
        end
        local.get $i
        i32.const 1
        i32.add
        local.set $i
        br $outer
      end
    end
    local.get $sum)

  ;; index of the hottest reading, -1 if there is none
  (func $hottest (export "hottest") (param $rs (ref $readings)) (result i32)
    (local $i i32) (local $best i32) (local $max f32)
    i32.const -1
    local.set $best
    block $done
      loop $next
        local.get $i
        local.get $rs
        array.len
        i32.ge_u
        br_if $done
        local.get $best
        i32.const 0
        i32.lt_s
        if (result i32)
          i32.const 1
        else
          local.get $rs
          local.get $i
          array.get $readings
          struct.get $reading 2
          local.get $max
          f32.gt
        end
        if
          local.get $rs
          local.get $i
          array.get $readings
          struct.get $reading 2
          local.set $max
          local.get $i
          local.set $best
        end
        local.get $i
        i32.const 1
        i32.add
        local.set $i
        br $next
      end
    end
    local.get $best)

  ;; single fields; index errors must trap
  (func $sensor (param $rs (ref $readings)) (param $i i32) (result (ref $string))
    local.get $rs
    local.get $i
    array.get $readings
    struct.get $reading 0)
  (func (export "name_len") (param $rs (ref $readings)) (param $i i32) (result i32)
    local.get $rs
    local.get $i
    call $sensor
    array.len)
  (func (export "name_byte") (param $rs (ref $readings)) (param $i i32) (param $j i32) (result i32)
    local.get $rs
    local.get $i
    call $sensor
    local.get $j
    array.get_u $string)
  (func (export "time") (param $rs (ref $readings)) (param $i i32) (result i64)
    local.get $rs
    local.get $i
    array.get $readings
    struct.get $reading 1)
  (func (export "door") (param $rs (ref $readings)) (param $i i32) (result i32)
    local.get $rs
    local.get $i
    array.get $readings
    struct.get_u $reading 3)
)
