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

/// Read with delays, returns the numbers received. Keeps the last message until the next one arrives.
async fn read_slowly(
    mut stream: wit_bindgen::StreamReader<MemoryBlock>,
    delays: &[u64],
) -> Vec<u32> {
    let mut received = Vec::new();
    let mut kept = None;
    let mut delays = delays.iter().cycle();
    while let Some(block) = stream.next().await {
        let message = Message::from_memory_block(block);
        received.push(text(&message).parse().unwrap());
        drop(kept.replace(message));
        match delays.next() {
            Some(0) | None => {}
            Some(ms) => wasi_clocks::monotonic_clock::wait_for(ms * 1_000_000).await,
        }
    }
    received
}

/// Subscribers with different speeds, the publisher doesn't wait for any of them
async fn queues() {
    const COUNT: u32 = 100;
    // one subscriber needs all messages, five keep one of them, and one is written
    let publisher = Publisher::new(COUNT + 6, 64);
    let subscribe = |queue| publisher.get_stream(queue);
    let (all, fast, latest, irregular, slow) = (
        subscribe(COUNT),
        subscribe(3),
        subscribe(1),
        subscribe(2),
        subscribe(5),
    );
    // stops reading while messages are waiting for it
    let mut leaves = subscribe(4);
    let ((), _) = futures::join!(
        async {
            for i in 0..COUNT {
                let buffer = publisher.allocate().await;
                publisher
                    .publish(write(buffer, &i.to_string()))
                    .await
                    .unwrap();
                // sometimes several at once
                if i % 7 < 4 {
                    wasi_clocks::monotonic_clock::wait_for(1_000_000).await;
                }
            }
            drop(publisher);
        },
        async {
            let first = leaves.next().await;
            wasi_clocks::monotonic_clock::wait_for(10_000_000).await;
            drop((first, leaves));
        }
    );
    // `all` wasn't read until now
    let received = futures::join!(
        read_slowly(all, &[0]),
        read_slowly(fast, &[0]),
        read_slowly(latest, &[0]),
        read_slowly(irregular, &[0]),
        read_slowly(slow, &[0]),
    );
    assert_eq!(received.0, (0..COUNT).collect::<Vec<_>>());
    assert_eq!(received.1, [97, 98, 99]);
    assert_eq!(received.2, [99]);
    assert_eq!(received.3, [98, 99]);
    assert_eq!(received.4, [95, 96, 97, 98, 99]);
    println!("ok: unread messages are kept until the queue is full");

    // --- now they read meanwhile, and there are only a few buffers
    let publisher = Publisher::new(8, 64);
    let subscribe = |queue| publisher.get_stream(queue);
    let streams = (subscribe(1), subscribe(3), subscribe(2), subscribe(100));
    let (a, b, c, d, ()) = futures::join!(
        read_slowly(streams.0, &[0]),
        read_slowly(streams.1, &[0, 0, 5, 1]),
        read_slowly(streams.2, &[3, 0, 1]),
        read_slowly(streams.3, &[7]),
        async {
            for i in 0..COUNT {
                let buffer = publisher.allocate().await;
                publisher
                    .publish(write(buffer, &i.to_string()))
                    .await
                    .unwrap();
                if i % 5 < 3 {
                    wasi_clocks::monotonic_clock::wait_for(1_000_000).await;
                }
            }
            drop(publisher);
        }
    );
    for received in [a, b, c, d] {
        assert!(
            received.windows(2).all(|pair| pair[0] < pair[1]),
            "{received:?}"
        );
        assert_eq!(received.last(), Some(&(COUNT - 1)), "{received:?}");
        assert!(received.len() > 5, "{received:?}");
    }
    println!("ok: everybody gets the messages in order, and always the last one");
}

async fn run() {
    let publisher = Publisher::new(2, 256);
    let mut first = publisher.get_stream(1);
    let mut second = publisher.get_stream(1);
    let mut received = Vec::new();

    // --- both subscribers get a read-only lease of the same data
    for value in ["one", "two"] {
        let buffer = publisher.allocate().await;
        let ((a, b), ()) = futures::join!(
            async { futures::join!(first.next(), second.next()) },
            async { publisher.publish(write(buffer, value)).await.unwrap() }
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
    assert!(matches!(publisher.publish(buffer).await, Err(Error::Empty)));
    let buffer = publisher.allocate().await;
    let _ = buffer
        .attach(AttachOptions::WRITE)
        .unwrap()
        .addr
        .take_handle();
    let attached = buffer.clone();
    assert!(matches!(publisher.publish(buffer).await, Err(Error::Busy)));
    attached.detach(0);
    println!("ok: publish refuses empty and attached buffers");

    // --- forward a block from elsewhere, nothing is copied
    let upstream = Buffer::new(64)
        .fill::<flat::String<u32>, _>(|w| w.set("upstream"))
        .unwrap();
    let (message, _other, ()) = futures::join!(first.next(), second.next(), async {
        publisher
            .publish(upstream.into_memory_block())
            .await
            .unwrap()
    });
    assert_eq!(
        text(&Message::from_memory_block(message.unwrap())),
        "upstream"
    );
    println!("ok: existing data published");

    queues().await;
    println!("pool example passed");
}

fn main() {
    wit_bindgen::block_on(run());
}
