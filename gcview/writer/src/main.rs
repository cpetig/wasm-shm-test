//! Blocks for `test.mjs`, written and checked by flat-types-rust: `cargo run > ../blocks.txt`
//!
//! One line for each block: name, schema, contents, its value as JSON (a variant is `[case, payload]`, a
//! string its bytes), and damaged copies with the verdict of the checker: `position=byte,..:0|1`
use flat::schema::Schema;
use flat::{Assign, Creator, Error, Fill, Flat, Tuple2, Tuple3, Tuple4, Tuple5, View};

type Text = flat::String<u32>;
type List<T> = flat::Vec<T, u32>;

/// `reading` of examples/typed
type Reading = Tuple4<u32, Text, List<f32>, flat::Option<Text>>;
/// the same with a list of fixed length, and all sizes of numbers
type Numbers = Tuple5<i8, u16, [f32; 3], i64, f64>;
/// `table` of examples/typed: lists of fixed length which refer to other data, or contain each other
type Table = Tuple2<[[f32; 3]; 2], [Text; 2]>;
/// nested variants, with and without a payload
type Answer = flat::Result<flat::Option<u64>, Tuple3<bool, char, List<i16>>>;
/// the largest payload isn't the one with the largest alignment, so there is padding at the end
type Padded = flat::Result<u64, Tuple3<u32, u32, u32>>;

#[repr(align(8))]
struct Block([u8; 1024]);

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn json(text: &str) -> String {
    format!("{:?}", text.as_bytes()).replace(' ', "")
}

/// xorshift, to avoid a dependency
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 32) as usize % limit
    }
}

fn write<T: Flat>(
    name: &str,
    value: String,
    fill: impl for<'a> FnOnce(Creator<'a, T>) -> Result<View<'a, T>, Error>,
) -> Result<(), Error> {
    let mut block = Block([0; 1024]);
    let size = fill(Creator::new(&mut block.0))?.len();
    let mut bytes = Vec::new();
    T::schema(&mut bytes);
    let schema = Schema::parse(&bytes).expect("valid schema");
    assert!(schema.check(&block.0[..size]));
    let mut random = Random(0x2545_f491_4f6c_dd1d);
    let damaged: Vec<String> = (0..300)
        .map(|_| {
            let mut copy = Block(block.0);
            let changes: Vec<String> = (0..1 + random.below(2))
                .map(|_| {
                    let at = random.below(size);
                    copy.0[at] = match random.below(4) {
                        0 => random.below(256) as u8,
                        1 => copy.0[at] ^ 1 << random.below(8),
                        2 => random.below(4) as u8,
                        _ => copy.0[at].wrapping_add(8), // longer, so it overlaps the next one
                    };
                    format!("{at}={}", copy.0[at])
                })
                .collect();
            let valid = schema.check(&copy.0[..size]);
            format!("{}:{}", changes.join(","), valid as u8)
        })
        .collect();
    println!(
        "{name} {} {} {value} {}",
        hex(&bytes),
        hex(&block.0[..size]),
        damaged.join(";")
    );
    Ok(())
}

fn numbers<'a>(w: Creator<'a, Padded>, [a, b, c]: [u32; 3]) -> Result<View<'a, Padded>, Error> {
    w.err(|mut w| {
        w.set_0(|w| w.set(a))?;
        w.set_1(|w| w.set(b))?;
        w.set_2(|w| w.set(c))?;
        w.finish()
    })
}

fn main() -> Result<(), Error> {
    let readings: [(u32, &str, &[f32], Option<&str>); 3] = [
        (7, "north", &[1.5, 2.0], Some("ok")),
        (8, "", &[], None),
        (9, "süd", &[4.0, -1.0, 0.25], Some("")),
    ];
    let value = (readings.iter())
        .map(|(id, name, samples, comment)| {
            let comment = comment.map_or("[0]".into(), |c| format!("[1,{}]", json(c)));
            format!("[{id},{},{samples:?},{comment}]", json(name)).replace(' ', "")
        })
        .collect::<Vec<_>>();
    write::<List<Reading>>("readings", format!("[{}]", value.join(",")), |mut list| {
        list.allocate(readings.len())?;
        for (id, name, samples, comment) in readings {
            list.push(|mut w| {
                w.set_0(|w| w.set(id))?;
                w.set_1(|w| w.set(name))?;
                w.set_2(|w| w.copy_from_slice(samples))?;
                w.set_3(|w| match comment {
                    Some(text) => w.some(|w| w.set(text)),
                    None => w.none(),
                })?;
                w.finish()
            })?;
        }
        list.finish()
    })?;
    write::<Numbers>(
        "numbers",
        "[-5,65535,[1.5,-2,0.25],-9,1e300]".into(),
        |mut w| {
            w.set_0(|w| w.set(-5))?;
            w.set_1(|w| w.set(65535))?;
            w.set_2(|mut w| {
                for n in [1.5, -2.0, 0.25] {
                    w.push(|w| w.set(n))?;
                }
                w.finish()
            })?;
            w.set_3(|w| w.set(-9))?;
            w.set_4(|w| w.set(1e300))?;
            w.finish()
        },
    )?;
    let value = format!("[[[1,2,3],[4,5,6]],[{},{}]]", json("first"), json("2"));
    write::<Table>("table", value, |mut w| {
        w.set_0(|mut rows| {
            for row in [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]] {
                rows.push(|mut w| {
                    for n in row {
                        w.push(|w| w.set(n))?;
                    }
                    w.finish()
                })?;
            }
            rows.finish()
        })?;
        w.set_1(|mut labels| {
            labels.push(|w| w.set("first"))?;
            labels.push(|w| w.set("2"))?;
            labels.finish()
        })?;
        w.finish()
    })?;
    let value = "[[0,[1,123456789012]],[0,[0]],[1,[1,8364,[-1,300]]]]";
    write::<List<Answer>>("answers", value.into(), |mut list| {
        list.allocate(3)?;
        list.push(|w| w.ok(|w| w.some(|w| w.set(123456789012))))?;
        list.push(|w| w.ok(|w| w.none()))?;
        list.push(|w| {
            w.err(|mut w| {
                w.set_0(|w| w.set(true))?;
                w.set_1(|w| w.set('€'))?;
                w.set_2(|w| w.copy_from_slice(&[-1, 300]))?;
                w.finish()
            })
        })?;
        list.finish()
    })?;
    write::<List<Padded>>(
        "padded",
        "[[1,[1,2,3]],[0,4],[1,[5,6,7]]]".into(),
        |mut list| {
            list.allocate(3)?;
            list.push(|w| numbers(w, [1, 2, 3]))?;
            list.push(|w| w.ok(|w| w.set(4)))?;
            list.push(|w| numbers(w, [5, 6, 7]))?;
            list.finish()
        },
    )?;
    // a longer string overlaps the next one, this is only valid as long as the others are shorter
    let words = ["12345678"; 4];
    let value = format!("[{}]", words.map(json).join(","));
    write::<List<Text>>("words", value, |mut list| {
        list.allocate(words.len())?;
        for word in words {
            list.push(|w| w.set(word))?;
        }
        list.finish()
    })
}
