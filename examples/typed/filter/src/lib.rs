//! Reads its arguments and creates its results in shared memory
use exports::test::typed::analysis::{Checks, Guest as AnalysisGuest, GuestAccumulator};
use flat_types::test_typed_analysis::{
    self as types, Event, EventCreator, Level, Reading, ReadingView, Table, TableView,
};
use std::cell::RefCell;
use wasm_shm::flat::{self, Assign, Fill, View};
use wasm_shm::{Block, Buffer, CallError, Future, Input, Output, Owned, Reply, Stream};
use wit_bindgen::FutureReader;

wit_bindgen::generate!({
    path: "../wit",
    world: "filter",
    shared_memory: ["test:typed/analysis", "$root"],
});

struct Filter;

type List<T> = flat::Vec<T, u32>;
type Text = flat::String<u32>;
/// a `map` has the same layout as a list of tuples
type Tables = List<flat::Tuple2<Text, Table>>;
type Sums = List<flat::Tuple2<Text, flat::Tuple2<[f32; 2], Text>>>;

fn average(samples: &[f32]) -> f32 {
    samples.iter().sum::<f32>() / samples.len() as f32
}

fn samples<'a>(reading: &View<'a, Reading>) -> &'a [f32] {
    reading.samples().as_slice().expect("aligned")
}

// the function which doesn't belong to an interface
impl Guest for Filter {
    fn join(words: Input<'_, List<Text>>, result: Output<Text>) -> Result<Reply<Text>, CallError> {
        let words: Vec<_> = words.view().iter().map(|word| word.as_str()).collect();
        result.fill(|w| w.set(&words.join(" ")))
    }
}

impl AnalysisGuest for Filter {
    type Accumulator = Accumulator;

