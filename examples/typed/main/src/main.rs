//! Creates arguments in shared memory and looks at the results in place
use flat_types::test_typed_analysis::{Reading, ReadingCreator};
use test::typed::analysis::{count, ramp, summarize, version, Accumulator};
use wasm_shm::flat::{self, Assign, Creator, Error, Fill, View};
use wasm_shm::{AttachOptions, Block, Buffer, CallError, Error as ShmError, MemoryBlock};

wit_bindgen::generate!({
    path: "../wit",
    world: "app",
    shared_memory: ["test:typed/analysis"],
});

// native build: the library of the callee, in any language
#[cfg(feature = "symmetric")]
#[link(name = "filter")]
unsafe extern "C" {}

type List<T> = flat::Vec<T, u32>;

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

    // methods, and passing a result on as an argument without touching it
    let accumulator = Accumulator::new();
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
    let accumulator = Accumulator::new();
    accumulator.add(&samples);
    assert_eq!(samples.read(|v| v.as_slice().unwrap().len()).unwrap(), 9);
    println!("ok: partition with an alignment of 4");

    // the host reuses storage after detach, so memory doesn't grow with the number of calls
    // (this attaches 160 kB in both components each time, but only checks the caller)
    let accumulator = Accumulator::new();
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
