//! A slow subscriber keeps every message attached. The host limits it to two of them
//! (`--read-limit=2`, `make run-limit`), so a pool of three buffers is always sufficient and the
//! publisher never waits. Without the limit the subscriber uses up the pool.
//!
//! It also collects messages without attaching them. The host withdraws the oldest of them
//! when the publisher needs a buffer (`--withdraw-leases`).
use futures::future::{select, Either};
use wasm_shm::flat::{self, Assign};
use wasm_shm::{Address, AttachOptions, Block, Buffer, Error, MemoryArea, MemoryBlock, Publisher};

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

/// `None` if there is no buffer for some time
async fn allocate(publisher: &Publisher) -> Option<MemoryBlock> {
    let timeout = wasi_clocks::monotonic_clock::wait_for(200_000_000);
    match select(Box::pin(publisher.allocate()), Box::pin(timeout)).await {
        Either::Left((buffer, _)) => Some(buffer),
        Either::Right(_) => None,
    }
}

/// publish a message and receive it
async fn send(
    publisher: &Publisher,
    stream: &mut wit_bindgen::StreamReader<MemoryBlock>,
    i: usize,
) -> MemoryBlock {
    let Some(buffer) = allocate(publisher).await else {
        panic!("message {i}: the subscriber used up the pool")
    };
    let (message, ()) = futures::join!(stream.next(), async {
        let message = write(buffer, &format!("message {i}"));
        publisher.publish(message).await.unwrap()
    });
    message.unwrap()
}

fn is_withdrawn(message: &MemoryBlock) -> bool {
    let mut copy = [0u8; SIZE as usize];
    let addr = unsafe { Address::from_handle(copy.as_mut_ptr() as usize as _) };
    let read = message.read(MemoryArea { addr, size: SIZE });
    let withdrawn = matches!(read, Err(Error::Empty));
    assert!(withdrawn || read.is_ok());
    assert_eq!(withdrawn, message.layout().valid == 0);
    assert_eq!(withdrawn, matches!(message.lease(), Err(Error::Empty)));
    withdrawn
}

/// messages are kept, but not attached
async fn withdraw() {
    // --- one message is lost for each new one, always the oldest
    let publisher = Publisher::new(3, SIZE);
    let mut stream = publisher.get_stream(1);
    let mut kept = Vec::new();
    for i in 0..MESSAGES {
        kept.push(send(&publisher, &mut stream, i).await);
        let lost = kept.iter().take_while(|m| is_withdrawn(m)).count();
        assert_eq!(lost, (i + 1).saturating_sub(3));
        assert!(!kept[lost..].iter().any(is_withdrawn));
    }
    assert!(matches!(attach(&kept[0]), Err(Error::Empty)));
    for (i, message) in kept.drain(..).enumerate().skip(MESSAGES - 3) {
        assert_eq!(text(message), format!("message {i}"));
    }
    println!("ok: {MESSAGES} messages kept without attaching them, the last 3 are still valid");

    // --- an attached message stays, everything derived from the other one is gone
    let first = send(&publisher, &mut stream, 0).await;
    attach(&first).unwrap();
    let second = send(&publisher, &mut stream, 1).await;
    let derived = [
        second.clone(),
        second.lease().unwrap(),
        second
            .create_partition(0, 8, AttachOptions::empty())
            .unwrap(),
    ];
    // not published yet, this buffer belongs to the publisher
    let own = allocate(&publisher).await.unwrap();
    assert!(!is_withdrawn(&second) && !derived.iter().any(is_withdrawn));
    let next = allocate(&publisher).await.unwrap();
    assert!(is_withdrawn(&second) && derived.iter().all(is_withdrawn));
    assert!(!is_withdrawn(&first));
    assert!(allocate(&publisher).await.is_none());
    println!("ok: neither an attached nor an unpublished buffer is taken away");

    // --- the publisher already waits when the subscriber detaches its message
    let (buffer, ()) = futures::join!(allocate(&publisher), async {
        wasi_clocks::monotonic_clock::wait_for(10_000_000).await;
        assert!(!is_withdrawn(&first));
        first.detach(0);
    });
    assert!(buffer.is_some() && is_withdrawn(&first));
    drop((own, next));
    println!("ok: detaching is sufficient if the publisher waits");

    // --- a subscriber can't take messages away from others
    let message = send(&publisher, &mut stream, 2).await;
    let other = message.lease().unwrap();
    let timeout = wasi_clocks::monotonic_clock::wait_for(10_000_000);
    let wait = select(Box::pin(message.released()), Box::pin(timeout)).await;
    assert!(matches!(wait, Either::Right(_)) && !is_withdrawn(&other));
    println!("ok: only the owner gets a buffer back");
}

async fn run() {
    let size = MemoryBlock::optimum_size(8, SIZE);
    let area = vec![0u8; size as usize].leak();
    let addr = unsafe { Address::from_handle(area.as_mut_ptr() as usize as _) };
    MemoryBlock::add_storage(MemoryArea { addr, size }).unwrap();

    // --- a slow subscriber can't use up the pool
    let publisher = Publisher::new(LIMIT as u32 + 1, SIZE);
    let mut stream = publisher.get_stream(1);
    let mut attached = Vec::new();
    for i in 0..MESSAGES {
        let message = send(&publisher, &mut stream, i).await;
        match attach(&message) {
            Ok(()) => attached.push(message),
            // too slow, this message is lost
            Err(Error::Busy) => {}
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

    drop((first, block));
    withdraw().await;
    println!("limit example passed");
}

fn main() {
    wit_bindgen::block_on(run());
}
