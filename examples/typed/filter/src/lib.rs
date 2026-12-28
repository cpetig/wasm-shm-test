//! Reads its arguments and creates its results in shared memory
use exports::test::typed::analysis::{Guest, GuestAccumulator};
use flat_types::test_typed_analysis::{Reading, ReadingView};
use std::cell::RefCell;
use wasm_shm::flat::{self, Assign, Fill, View};
use wasm_shm::{Block, CallError, Input, Output, Reply};

wit_bindgen::generate!({
    path: "../wit",
    world: "filter",
    shared_memory: ["test:typed/analysis"],
});

struct Filter;

type List<T> = flat::Vec<T, u32>;
type Text = flat::String<u32>;

fn average(samples: &[f32]) -> f32 {
    samples.iter().sum::<f32>() / samples.len() as f32
}

fn samples<'a>(reading: &View<'a, Reading>) -> &'a [f32] {
    reading.samples().as_slice().expect("aligned")
}

impl Guest for Filter {
    type Accumulator = Accumulator;

    fn summarize(
        readings: Input<'_, List<Reading>>,
        threshold: f32,
        result: Output<'_, flat::Result<List<Text>, Text>>,
    ) -> Result<Reply<flat::Result<List<Text>, Text>>, CallError> {
        let readings = readings.view();
        if let Some(empty) = readings.iter().find(|r| samples(r).is_empty()) {
            return result.fill(|w| w.err(|w| w.set(empty.name().as_str())));
        }
        let selected = || {
            let above = move |r: &View<'_, Reading>| average(samples(r)) >= threshold;
            readings.iter().filter(above)
        };
        // called again with a larger buffer if the one of the caller is too small
        result.fill(|w| {
            w.ok(|mut list| {
                list.allocate(selected().count())?;
                for reading in selected() {
                    // the only heap allocation, just because formatting is easier this way
                    let text = format!(
                        "{}: {} = {} ({})",
                        reading.id().get(),
                        reading.name().as_str(),
                        average(samples(&reading)),
                        reading.comment().get().map_or("-", |c| c.as_str())
                    );
                    list.push(|w| w.set(&text))?;
                }
                list.finish()
            })
        })
    }

    fn count(readings: Input<'_, List<Reading>>) -> u32 {
        readings.view().count() as u32
    }

    fn version() -> u32 {
        1
    }

    async fn ramp(
        count: u32,
        step: f32,
        result: Output<'_, List<f32>>,
    ) -> Result<Reply<List<f32>>, CallError> {
        // the size is known: this function insists on the buffer of the caller
        let required = 8 + 4 * count;
        if result.capacity() < required {
            return Ok(result.overflow(required));
        }
        result.fill(|w| {
            w.fill_slice(count as usize, |samples| {
                for (i, sample) in samples.iter_mut().enumerate() {
                    *sample = i as f32 * step;
                }
            })
        })
    }
}

#[derive(Default)]
struct Accumulator {
    all: RefCell<Vec<f32>>,
    latest: RefCell<Option<Block<List<f32>>>>,
}

impl GuestAccumulator for Accumulator {
    fn new() -> Self {
        Self::default()
    }

    fn add(&self, samples: Input<'_, List<f32>>) {
        // keeps the storage of the caller leased, there is no copy of the contents
        *self.latest.borrow_mut() = Some(samples.to_block());
        let samples = samples.view().as_slice().expect("aligned");
        self.all.borrow_mut().extend_from_slice(samples);
    }

    fn samples(&self, result: Output<'_, List<f32>>) -> Result<Reply<List<f32>>, CallError> {
        result.fill(|w| w.copy_from_slice(&self.all.borrow()))
    }

    fn latest(&self, result: Output<'_, List<f32>>) -> Result<Reply<List<f32>>, CallError> {
        match &*self.latest.borrow() {
            // ignores the buffer of the caller
            Some(block) => Ok(block.clone().into()),
            None => result.fill(|w| w.copy_from_slice(&[])),
        }
    }
}

export!(Filter);
