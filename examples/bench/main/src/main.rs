//! Compares the ways to access and pass data, run by `make bench` for several mapping modes.
//! All numbers are microseconds, the median of several batches.
use std::hint::black_box;
use std::time::{Duration, Instant};
use test::bench::{plain, raw, shared};
use wasm_shm::flat::{self, Assign, Fill};
use wasm_shm::{Address, AttachOptions, Buffer, MemoryArea, MemoryBlock, Pool};

wit_bindgen::generate!({
    path: "../wit",
    world: "app",
    shared_memory: ["test:bench/shared"],
    with: { "test:shm/exchange": wasm_shm },
});

/// median duration of one call in µs
fn measure(mut f: impl FnMut()) -> f64 {
    const BATCH: Duration = Duration::from_millis(8);
    // warm up, and find the number of calls per batch
    let start = Instant::now();
    let mut calls = 0u32;
    while start.elapsed() < BATCH || calls < 3 {
        f();
        calls += 1;
    }
    let mut batches: Vec<f64> = (0..11)
        .map(|_| {
            let start = Instant::now();
            (0..calls).for_each(|_| f());
            start.elapsed().as_secs_f64() * 1e6 / calls as f64
        })
        .collect();
    batches.sort_by(f64::total_cmp);
    batches[batches.len() / 2]
}

fn sum(data: &[u64]) -> u64 {
    data.iter().fold(0, |a, b| a.wrapping_add(*b))
}

fn attach(block: &MemoryBlock, options: AttachOptions) -> *mut u64 {
    block.attach(options).unwrap().addr.take_handle() as *mut u64
}

fn main() {
    let storage = MemoryBlock::optimum_size(4, 1 << 20);
    let area = vec![0u8; storage as usize].leak();
    MemoryBlock::add_storage(MemoryArea {
        addr: unsafe { Address::from_handle(area.as_mut_ptr() as usize as _) },
        size: storage,
    })
    .unwrap();

    println!("one block, read all of it:");
    println!("    size | attach only | attach + sum | read + sum | sum only");
    for shift in [6, 12, 14, 16, 18, 20] {
        let size = 1u32 << shift;
        let count = size as usize / 8;
        let block = MemoryBlock::new(size);
        unsafe { attach(&block, AttachOptions::WRITE).write_bytes(1, count) };
        block.detach(size);
        let empty = measure(|| {
            black_box(attach(&block, AttachOptions::SHARED));
            block.detach(0);
        });
        let attached = measure(|| {
            let data = attach(&block, AttachOptions::SHARED);
            black_box(sum(unsafe { std::slice::from_raw_parts(data, count) }));
            block.detach(0);
        });
        let mut copy = vec![0u64; count];
        let read = measure(|| {
            let addr = unsafe { Address::from_handle(copy.as_mut_ptr() as usize as _) };
            block.read(MemoryArea { addr, size }).unwrap();
            black_box(sum(&copy));
        });
        let only = measure(|| {
            black_box(sum(black_box(&copy)));
        });
        println!("{size:8} | {empty:11.2} | {attached:12.2} | {read:10.2} | {only:8.2}");
    }

    println!("publish: attach, write all of it, detach, lease (and read the lease)");
    println!("    size | publish | publish + attach + sum");
    for shift in [6, 12, 14, 16, 18, 20] {
        let size = 1u32 << shift;
        let count = size as usize / 8;
        let block = MemoryBlock::new(size);
        let publish = || {
            let data = attach(&block, AttachOptions::WRITE);
            unsafe { std::slice::from_raw_parts_mut(data, count) }.fill(black_box(3));
            block.detach(size);
            block.lease().unwrap()
        };
        let only = measure(|| drop(publish()));
        let read = measure(|| {
            let lease = publish();
            let data = lease.attach().unwrap().addr.take_handle() as *const u64;
            black_box(sum(unsafe { std::slice::from_raw_parts(data, count) }));
            lease.detach();
        });
        println!("{size:8} | {only:7.2} | {read:10.2}");
    }

    println!("create a list, call another component which reads it:");
    println!("    size | list<u64> canonical | shared | list<string> canonical | shared");
    for shift in [6, 12, 14, 16, 18, 20] {
        let size = 1u32 << shift;
        let count = size as usize / 8;
        let mut values = vec![0u64; count];
        let numbers = measure(|| {
            values.fill(3);
            black_box(plain::sum(&values));
        });
        let mut buffer = Buffer::new(size + 8);
        let numbers_shared = measure(|| {
            let block = buffer
                .fill::<flat::Vec<u64, u32>, _>(|w| w.fill_slice(count, |v| v.fill(3)))
                .unwrap();
            black_box(shared::sum(&block));
        });
        // 24 bytes of text and 8 bytes for the pointer per element
        let count = size as usize / 32;
        const NAME: &str = "abcdefghijklmnopqrstuvwx";
        let strings = measure(|| {
            // the caller has to allocate each string as well
            let names: Vec<String> = (0..count).map(|_| NAME.to_string()).collect();
            black_box(plain::lengths(&names));
        });
        let strings_shared = measure(|| {
            let block = buffer
                .fill::<flat::Vec<flat::String<u32>, u32>, _>(|mut w| {
                    w.allocate(count)?;
                    for _ in 0..count {
                        w.push(|w| w.set(NAME))?;
                    }
                    w.finish()
                })
                .unwrap();
            black_box(shared::lengths(&block));
        });
        println!(
            "{size:8} | {numbers:19.2} | {numbers_shared:6.2} | {strings:22.2} | {strings_shared:6.2}"
        );
    }

    println!("call another component which returns list<u64>, and read it:");
    println!("    size | canonical | shared, pool | borrowed | sum only");
    for shift in [6, 12, 14, 16, 18, 20] {
        let size = 1u32 << shift;
        let count = size / 8;
        let plain = measure(|| {
            black_box(sum(&plain::numbers(count)));
        });
        let read = |view: flat::View<'_, flat::Vec<u64, u32>>| sum(view.as_slice().unwrap());
        // only the callee writes to these buffers
        let pool = Pool::new(size + 8);
        let pooled = measure(|| {
            let result = shared::numbers(count, &pool).unwrap();
            black_box(result.read(read).unwrap());
        });
        let table = shared::Table::new(count);
        let borrowed = measure(|| {
            black_box(table.numbers().read(read).unwrap());
        });
        let values = vec![3u64; count as usize];
        let only = measure(|| {
            black_box(sum(black_box(&values)));
        });
        println!("{size:8} | {plain:9.2} | {pooled:12.2} | {borrowed:8.2} | {only:8.2}");
    }

    println!("an empty block moves to another component and back, both attach it for writing:");
    println!("    size | written by nobody else | by both (the host clears it twice)");
    for shift in [6, 12, 14, 16, 18, 20] {
        let size = 1u32 << shift;
        let mut block = Some(MemoryBlock::new(size));
        let one = measure(|| {
            block = Some(raw::touch(block.take().unwrap()));
        });
        let both = measure(|| {
            let mine = block.take().unwrap();
            attach(&mine, AttachOptions::WRITE);
            mine.detach(0);
            block = Some(raw::touch(mine));
        });
        println!("{size:8} | {one:22.2} | {both:10.2}");
    }
}
