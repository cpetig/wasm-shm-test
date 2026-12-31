//! Creates arguments in shared memory and looks at the results in place
use flat_types::test_typed_analysis::{
    self as types, Event, EventCase, EventView, Level, Reading, ReadingCreator, Table, TableCreator,
};
use std::future::Future;
use std::pin::pin;
use std::task::Poll;
use test::typed::analysis::{
    count, delayed, gather, pause, ramp, summarize, sums, version, watch, Accumulator, Checks,
};
use wasm_shm::flat::{self, Assign, Creator, Error, Fill, View};
use wasm_shm::{
    AttachOptions, Block, Buffer, CallError, Error as ShmError, Future as ShmFuture, Stream,
};

wit_bindgen::generate!({
    path: "../wit",
    world: "app",
    shared_memory: ["test:typed/analysis", "$root"],
});

// native build: the library of the callee, in any language
#[cfg(feature = "symmetric")]
#[link(name = "filter")]
unsafe extern "C" {}

type List<T> = flat::Vec<T, u32>;
type Text = flat::String<u32>;

fn reading<'a>(
    mut w: Creator<'a, Reading>,
    id: u32,
    name: &str,
    samples: &[f32],
    comment: Option<&str>,
) -> Result<View<'a, Reading>, Error> {
    w.set_id(|w| w.set(id))?;
    w.set_name(|w| w.set(name))?;
    w.set_samples(|w| w.copy_from_slice(samples))?;
    w.set_comment(|w| match comment {
        Some(text) => w.some(|w| w.set(text)),
        None => w.none(),
    })?;
    w.finish()
}

/// an argument of a constructor
fn new_accumulator(start: &[f32]) -> Accumulator {
    let start = Buffer::new(64).fill(|w: Creator<'_, List<f32>>| w.copy_from_slice(start));
    Accumulator::new(&start.unwrap())
}

/// a function which doesn't belong to an interface, and a constructor
fn other_functions() {
    let words = Buffer::new(64)
        .fill(|mut w: Creator<'_, List<Text>>| {
            w.allocate(2)?;
            w.push(|w| w.set("function"))?;
            w.push(|w| w.set("of the world"))?;
            w.finish()
        })
        .unwrap();
    let text = join(&words, &mut Buffer::new(64)).unwrap();
    println!("ok: {}", text.read(|v| v.as_str().to_string()).unwrap());
    let started = new_accumulator(&[1.0, 2.0, 3.0]);
    let samples = started.samples(&mut Buffer::new(64)).unwrap();
    assert_eq!(samples.read(|v| v.count()).unwrap(), 3);
}

/// a map, and lists with a fixed length
fn tables() {
    let tables = Buffer::new(1024)
        .fill(|mut w: Creator<'_, List<flat::Tuple2<Text, Table>>>| {
            w.allocate(2)?;
            for (name, first) in [("small", 1.0), ("large", 100.0)] {
                w.push(|mut w| {
                    w.set_0(|w| w.set(name))?;
                    w.set_1(|mut w| {
                        w.set_rows(|mut w| {
                            w.push(|w| w.set([first; 3]))?;
                            w.push(|w| w.set([first, 0.5, 0.0]))?;
                            w.finish()
                        })?;
                        w.set_labels(|mut w| {
                            w.push(|w| w.set("a"))?;
                            w.push(|w| w.set(name))?;
                            w.finish()
                        })?;
                        w.finish()
                    })?;
                    w.finish()
                })?;
            }
            w.finish()
        })
        .unwrap();
    let result = sums(&tables, &mut Buffer::new(256)).unwrap();
    let lines = result.read(|v| {
        let line = |(name, value): (View<'_, Text>, View<'_, flat::Tuple2<[f32; 2], Text>>)| {
            let (sums, labels) = value.get();
            let [a, b] = *sums.as_array().unwrap();
            format!("{} {a} {b} {}", name.as_str(), labels.as_str())
        };
        v.iter().map(|e| line(e.get())).collect::<Vec<_>>()
    });
    println!("ok: sums {}", lines.unwrap().join(", "));
}