    fn summarize(
        readings: Input<'_, List<Reading>>,
        threshold: f32,
        result: Output<flat::Result<List<Text>, Text>>,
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
        result: Output<List<f32>>,
    ) -> Result<Reply<List<f32>>, CallError> {
        // the size is known, so ask the caller for a larger buffer instead of creating one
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

    fn sums(tables: Input<'_, Tables>, result: Output<Sums>) -> Result<Reply<Sums>, CallError> {
        let tables = tables.view();
        result.fill(|mut list| {
            list.allocate(tables.count())?;
            for (name, table) in tables.iter().map(|entry| entry.get()) {
                let sum = |row: usize| {
                    let row = table.rows().get(row).unwrap();
                    row.as_array().expect("aligned").iter().sum()
                };
                let labels: Vec<_> = table.labels().iter().map(|l| l.as_str()).collect();
                list.push(|mut w| {
                    w.set_0(|w| w.set(name.as_str()))?;
                    w.set_1(|mut w| {
                        w.set_0(|w| w.set([sum(0), sum(1)]))?;
                        w.set_1(|w| w.set(&labels.join("+")))?;
                        w.finish()
                    })?;
                    w.finish()
                })?;
            }
            list.finish()
        })
    }

    async fn gather(
        (mut words, last): (Stream<Text>, Option<Future<Text>>),
        result: Output<Text>,
    ) -> Result<Owned<Text>, CallError> {
        let mut all = Vec::new();
        while let Some(word) = words.next().await {
            all.push(word.read(|v| v.as_str().to_string())?);
        }
        if let Some(last) = last {
            all.push(last.get().await.read(|v| v.as_str().to_string())?);
        }
        result.fill(|w| w.set(&all.join(" ")))
    }

    async fn delayed(text: Input<'_, Text>) -> (u32, Future<Text>) {
        let count = text.view().as_str().len() as u32;
        // stays leased after the end of this call
        let block = text.to_block();
        let (writer, reader) = wit_future::new::<Lease>(|| unreachable!("always written"));
        wit_bindgen::spawn(async move {
            // an error if the caller isn't interested
            let _ = writer.write(block.into_lease()).await;
        });
        (count, Future::new(reader))
    }

    fn pause(active: bool) {
        if active {
            wit_bindgen::backpressure_inc();
        } else {
            wit_bindgen::backpressure_dec();
        }
    }

    async fn watch(
        samples: Input<'_, List<f32>>,
        limit: FutureReader<f32>,
        checks: Checks,
        result: Output<List<Event>>,
    ) -> Result<Owned<List<Event>>, CallError> {
        // already accessible while this waits
        let values = samples.try_view()?.as_slice().expect("aligned");
        let limit = limit.await;
        let crossings: Vec<(u32, f32, Level)> = (1u32..)
            .zip(values.windows(2))
            .filter_map(|(i, pair)| match (pair[0] >= limit, pair[1] >= limit) {
                (false, true) if checks.contains(Checks::RISING) => {
                    let alarm = pair[1] >= 2.0 * limit;
                    let level = if alarm { Level::Alarm } else { Level::Warning };
                    Some((i, pair[1], level))
                }
                (true, false) if checks.contains(Checks::FALLING) => {
                    Some((i, pair[1], Level::Info))
                }
                _ => None,
            })
            .collect();
        let message = format!("{} samples", values.len());
        result.fill(|mut w| {
            w.allocate(crossings.len().max(1) + 2)?;
            for (position, value, level) in crossings.iter() {
                w.push(|w| {
                    w.set_crossing(|mut w| {
                        w.set_0(|w| w.set(*position))?;
                        w.set_1(|w| w.set(*value))?;
                        w.set_2(|w| w.set(*level))?;
                        w.finish()
                    })
                })?;
            }
            if crossings.is_empty() {
                // the type inside of shared memory differs from the one of the parameter
                let mut flat = types::Checks::empty();
                if checks.contains(Checks::RISING) {
                    flat = flat | types::Checks::RISING;
                }
                if checks.contains(Checks::FALLING) {
                    flat = flat | types::Checks::FALLING;
                }
                w.push(|w| w.set_quiet(|w| w.set(flat)))?;
            }
            w.push(|w| w.set_message(|w| w.set(&message)))?;
            w.push(|w| w.set_end())?;
            w.finish()
        })
    }
}

struct Accumulator {
    all: RefCell<Vec<f32>>,
    latest: RefCell<Block<List<f32>>>,
    /// the result of the next call of `previous-count`
    prepared: RefCell<Owned<List<u32>>>,
}

fn prepare(buffer: Buffer, count: usize) -> Owned<List<u32>> {
    let result = buffer.write(|w| w.copy_from_slice(&[count as u32]));
    result.expect("large enough")
}

impl GuestAccumulator for Accumulator {
    fn new(start: Input<'_, List<f32>>) -> Self {
        let start = start.view().as_slice().expect("aligned").to_vec();
        let empty = Buffer::new(16).fill(|w| w.copy_from_slice(&[]));
        Self {
            latest: RefCell::new(empty.expect("large enough")),
            prepared: RefCell::new(prepare(Buffer::new(16), start.len())),
            all: RefCell::new(start),
        }
    }

    fn add(&self, samples: Input<'_, List<f32>>) {
        // keeps the storage of the caller leased, there is no copy of the contents
        *self.latest.borrow_mut() = samples.to_block();
        let samples = samples.view().as_slice().expect("aligned");
        self.all.borrow_mut().extend_from_slice(samples);
    }

    fn samples(&self, result: Output<List<f32>>) -> Result<Reply<List<f32>>, CallError> {
        result.fill(|w| w.copy_from_slice(&self.all.borrow()))
    }

    fn latest(&self) -> Block<List<f32>> {
        self.latest.borrow().clone()
    }

    fn previous_count(&self, result: Output<List<u32>>) -> Result<Reply<List<u32>>, CallError> {
        let next = prepare(result.into_buffer(), self.all.borrow().len());
        Ok(self.prepared.replace(next).into())
    }
}

export!(Filter);
