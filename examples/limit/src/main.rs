//! A slow subscriber keeps every message attached. The host limits it to two of them
//! (`--read-limit=2`, `make run-limit`), so a pool of three buffers is always sufficient and the
//! publisher never waits. Without the limit the subscriber uses up the pool.
use futures::future::{select, Either};
use wasm_shm::flat::{self, Assign};
use wasm_shm::{
    Address, AttachOptions, Block, Buffer, Error, MemoryArea, MemoryBlock, Publisher,
};

const LIMIT: usize = 2;
const SIZE: u32 = 256;
const MESSAGES: usize = 10;

type Message = flat::String<u32>;

fn write(buffer: MemoryBlock, value: &str) -> MemoryBlock {
    let mut buffer = Buffer::from(buffer);
    drop(buffer.fill::<Message, _>(|w| w.set(value)).unwrap());
    buffer.into_memory_block()
}

fn text(message: MemoryBlock) -> String {
    let message = Block::<Message>::from_memory_block(message);
    message.read(|v| v.as_str().to_string()).unwrap()
}

/// attach for reading, and forget the address
fn attach(block: &MemoryBlock) -> Result<(), Error> {
    block.attach(AttachOptions::empty()).map(|area| {
        area.addr.take_handle();
    })
}

async fn run() {
    let size = MemoryBlock::optimum_size(8, SIZE);
    let area = vec![0u8; size as usize].leak();
    let addr = unsafe { Address::from_handle(area.as_mut_ptr() as usize as _) };
    MemoryBlock::add_storage(MemoryArea { addr, size }).unwrap();

    // --- a slow subscriber can't use up the pool
    let publisher = Publisher::new(LIMIT as u32 + 1, SIZE);
    let mut stream = publisher.get_stream();
    let mut attached = Vec::new();
    #[cfg(feature = "hoard")]
    let mut hoard = Vec::new();
    for i in 0..MESSAGES {
        let timeout = wasi_clocks::monotonic_clock::wait_for(500_000_000);
        let buffer = match select(Box::pin(publisher.allocate()), Box::pin(timeout)).await {
            Either::Left((buffer, _)) => buffer,
            Either::Right(_) => panic!("message {i}: the subscriber used up the pool"),
        };
        let (message, ()) = futures::join!(stream.next(), async {
            publisher.publish(write(buffer, &format!("message {i}"))).unwrap()
        });
        let message = message.unwrap();
        match attach(&message) {
            Ok(()) => attached.push(message),
            // too slow, this message is lost
            Err(Error::Busy) => {
                #[cfg(feature = "hoard")]
                hoard.push(message);
            }
            Err(e) => panic!("attach: {}", e.message()),
        }
    }
    assert_eq!(attached.len(), LIMIT);
    println!("ok: {MESSAGES} messages published, {LIMIT} of them are still attached");

    // --- at the limit: reading a copy and writing still work
    let block = write(MemoryBlock::new(SIZE), "copy");
    assert!(matches!(attach(&block), Err(Error::Busy)));
    assert_eq!(text(block.lease().unwrap()), "copy");
    println!("ok: a copy is possible at the limit, and so is writing");

    // --- a clone isn't a way around the limit, detach and drop make room
    let first = attached.remove(0);
    assert!(matches!(attach(&first.clone()), Err(Error::Busy)));
    first.detach(0);
    attach(&block).unwrap();
    assert!(matches!(attach(&first), Err(Error::Busy)));
    drop(attached);
    attach(&first).unwrap();
    assert!(matches!(attach(&first), Err(Error::Busy)));
    println!("ok: detaching or dropping a block makes room for another one");

    println!("limit example passed");
}

fn main() {
    wit_bindgen::block_on(run());
}
