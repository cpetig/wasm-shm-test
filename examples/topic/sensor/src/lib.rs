//! Offers a topic to other components, knowing nothing but its type
use exports::test::topic::sensor::Guest;
use flat_types::test_topic_sensor::{Sample, SampleCreator};
use std::sync::{Arc, Mutex};
use wasi_clocks::monotonic_clock::wait_for;
use wasm_shm::flat::{self, Assign, Fill};
use wasm_shm::{Stream, Topic};

wit_bindgen::generate!({
    path: "../wit",
    world: "producer",
    shared_memory: ["test:topic/sensor"],
});

struct Sensor;
type Samples = flat::Vec<Sample, u32>;

// not `thread_local!`: on wasm32-wasip3 each task (call of an export) has its own copy
static TOPIC: Mutex<Option<Arc<Topic<Samples>>>> = Mutex::new(None);

fn topic() -> Arc<Topic<Samples>> {
    let mut topic = TOPIC.lock().unwrap();
    // four buffers: this waits if the subscribers keep more than three messages
    let new = || Arc::new(Topic::new(4, 1024));
    topic.get_or_insert_with(new).clone()
}

impl Guest for Sensor {
    fn samples(queue: u32) -> Stream<Samples> {
        topic().subscribe(queue)
    }

    async fn merge(mut more: Stream<Samples>) -> u32 {
        let topic = topic();
        let mut count = 0;
        while let Some(block) = more.next().await {
            // the subscribers would refuse invalid data, but there is no need to bother them
            if block.read(|_| ()).is_ok() {
                topic.forward(block).await.expect("nobody can write to it");
                count += 1;
            }
        }
        count
    }

    async fn run(count: u32) {
        let topic = topic();
        for i in 0..count {
            wait_for(20_000_000).await;
            let result = topic.publish(|mut samples| {
                samples.allocate(2)?;
                for (channel, factor) in [("left", 1.0), ("right", -0.5)] {
                    samples.push(|mut sample| {
                        sample.set_channel(|w| w.set(channel))?;
                        sample.set_values(|w| {
                            w.fill_slice(3, |values| {
                                for (j, value) in values.iter_mut().enumerate() {
                                    *value = (i * 3 + j as u32) as f32 * factor;
                                }
                            })
                        })?;
                        sample.set_note(|w| match i {
                            0 => w.some(|w| w.set("first")),
                            _ => w.none(),
                        })?;
                        sample.finish()
                    })?;
                }
                samples.finish()
            });
            result.await.expect("large enough");
        }
        // ends all streams
        TOPIC.lock().unwrap().take();
    }
}

export!(Sensor);
