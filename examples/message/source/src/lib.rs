//! Publishes messages which lend their contents, no other component is involved
use exports::test::message::source::{self, Guest, GuestMessage};
use flat_types::test_message_source::{Sample, SampleCreator};
use std::sync::{Arc, Mutex};
use wasm_shm::flat::{self, Assign, Fill};
use wasm_shm::{Block, Owned, Pool};
use wit_bindgen::rt::async_support::{StreamReader, StreamWriter};

wit_bindgen::generate!({
    path: "../wit",
    world: "producer",
    shared_memory: ["test:message/source"],
});

struct Source;
type Samples = flat::Vec<Sample, u32>;

/// All subscribers get one of these for the same data
struct Message {
    number: u32,
    // the last one returns the buffer to the pool
    data: Arc<Owned<Samples>>,
}

impl GuestMessage for Message {
    fn number(&self) -> u32 {
        self.number
    }
    fn data(&self) -> Block<Samples> {
        self.data.lease().unwrap()
    }
}

static SUBSCRIBERS: Mutex<Vec<StreamWriter<source::Message>>> = Mutex::new(Vec::new());

fn measure(pool: &Pool, number: u32) -> Owned<Samples> {
    let data = pool.take().write(|mut samples| {
        samples.allocate(1)?;
        samples.push(|mut sample| {
            sample.set_channel(|w| w.set("temperature"))?;
            sample.set_values(|w| w.fill_slice(3, |v| v.fill(20.0 + number as f32)))?;
            sample.finish()
        })?;
        samples.finish()
    });
    // the pool gets the buffer back
    pool.receive(data.expect("large enough").into_memory_block())
}

impl Guest for Source {
    type Message = Message;

    fn subscribe() -> StreamReader<source::Message> {
        let (writer, reader) = wit_stream::new();
        SUBSCRIBERS.lock().unwrap().push(writer);
        reader
    }

    async fn run(count: u32) {
        let pool = Pool::new(128);
        let mut subscribers = std::mem::take(&mut *SUBSCRIBERS.lock().unwrap());
        for number in 0..count {
            let data = Arc::new(measure(&pool, number));
            let send = subscribers.iter_mut().map(|subscriber| {
                let data = data.clone();
                // a subscriber which is gone returns the message
                async move {
                    let message = source::Message::new(Message { number, data });
                    drop(subscriber.write_one(message).await);
                }
            });
            futures::future::join_all(send).await;
        }
        // one which is read, and one to write the next message
        println!("used {} buffers", pool.len());
    }
}

export!(Source);
