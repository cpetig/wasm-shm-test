//! Two subscribers reading the same memory, see ../wit/message.wit
use flat_types::test_message_source::SampleView;
use test::message::source::{run, subscribe, Message};
use wit_bindgen::rt::async_support::StreamReader;

wit_bindgen::generate!({
    path: "../wit",
    world: "consumer",
    shared_memory: ["test:message/source"],
});

/// The borrow checker makes sure that the data isn't used after the message
fn describe(message: &Message) -> String {
    let data = message.data();
    let text = data.read(|samples| {
        let sample = samples.iter().next().expect("one sample");
        let values = sample.values().as_slice().expect("aligned").to_vec();
        format!("{} {values:?}", sample.channel().as_str())
    });
    format!("{}: {}", message.number(), text.expect("valid"))
}

async fn collect(mut messages: StreamReader<Message>) -> Vec<String> {
    let mut received = Vec::new();
    while let Some(message) = messages.next().await {
        received.push(describe(&message));
    }
    received
}

async fn example() {
    let (first, second, gone) = (subscribe(), subscribe(), subscribe());
    drop(gone);
    let (a, b, ()) = futures::join!(collect(first), collect(second), run(20));
    a.iter().take(3).for_each(|line| println!("{line}"));
    assert_eq!(a[2], "2: temperature [22.0, 22.0, 22.0]");
    assert_eq!((a.len(), &a), (20, &b));
    println!("message example passed");
}

fn main() {
    wit_bindgen::block_on(example());
}
