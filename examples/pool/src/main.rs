//! The pool of a publisher: buffers are recycled after the last subscriber dropped its lease,
//! `allocate` waits for this. Runs on wasm (`make run-pool`) and natively (`make run-native`).
use std::cell::Cell;
use wasm_shm::flat::{self, Assign};
use wasm_shm::{AttachOptions, Block, Buffer, Error, MemoryBlock, Publisher};

type Message = Block<flat::String<u32>>;

fn text(message: &Message) -> String {
    message.read(|v| v.as_str().to_string()).unwrap()
}

/// write in place, the buffer keeps the contents after detach
fn write(buffer: MemoryBlock, value: &str) -> MemoryBlock {
    let mut buffer = Buffer::from(buffer);
    // the lease isn't needed, `publish` creates its own
    drop(
        buffer
            .fill::<flat::String<u32>, _>(|w| w.set(value))
            .unwrap(),
    );
    buffer.into_memory_block()
}

async fn run() {
    let publisher = Publisher::new(2, 256);
    let mut first = publisher.get_stream();
    let mut second = publisher.get_stream();
    let mut received = Vec::new();

    // --- both subscribers get a read-only lease of the same data
    for value in ["one", "two"] {
        let buffer = publisher.allocate().await;
        let ((a, b), ()) = futures::join!(
            async { futures::join!(first.next(), second.next()) },
            async { publisher.publish(write(buffer, value)).unwrap() }
        );
        let a = a.unwrap();
        assert!(matches!(
            a.attach(AttachOptions::WRITE),
            Err(Error::ReadOnly)
        ));
        let (a, b) = (
            Message::from_memory_block(a),
            Message::from_memory_block(b.unwrap()),
        );
        assert_eq!((text(&a).as_str(), text(&b).as_str()), (value, value));
        received.push((a, b));
    }
    println!("ok: two messages received by two subscribers");

    // --- both buffers are in use now, allocate waits for the last lease of one of them
    let (_one, two) = (received.remove(0), received.remove(0));
    let free = Cell::new(false);
    let (buffer, ()) = futures::join!(
        async {
            let buffer = publisher.allocate().await;
            assert!(free.get(), "allocated a buffer which is still in use");
            buffer
        },
        async {
            // out of order, and one of the two leases isn't sufficient
            drop(two.0);
            wasi_clocks::monotonic_clock::wait_for(10_000_000).await;
            assert_eq!(text(&two.1), "two");
            free.set(true);
            drop(two.1);
        }
    );
    println!("ok: allocate waited until the second message was dropped");

    // --- a buffer which isn't published returns to the pool
    drop(buffer);
    let buffer = publisher.allocate().await;
    println!("ok: unpublished buffer is available again");

    // --- nothing to publish, and still attached
    assert!(matches!(publisher.publish(buffer), Err(Error::Empty)));
    let buffer = publisher.allocate().await;
    let _ = buffer
        .attach(AttachOptions::WRITE)
        .unwrap()
        .addr
        .take_handle();
    let attached = buffer.clone();
    assert!(matches!(publisher.publish(buffer), Err(Error::Busy)));
    attached.detach(0);
    println!("ok: publish refuses empty and attached buffers");

    // --- forward a block from elsewhere, nothing is copied
    let upstream = Buffer::new(64)
        .fill::<flat::String<u32>, _>(|w| w.set("upstream"))
        .unwrap();
    let (message, _other, ()) = futures::join!(first.next(), second.next(), async {
        publisher.publish(upstream.into_memory_block()).unwrap()
    });
    assert_eq!(
        text(&Message::from_memory_block(message.unwrap())),
        "upstream"
    );
    println!("ok: existing data published");

    println!("pool example passed");
}

fn main() {
    wit_bindgen::block_on(run());
}