/// one line for all events
fn describe(events: Block<List<Event>>) -> String {
    let event = |event: View<'_, Event>| match event.get() {
        EventCase::Crossing(crossing) => {
            let (position, value, level) = crossing.get();
            let level = match level.get() {
                Level::Info => "info",
                Level::Warning => "warning",
                Level::Alarm => "alarm",
            };
            format!("{} at {} ({level})", value.get(), position.get())
        }
        EventCase::Quiet(checks) => {
            let rising = checks.get().contains(types::Checks::RISING);
            let falling = checks.get().contains(types::Checks::FALLING);
            format!("quiet ({}{})", rising as u8, falling as u8)
        }
        EventCase::Message(text) => text.as_str().to_string(),
        EventCase::End => "end".to_string(),
    };
    let events = events.read(|v| v.iter().map(event).collect::<Vec<_>>());
    events.expect("valid events").join(", ")
}

fn text(text: &str) -> Block<Text> {
    let block = Buffer::new(64).fill(|w: Creator<'_, Text>| w.set(text));
    block.unwrap()
}

/// streams and futures inside of other types, each of their elements is a block
async fn nested() {
    let mut buffer = Buffer::new(64);
    let (mut words, reader) = wit_stream::new::<MemoryBlock>();
    let (last, last_reader) = wit_future::new::<MemoryBlock>(|| unreachable!());
    let write = async move {
        for word in ["a stream", "and a future"] {
            let unsent = words.write_one(text(word).into_memory_block()).await;
            assert!(unsent.is_none());
        }
        drop(words);
        last.write(text("in a tuple").into_memory_block())
            .await
            .expect("the callee reads the last word");
    };
    let parts = (Stream::new(reader), Some(ShmFuture::new(last_reader)));
    let ((), result) = futures::join!(write, gather(parts, &mut buffer));
    let result = result.unwrap().read(|v| v.as_str().to_string());
    println!("ok: {}", result.unwrap());

    // without the optional future
    let (words, reader) = wit_stream::new::<MemoryBlock>();
    drop(words);
    let result = gather((Stream::new(reader), None), &mut buffer).await;
    assert!(result.unwrap().read(|v| v.as_str().is_empty()).unwrap());

    // the callee writes the value after it returned
    let (count, later) = delayed(&text("later")).await;
    let later = later.get().await.read(|v| v.as_str().to_string());
    println!("ok: {count} bytes {}", later.unwrap());
    // not interested
    let _ = delayed(&text("ignored")).await;
}

/// calls which have to wait in the callee, while it uses the memory
async fn waiting() {
    let mut storage = Buffer::new(64);
    let samples = [1.0, 2.0, 5.0, 1.0, 3.0];
    let samples = storage
        .fill(|w: Creator<'_, List<f32>>| w.copy_from_slice(&samples))
        .unwrap();
    let mut buffer = Buffer::new(1024);
    let both = Checks::RISING | Checks::FALLING;

    let (limit, reader) = wit_future::new::<f32>(|| 0.0);
    let result = {
        let mut call = pin!(watch(&samples, reader, both, &mut buffer));
        std::future::poll_fn(|cx| {
            assert!(call.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        limit.write(2.5).await.expect("the callee reads the limit");
        call.await.unwrap()
    };
    println!("ok: waited for {}", describe(result));

    // give up, then all of the memory has to be available again
    let (limit, reader) = wit_future::new::<f32>(|| 0.0);
    {
        let mut call = Box::pin(watch(&samples, reader, both, &mut buffer));
        std::future::poll_fn(|cx| {
            assert!(call.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
    }
    assert!(limit.write(2.5).await.is_err());
    let (limit, reader) = wit_future::new::<f32>(|| 0.0);
    let (written, result) = futures::join!(
        limit.write(9.0),
        watch(&samples, reader, Checks::FALLING, &mut buffer)
    );
    written.unwrap();
    println!("ok: cancelled, then {}", describe(result.unwrap()));

    // the callee doesn't start yet: give up one of the calls, and finish the other one
    pause(true);
    let mut other_buffer = Buffer::new(1024);
    let (_unused, other_reader) = wit_future::new::<f32>(|| 0.0);
    let (limit, reader) = wit_future::new::<f32>(|| 0.0);
    let result = {
        let mut call = pin!(watch(&samples, reader, Checks::RISING, &mut buffer));
        {
            let mut other = Box::pin(watch(&samples, other_reader, both, &mut other_buffer));
            std::future::poll_fn(|cx| {
                assert!(other.as_mut().poll(cx).is_pending());
                assert!(call.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
        }
        pause(false);
        let (written, result) = futures::join!(limit.write(3.0), call);
        written.unwrap();
        result.unwrap()
    };
    println!("ok: delayed, then {}", describe(result));
    other_buffer
        .fill(|w: Creator<'_, List<f32>>| w.copy_from_slice(&[]))
        .expect("the cancelled call released its buffer");
    drop(samples);
    storage
        .fill(|w: Creator<'_, List<f32>>| w.copy_from_slice(&[]))
        .expect("nobody uses the samples any more");
}

fn main() {
    let readings: Block<List<Reading>> = Buffer::new(4096)
        .fill(|mut w: Creator<'_, List<Reading>>| {
            w.allocate(3)?;
            w.push(|w| reading(w, 1, "low", &[1.0, 2.0, 3.0], None))?;
            w.push(|w| reading(w, 2, "high", &[10.0, 20.0], Some("suspicious")))?;
            w.push(|w| reading(w, 3, "higher", &[30.0], None))?;
            w.finish()
        })
        .expect("readings fit");

    assert_eq!(version(), 1);
    assert_eq!(count(&readings), 3);
    println!("ok: the callee sees 3 readings");

    let mut buffer = Buffer::new(1024);
    let summary = summarize(&readings, 5.0, &mut buffer).expect("summary");
    let lines: Vec<String> = summary
        .read(|v| {
            v.get()
                .unwrap()
                .iter()
                .map(|s| s.as_str().to_string())
                .collect()
        })
        .unwrap();
    assert_eq!(lines, ["2: high = 15 (suspicious)", "3: higher = 30 (-)"]);
    println!("ok: summary {lines:?}");

    // the result leases the buffer, it can be written again once the result is gone
    let write_attach = |buffer: &Buffer| {
        let block = buffer.as_memory_block();
        block.attach(AttachOptions::WRITE).map(|area| {
            let _ = area.addr.take_handle();
            block.detach(0);
        })
    };
    assert!(matches!(write_attach(&buffer), Err(ShmError::Busy)));
    assert!(matches!(
        summary.as_memory_block().attach(AttachOptions::WRITE),
        Err(ShmError::ReadOnly)
    ));
    let copy = summary.clone();
    drop(summary);
    assert!(matches!(write_attach(&buffer), Err(ShmError::Busy)));
    drop(copy);
    write_attach_ok(write_attach(&buffer));
    let again = summarize(&readings, 25.0, &mut buffer).unwrap();
    assert_eq!(again.read(|v| v.get().unwrap().count()).unwrap(), 1);
    drop(again);
    println!("ok: buffer locked by the result, and reused afterwards");

    // an error of the interface travels inside of the block
    let empty = Buffer::new(256)
        .fill(|mut w: Creator<'_, List<Reading>>| {
            w.allocate(1)?;
            w.push(|w| reading(w, 4, "empty", &[], None))?;
            w.finish()
        })
        .unwrap();
    let failed = summarize(&empty, 0.0, &mut buffer).unwrap();
    failed
        .read(|v| assert_eq!(v.get().err().unwrap().as_str(), "empty"))
        .unwrap();
    println!("ok: result::err");

    // too small buffers: the callee uses a larger one of its own ...
    let mut small = Buffer::new(16);
    let summary = summarize(&readings, 0.0, &mut small).unwrap();
    assert_eq!(summary.read(|v| v.get().unwrap().count()).unwrap(), 3);
    write_attach_ok(write_attach(&small)); // not used
    println!("ok: result doesn't fit, returned in a different block");
    // ... or tells the size
    let required = match wit_bindgen::block_on(ramp(20_000, 0.5, &mut small)) {
        Err(CallError::Overflow(size)) => size,
        other => panic!("unexpected {other:?}"),
    };
    let too_small = small.fill(|w: Creator<'_, List<f32>>| w.copy_from_slice(&[0.0; 9]));
    assert!(matches!(
        too_small,
        Err(CallError::Flat(Error::BufferTooSmall))
    ));
    println!("ok: overflow, {required} bytes needed");

    // large enough to get attached instead of copied, async
    let ramp = wit_bindgen::block_on(ramp(20_000, 0.5, &mut Buffer::new(required))).unwrap();
    ramp.read(|v| {
        let samples = v.as_slice().unwrap();
        assert_eq!((samples.len(), samples[19_999]), (20_000, 9999.5));
    })
    .unwrap();
    println!("ok: async function returned 20000 samples");

    tables();
    other_functions();

    wit_bindgen::block_on(waiting());
    wit_bindgen::block_on(nested());

    // methods, and passing a result on as an argument without touching it
    let accumulator = new_accumulator(&[]);
    let none = accumulator.latest(&mut small).unwrap();
    assert_eq!(none.read(|v| v.count()).unwrap(), 0);
    accumulator.add(&ramp);
    accumulator.add(&ramp);
    let mut buffer = Buffer::new(200_000);
    let all = accumulator.samples(&mut buffer).unwrap();
    assert_eq!(all.read(|v| v.count()).unwrap(), 40_000);
    println!("ok: result forwarded to a method");

    // the callee kept its argument: it returns the same storage, which is still locked
    let mut own = Buffer::new(64);
    let arg = own
        .fill(|w: Creator<'_, List<f32>>| w.copy_from_slice(&[1.0, 2.0]))
        .unwrap();
    accumulator.add(&arg);
    drop(arg);
    assert!(matches!(write_attach(&own), Err(ShmError::Busy)));
    let latest = accumulator.latest(&mut Buffer::new(16)).unwrap();
    assert_eq!(
        latest.read(|v| v.as_slice().unwrap().to_vec()).unwrap(),
        [1.0, 2.0]
    );
    drop(accumulator);
    assert!(matches!(write_attach(&own), Err(ShmError::Busy)));
    drop(latest);
    write_attach_ok(write_attach(&own));
    println!("ok: argument kept and returned without a copy, free after the last lease");

    // caller and callee also agree on a less aligned part of a block
    let block = MemoryBlock::new(8192);
    let part = block
        .create_partition(4, 1000, AttachOptions::WRITE)
        .unwrap();
    assert_eq!(part.layout().alignment, 4);
    let samples = Buffer::from(part)
        .fill(|w: Creator<'_, List<f32>>| w.copy_from_slice(&[1.0; 9]))
        .unwrap();
    let accumulator = new_accumulator(&[]);
    accumulator.add(&samples);
    assert_eq!(samples.read(|v| v.as_slice().unwrap().len()).unwrap(), 9);
    println!("ok: partition with an alignment of 4");

    // the host reuses storage after detach, so memory doesn't grow with the number of calls
    // (this attaches 160 kB in both components each time, but only checks the caller)
    let accumulator = new_accumulator(&[]);
    accumulator.add(&ramp);
    accumulator.add(&ramp);
    drop(all);
    let pages = memory_pages();
    for _ in 0..1000 {
        let block = accumulator.samples(&mut buffer).unwrap();
        assert_eq!(block.read(|v| v.count()).unwrap(), 40_000);
    }
    assert_eq!(memory_pages(), pages);
    println!("ok: 1000 calls without growing memory");

    println!("typed example passed");
}

fn write_attach_ok(result: Result<(), ShmError>) {
    result.expect("the buffer is free");
}

fn memory_pages() -> usize {
    #[cfg(target_arch = "wasm32")]
    return core::arch::wasm32::memory_size::<0>();
    #[cfg(not(target_arch = "wasm32"))]
    0
}
