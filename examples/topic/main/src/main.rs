//! Publish and subscribe with types defined in WIT: two subscribers read the same memory, and
//! a second source with invalid data doesn't disturb them.
//! Runs on wasm (`make run-topic`) and natively (`make run-native`).
use flat_types::test_topic_sensor::{Sample, SampleCreator, SampleView};
use test::topic::sensor::{merge, run, samples};
use wasm_shm::flat::{self, Assign, Fill};
use wasm_shm::{AttachOptions, Block, Publisher, Stream, Topic};

wit_bindgen::generate!({
    path: "../wit",
    world: "consumer",
    shared_memory: ["test:topic/sensor"],
});

// native build: the library of the producer
#[cfg(feature = "symmetric")]
#[link(name = "sensor")]
unsafe extern "C" {}

type Samples = flat::Vec<Sample, u32>;

fn describe(block: &Block<Samples>) -> String {
    let read = block.read(|samples| {
        let sample = |s: flat::View<'_, Sample>| {
            let values = s.values().as_slice().expect("aligned").to_vec();
            let note = s.note().get().map_or("", |note| note.as_str());
            format!("{} {values:?} {note}", s.channel().as_str())
        };
        samples.iter().map(sample).collect::<Vec<_>>().join(", ")
    });
    read.expect("valid")
}

async fn collect(mut stream: Stream<Samples>) -> Vec<String> {
    let mut received = Vec::new();
    while let Some(block) = stream.next().await {
        // read-only for everybody
        assert!(block
            .as_memory_block()
            .attach(AttachOptions::WRITE)
            .is_err());
        received.push(describe(&block));
    }
    received
}

async fn example() {
    // --- one producer, two subscribers
    let (first, second) = (samples(1), samples(1));
    let (a, b, ()) = futures::join!(collect(first), collect(second), run(3));
    a.iter().for_each(|line| println!("{line}"));
    assert_eq!((a.len(), &a), (3, &b));
    println!("ok: both subscribers got the same data");

    // --- data of our own is forwarded, both sides know the type
    let mut subscriber = samples(1);
    let own = Topic::<Samples>::new(2, 256);
    let more = own.subscribe(1);
    let (count, ()) = futures::join!(merge(more), async {
        let (sent, received) = futures::join!(
            own.publish(|mut w| {
                w.allocate(1)?;
                w.push(|mut w| {
                    w.set_channel(|w| w.set("own"))?;
                    w.set_values(|w| w.copy_from_slice(&[42.0]))?;
                    w.set_note(|w| w.none())?;
                    w.finish()
                })?;
                w.finish()
            }),
            subscriber.next()
        );
        sent.unwrap();
        println!("{}", describe(&received.unwrap()));
        drop(own);
    });
    assert_eq!(count, 1);
    println!("ok: forwarded a message from a different topic");

    // --- a faulty producer which doesn't use the generated code
    let faulty = Publisher::new(1, 256);
    let stream = Stream::<Samples>::new(faulty.get_stream(1));
    let (count, ()) = futures::join!(merge(stream), async {
        let block = faulty.allocate().await;
        let addr = block.attach(AttachOptions::WRITE).unwrap().addr;
        let addr = addr.take_handle() as *mut [u32; 2];
        unsafe { addr.write_volatile([8, 1000]) };
        block.detach(8);
        faulty.publish(block).await.unwrap();
        // waits until `merge` has dropped it
        drop(faulty.allocate().await);
        drop(faulty);
    });
    assert_eq!(count, 0);
    println!("ok: invalid data was ignored");

    // --- nobody reads before the end, and the producer doesn't wait
    let (latest, some, many, gone) = (samples(1), samples(2), samples(100), samples(100));
    drop(gone);
    run(6).await;
    // the last messages are delivered after the producer has dropped its topic
    let latest = collect(latest).await;
    let (some, many) = futures::join!(collect(some), collect(many));
    println!("{}", latest.join("; "));
    assert_eq!((latest.len(), some.len()), (1, 2));
    // there are only four buffers, one of them was needed to write the last message
    assert!((3..=4).contains(&many.len()), "{}", many.len());
    assert!(many.ends_with(&some) && some.ends_with(&latest));
    assert!(latest[0].starts_with("left [15.0, 16.0, 17.0]"));
    println!("ok: slow subscribers got the latest messages");
    println!("topic example passed");
}

fn main() {
    wit_bindgen::block_on(example());
}
