// Reads its arguments and creates its results in shared memory, the same as ../filter in Rust
#include "filter.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

// shorter names for the flat types
#define READINGS(name) filter_flat_list_test_typed_analysis_reading_##name
#define SUMMARY(name) filter_flat_result_list_string_string_##name
#define SAMPLES(name) filter_flat_list_f32_##name
#define COUNT(name) filter_flat_list_u32_##name
#define EVENTS(name) filter_flat_list_test_typed_analysis_event_##name
typedef filter_flat_test_typed_analysis_event_t event_t;
typedef filter_flat_test_typed_analysis_reading_t reading_t;
typedef test_shm_exchange_own_memory_block_t buffer_t;

// not accessible, the caller sent invalid data, or a lack of resources
static void check(filter_shm_status_t status) {
  if (status != FILTER_SHM_OK) {
    fprintf(stderr, "filter.c: shared memory error %d\n", status);
    abort();
  }
}

static float average(const SAMPLES(t) *samples) {
  const float *data = SAMPLES(data)(samples);
  float sum = 0;
  for (uint32_t i = 0; i < samples->len; ++i) {
    sum += data[i];
  }
  return sum / (float) samples->len;
}

struct summary_context {
  const reading_t *readings;
  uint32_t count;
  float threshold;
};

static bool fill_error(filter_shm_writer_t *w, SUMMARY(t) *summary, void *context) {
  const reading_t *reading = (const reading_t *) context;
  summary->is_err = true;
  return filter_flat_string_set(w, &summary->val.err, filter_flat_string_data(&reading->name), reading->name.len);
}

// called again with a larger buffer if the one of the caller is too small
static bool fill_summary(filter_shm_writer_t *w, SUMMARY(t) *summary, void *context) {
  const struct summary_context *c = (const struct summary_context *) context;
  uint32_t selected = 0;
  for (uint32_t i = 0; i < c->count; ++i) {
    selected += average(&c->readings[i].samples) >= c->threshold;
  }
  summary->is_err = false;
  filter_flat_string_t *line = filter_flat_list_string_allocate(w, &summary->val.ok, selected);
  if (line == NULL) {
    return false;
  }
  for (uint32_t i = 0; i < c->count; ++i) {
    const reading_t *r = &c->readings[i];
    float value = average(&r->samples);
    if (value < c->threshold) {
      continue;
    }
    // strings aren't terminated by a zero
    bool comment = r->comment.is_some;
    const char *format = "%u: %.*s = %g (%.*s)";
#define ARGUMENTS                                                                                  \
  format, (unsigned) r->id, (int) r->name.len, filter_flat_string_data(&r->name), (double) value,  \
      comment ? (int) r->comment.val.len : 1,                                                      \
      comment ? filter_flat_string_data(&r->comment.val) : "-"
    int len = snprintf(NULL, 0, ARGUMENTS);
    char *text = (char *) malloc((size_t) len + 1);
    if (text == NULL) {
      abort();
    }
    snprintf(text, (size_t) len + 1, ARGUMENTS);
    // an error is remembered by the writer
    filter_flat_string_set(w, line++, text, (size_t) len);
    free(text);
  }
  return true;
}

void exports_test_typed_analysis_summarize(READINGS(borrow_t) argument, float threshold, buffer_t result_buffer, exports_test_typed_analysis_returned_t *ret) {
  filter_shm_reader_t reader;
  const READINGS(t) *readings;
  check(READINGS(read)(argument, &reader, &readings));
  struct summary_context context = { READINGS(data)(readings), readings->len, threshold };
  SUMMARY(owned_t) result;
  const reading_t *empty = NULL;
  for (uint32_t i = 0; i < context.count && empty == NULL; ++i) {
    if (context.readings[i].samples.len == 0) {
      empty = &context.readings[i];
    }
  }
  if (empty != NULL) {
    check(SUMMARY(fill)(result_buffer, fill_error, (void *) empty, &result));
  } else {
    check(SUMMARY(fill)(result_buffer, fill_summary, &context, &result));
  }
  SUMMARY(return)(result, ret);
  filter_shm_close(&reader);
  READINGS(drop_borrow)(argument);
}

uint32_t exports_test_typed_analysis_count(READINGS(borrow_t) argument) {
  filter_shm_reader_t reader;
  const READINGS(t) *readings;
  check(READINGS(read)(argument, &reader, &readings));
  uint32_t count = readings->len;
  filter_shm_close(&reader);
  READINGS(drop_borrow)(argument);
  return count;
}

uint32_t exports_test_typed_analysis_version(void) {
  return 1;
}

struct ramp_context {
  uint32_t count;
  float step;
};

static bool fill_ramp(filter_shm_writer_t *w, SAMPLES(t) *list, void *context) {
  const struct ramp_context *c = (const struct ramp_context *) context;
  float *samples = SAMPLES(allocate)(w, list, c->count);
  for (uint32_t i = 0; samples != NULL && i < c->count; ++i) {
    samples[i] = (float) i * c->step;
  }
  return samples != NULL;
}

filter_callback_code_t exports_test_typed_analysis_ramp(uint32_t count, float step, buffer_t result_buffer) {
  exports_test_typed_analysis_returned_t ret;
  test_shm_exchange_block_layout_t layout;
  test_shm_exchange_method_memory_block_layout(test_shm_exchange_borrow_memory_block(result_buffer), &layout);
  // the size is known, so ask the caller for a larger buffer instead of creating one
  uint32_t required = 8 + 4 * count;
  if (layout.size < required) {
    filter_shm_overflow(result_buffer, required, &ret);
  } else {
    struct ramp_context context = { count, step };
    SAMPLES(owned_t) result;
    check(SAMPLES(fill)(result_buffer, fill_ramp, &context, &result));
    SAMPLES(return)(result, &ret);
  }
  exports_test_typed_analysis_ramp_return(ret);
  return FILTER_CALLBACK_CODE_EXIT;
}

filter_callback_code_t exports_test_typed_analysis_ramp_callback(filter_event_t *event) {
  (void) event;
  return FILTER_CALLBACK_CODE_EXIT;
}

// a `map` has the same layout as a list of tuples
#define TABLES(name) filter_flat_list_tuple2_string_test_typed_analysis_table_##name
#define SUMS(name) filter_flat_list_tuple2_string_tuple2_array2_f32_string_##name

static bool fill_sums(filter_shm_writer_t *w, SUMS(t) *list, void *context) {
  const TABLES(t) *tables = (const TABLES(t) *) context;
  filter_flat_tuple2_string_tuple2_array2_f32_string_t *entry = SUMS(allocate)(w, list, tables->len);
  if (entry == NULL) {
    return false;
  }
  for (uint32_t i = 0; i < tables->len; ++i, ++entry) {
    const filter_flat_tuple2_string_test_typed_analysis_table_t *source = &TABLES(data)(tables)[i];
    filter_flat_string_set(w, &entry->f0, filter_flat_string_data(&source->f0), source->f0.len);
    for (int row = 0; row < 2; ++row) {
      const float *values = source->f1.rows.items[row].items;
      entry->f1.f0.items[row] = values[0] + values[1] + values[2];
    }
    char text[64];
    const filter_flat_string_t *labels = source->f1.labels.items;
    int len = snprintf(text, sizeof(text), "%.*s+%.*s", (int) labels[0].len, filter_flat_string_data(&labels[0]),
        (int) labels[1].len, filter_flat_string_data(&labels[1]));
    filter_flat_string_set(w, &entry->f1.f1, text, (size_t) len);
  }
  return true;
}

void exports_test_typed_analysis_sums(TABLES(borrow_t) argument, buffer_t result_buffer, exports_test_typed_analysis_returned_t *ret) {
  filter_shm_reader_t reader;
  const TABLES(t) *tables;
  check(TABLES(read)(argument, &reader, &tables));
  SUMS(owned_t) result;
  check(SUMS(fill)(result_buffer, fill_sums, (void *) tables, &result));
  SUMS(return)(result, ret);
  filter_shm_close(&reader);
  TABLES(drop_borrow)(argument);
}

void exports_test_typed_analysis_pause(bool active) {
  if (active) {
    filter_backpressure_inc();
  } else {
    filter_backpressure_dec();
  }
}

struct watch_task {
  SAMPLES(borrow_t) argument;
  // already accessible while this waits
  filter_shm_reader_t reader;
  const SAMPLES(t) *samples;
  exports_test_typed_analysis_future_f32_t future;
  float limit;
  exports_test_typed_analysis_checks_t checks;
  buffer_t result_buffer;
  filter_waitable_set_t set;
};

static void set_task(void *task) { filter_context_set_0(task); }
static void *get_task(void) { return filter_context_get_0(); }

// Without `events` this only counts them
static uint32_t find_crossings(const struct watch_task *task, event_t *events) {
  const float *values = SAMPLES(data)(task->samples);
  uint32_t count = 0;
  for (uint32_t i = 1; i < task->samples->len; ++i) {
    bool before = values[i - 1] >= task->limit, now = values[i] >= task->limit;
    bool rising = !before && now && (task->checks & EXPORTS_TEST_TYPED_ANALYSIS_CHECKS_RISING);
    bool falling = before && !now && (task->checks & EXPORTS_TEST_TYPED_ANALYSIS_CHECKS_FALLING);
    if (!rising && !falling) {
      continue;
    }
    if (events != NULL) {
      event_t *event = &events[count];
      event->tag = FILTER_FLAT_TEST_TYPED_ANALYSIS_EVENT_CROSSING;
      event->val.crossing.f0 = i;
      event->val.crossing.f1 = values[i];
      event->val.crossing.f2 = falling ? FILTER_FLAT_TEST_TYPED_ANALYSIS_LEVEL_INFO
          : values[i] >= 2 * task->limit ? FILTER_FLAT_TEST_TYPED_ANALYSIS_LEVEL_ALARM
          : FILTER_FLAT_TEST_TYPED_ANALYSIS_LEVEL_WARNING;
    }
    ++count;
  }
  return count;
}

static bool fill_events(filter_shm_writer_t *w, EVENTS(t) *list, void *context) {
  const struct watch_task *task = (const struct watch_task *) context;
  uint32_t count = find_crossings(task, NULL);
  uint32_t used = count > 0 ? count : 1;
  event_t *events = EVENTS(allocate)(w, list, used + 2);
  if (events == NULL) {
    return false;
  }
  find_crossings(task, events);
  if (count == 0) {
    events[0].tag = FILTER_FLAT_TEST_TYPED_ANALYSIS_EVENT_QUIET;
    // the bits are the same as in the parameter
    events[0].val.quiet = task->checks;
  }
  char text[32];
  int len = snprintf(text, sizeof(text), "%u samples", (unsigned) task->samples->len);
  events[used].tag = FILTER_FLAT_TEST_TYPED_ANALYSIS_EVENT_MESSAGE;
  events[used + 1].tag = FILTER_FLAT_TEST_TYPED_ANALYSIS_EVENT_END;
  return filter_flat_string_set(w, &events[used].val.message, text, (size_t) len);
}

static filter_callback_code_t finish_watch(struct watch_task *task, bool cancelled) {
  EVENTS(owned_t) result = { 0 };
  if (cancelled) {
    // it belongs to this call
    test_shm_exchange_memory_block_drop_own(task->result_buffer);
  } else {
    check(EVENTS(fill)(task->result_buffer, fill_events, task, &result));
  }
  filter_shm_close(&task->reader);
  // everything borrowed has to be dropped before the call ends
  SAMPLES(drop_borrow)(task->argument);
  exports_test_typed_analysis_future_f32_drop_readable(task->future);
  if (task->set != 0) {
    filter_waitable_set_drop(task->set);
  }
  free(task);
  if (cancelled) {
    filter_task_cancel();
  } else {
    // no overflow is possible, as the caller can't repeat the call with the same future
    exports_test_typed_analysis_watch_return(EVENTS(into_memory_block)(result));
  }
  return FILTER_CALLBACK_CODE_EXIT;
}

filter_callback_code_t exports_test_typed_analysis_watch(SAMPLES(borrow_t) samples, exports_test_typed_analysis_future_f32_t limit, exports_test_typed_analysis_checks_t checks, buffer_t result_buffer) {
  struct watch_task *task = (struct watch_task *) calloc(1, sizeof(*task));
  if (task == NULL) {
    abort();
  }
  task->argument = samples;
  task->future = limit;
  task->checks = checks;
  task->result_buffer = result_buffer;
  check(SAMPLES(read)(samples, &task->reader, &task->samples));
  filter_waitable_status_t status = exports_test_typed_analysis_future_f32_read(limit, &task->limit);
  if (status != FILTER_WAITABLE_STATUS_BLOCKED) {
    return finish_watch(task, false);
  }
  task->set = filter_waitable_set_new();
  filter_waitable_join(limit, task->set);
  set_task(task);
  return FILTER_CALLBACK_CODE_WAIT(task->set);
}

filter_callback_code_t exports_test_typed_analysis_watch_callback(filter_event_t *event) {
  struct watch_task *task = (struct watch_task *) get_task();
  set_task(NULL);
  filter_waitable_join(task->future, 0);
  bool cancelled = event->event == FILTER_EVENT_CANCEL;
  if (cancelled) {
    exports_test_typed_analysis_future_f32_cancel_read(task->future);
  }
  return finish_watch(task, cancelled);
}

#define STREAM(name) exports_test_typed_analysis_stream_own_lease_##name
#define FUTURE(name) exports_test_typed_analysis_future_own_lease_##name
typedef exports_test_typed_analysis_tuple2_stream_own_lease_option_future_own_lease_t parts_t;

struct gather_task {
  parts_t parts;
  bool end_of_stream;
  exports_test_typed_analysis_own_lease_t block; // of the pending read
  char text[256];
  size_t len;
  buffer_t result_buffer;
  filter_waitable_set_t set;
};

// natively this is a pointer
static uintptr_t gather_source(const struct gather_task *task) {
  return task->end_of_stream ? task->parts.f1.val : task->parts.f0;
}

// The read ended: use the block, if there is one
static void gather_received(struct gather_task *task, filter_waitable_status_t status) {
  filter_waitable_state_t state = FILTER_WAITABLE_STATE(status);
  bool received = task->end_of_stream ? state == FILTER_WAITABLE_COMPLETED : FILTER_WAITABLE_COUNT(status) > 0;
  if (received) {
    filter_flat_string_block_t block = filter_flat_string_from_lease(task->block);
    filter_shm_reader_t reader;
    const filter_flat_string_t *word;
    check(filter_flat_string_read(filter_flat_string_borrow(block), &reader, &word));
    if (task->len + word->len + 1 > sizeof(task->text)) {
      abort();
    }
    if (task->len > 0) {
      task->text[task->len++] = ' ';
    }
    if (word->len > 0) {
      memcpy(task->text + task->len, filter_flat_string_data(word), word->len);
    }
    task->len += word->len;
    filter_shm_close(&reader);
    filter_flat_string_drop(block);
  }
  if (task->end_of_stream) {
    task->parts.f1.is_some = false;
    FUTURE(drop_readable)(task->parts.f1.val);
  } else if (state == FILTER_WAITABLE_DROPPED) {
    task->end_of_stream = true;
    STREAM(drop_readable)(task->parts.f0);
  }
}

static bool fill_gathered(filter_shm_writer_t *w, filter_flat_string_t *text, void *context) {
  const struct gather_task *task = (const struct gather_task *) context;
  return filter_flat_string_set(w, text, task->text, task->len);
}

static void gather_free(struct gather_task *task) {
  if (task->set != 0) {
    filter_waitable_set_drop(task->set);
  }
  free(task);
}

// Read until this has to wait, or until everything is there
static filter_callback_code_t gather_continue(struct gather_task *task) {
  while (!task->end_of_stream || task->parts.f1.is_some) {
    filter_waitable_status_t status = task->end_of_stream
        ? FUTURE(read)(task->parts.f1.val, &task->block)
        : STREAM(read)(task->parts.f0, &task->block, 1);
    if (status == FILTER_WAITABLE_STATUS_BLOCKED) {
      if (task->set == 0) {
        task->set = filter_waitable_set_new();
      }
      filter_waitable_join(gather_source(task), task->set);
      set_task(task);
      return FILTER_CALLBACK_CODE_WAIT(task->set);
    }
    gather_received(task, status);
  }
  filter_flat_string_owned_t result;
  check(filter_flat_string_fill(task->result_buffer, fill_gathered, task, &result));
  gather_free(task);
  exports_test_typed_analysis_gather_return(filter_flat_string_into_memory_block(result));
  return FILTER_CALLBACK_CODE_EXIT;
}

filter_callback_code_t exports_test_typed_analysis_gather(parts_t *parts, buffer_t result_buffer) {
  struct gather_task *task = (struct gather_task *) calloc(1, sizeof(*task));
  if (task == NULL) {
    abort();
  }
  task->parts = *parts;
  task->result_buffer = result_buffer;
  return gather_continue(task);
}

filter_callback_code_t exports_test_typed_analysis_gather_callback(filter_event_t *event) {
  struct gather_task *task = (struct gather_task *) get_task();
  set_task(NULL);
  filter_waitable_join(gather_source(task), 0);
  if (event->event != FILTER_EVENT_CANCEL) {
    gather_received(task, event->code);
    return gather_continue(task);
  }
  // a block could have arrived in the meantime
  gather_received(task, task->end_of_stream ? FUTURE(cancel_read)(task->parts.f1.val)
                                            : STREAM(cancel_read)(task->parts.f0));
  if (!task->end_of_stream) {
    STREAM(drop_readable)(task->parts.f0);
  }
  if (task->parts.f1.is_some) {
    FUTURE(drop_readable)(task->parts.f1.val);
  }
  test_shm_exchange_memory_block_drop_own(task->result_buffer);
  gather_free(task);
  filter_task_cancel();
  return FILTER_CALLBACK_CODE_EXIT;
}

struct delayed_task {
  FUTURE(writer_t) writer;
  exports_test_typed_analysis_own_lease_t block;
  filter_waitable_set_t set;
};

static filter_callback_code_t finish_delayed(struct delayed_task *task, filter_waitable_status_t status) {
  if (FILTER_WAITABLE_STATE(status) != FILTER_WAITABLE_COMPLETED) {
    // the caller isn't interested, so the block still belongs to this component
    test_shm_exchange_lease_drop_own(task->block);
  }
  FUTURE(drop_writable)(task->writer);
  if (task->set != 0) {
    filter_waitable_set_drop(task->set);
  }
  free(task);
  return FILTER_CALLBACK_CODE_EXIT;
}

filter_callback_code_t exports_test_typed_analysis_delayed(filter_flat_string_borrow_t text) {
  struct delayed_task *task = (struct delayed_task *) calloc(1, sizeof(*task));
  if (task == NULL) {
    abort();
  }
  filter_shm_reader_t reader;
  const filter_flat_string_t *string;
  exports_test_typed_analysis_tuple2_u32_future_own_lease_t ret;
  check(filter_flat_string_read(text, &reader, &string));
  ret.f0 = string->len;
  filter_shm_close(&reader);
  // stays leased after the end of this call
  task->block = filter_flat_string_into_lease(filter_flat_string_clone(text));
  filter_flat_string_drop_borrow(text);
  ret.f1 = FUTURE(new)(&task->writer);
  exports_test_typed_analysis_delayed_return(ret);

  filter_waitable_status_t status = FUTURE(write)(task->writer, &task->block);
  if (status != FILTER_WAITABLE_STATUS_BLOCKED) {
    return finish_delayed(task, status);
  }
  task->set = filter_waitable_set_new();
  filter_waitable_join(task->writer, task->set);
  set_task(task);
  return FILTER_CALLBACK_CODE_WAIT(task->set);
}

filter_callback_code_t exports_test_typed_analysis_delayed_callback(filter_event_t *event) {
  struct delayed_task *task = (struct delayed_task *) get_task();
  set_task(NULL);
  filter_waitable_join(task->writer, 0);
  // the call has already returned, so it can't be cancelled
  return finish_delayed(task, event->code);
}

struct exports_test_typed_analysis_accumulator_t {
  float *all;
  size_t len;
  SAMPLES(block_t) latest;
  // the result of the next call of `previous-count`
  COUNT(owned_t) prepared;
};

static bool fill_empty(filter_shm_writer_t *w, SAMPLES(t) *list, void *context) {
  (void) w, (void) list, (void) context;
  return true; // new values are empty
}

static bool fill_count(filter_shm_writer_t *w, COUNT(t) *list, void *context) {
  const exports_test_typed_analysis_accumulator_t *self =
      (const exports_test_typed_analysis_accumulator_t *) context;
  uint32_t count = (uint32_t) self->len;
  return COUNT(copy)(w, list, &count, 1);
}

static void append(exports_test_typed_analysis_accumulator_t *self, SAMPLES(borrow_t) argument) {
  filter_shm_reader_t reader;
  const SAMPLES(t) *samples;
  check(SAMPLES(read)(argument, &reader, &samples));
  if (samples->len > 0) {
    self->all = (float *) realloc(self->all, (self->len + samples->len) * sizeof(float));
    if (self->all == NULL) {
      abort();
    }
    memcpy(self->all + self->len, SAMPLES(data)(samples), samples->len * sizeof(float));
    self->len += samples->len;
  }
  filter_shm_close(&reader);
}

exports_test_typed_analysis_own_accumulator_t exports_test_typed_analysis_constructor_accumulator(SAMPLES(borrow_t) start) {
  exports_test_typed_analysis_accumulator_t *self =
      (exports_test_typed_analysis_accumulator_t *) calloc(1, sizeof(*self));
  if (self == NULL) {
    abort();
  }
  append(self, start);
  SAMPLES(drop_borrow)(start);
  SAMPLES(owned_t) empty;
  check(SAMPLES(fill)(test_shm_exchange_constructor_memory_block(16), fill_empty, NULL, &empty));
  check(SAMPLES(lease)(empty, &self->latest));
  // the lease keeps the memory
  SAMPLES(drop_owned)(empty);
  check(COUNT(fill)(test_shm_exchange_constructor_memory_block(16), fill_count, self, &self->prepared));
  return exports_test_typed_analysis_accumulator_new(self);
}

void exports_test_typed_analysis_accumulator_destructor(exports_test_typed_analysis_accumulator_t *self) {
  SAMPLES(drop)(self->latest);
  COUNT(drop_owned)(self->prepared);
  free(self->all);
  free(self);
}

void exports_test_typed_analysis_method_accumulator_add(exports_test_typed_analysis_accumulator_t *self, SAMPLES(borrow_t) argument) {
  // keeps the storage of the caller leased, there is no copy of the contents
  SAMPLES(drop)(self->latest);
  self->latest = SAMPLES(clone)(argument);
  append(self, argument);
  SAMPLES(drop_borrow)(argument);
}

static bool fill_all(filter_shm_writer_t *w, SAMPLES(t) *list, void *context) {
  const exports_test_typed_analysis_accumulator_t *self =
      (const exports_test_typed_analysis_accumulator_t *) context;
  return SAMPLES(copy)(w, list, self->all, self->len);
}

void exports_test_typed_analysis_method_accumulator_samples(exports_test_typed_analysis_accumulator_t *self, buffer_t result_buffer, exports_test_typed_analysis_returned_t *ret) {
  SAMPLES(owned_t) result;
  check(SAMPLES(fill)(result_buffer, fill_all, self, &result));
  SAMPLES(return)(result, ret);
}

exports_test_typed_analysis_own_lease_t exports_test_typed_analysis_method_accumulator_latest(exports_test_typed_analysis_accumulator_t *self) {
  return SAMPLES(into_lease)(SAMPLES(clone)(SAMPLES(borrow)(self->latest)));
}

void exports_test_typed_analysis_method_accumulator_previous_count(exports_test_typed_analysis_accumulator_t *self, buffer_t result_buffer, exports_test_typed_analysis_returned_t *ret) {
  COUNT(return)(self->prepared, ret);
  // keeps the buffer of this call for the next one
  check(COUNT(fill)(result_buffer, fill_count, self, &self->prepared));
}

static bool fill_joined(filter_shm_writer_t *w, filter_flat_string_t *text, void *context) {
  const filter_flat_list_string_t *words = (const filter_flat_list_string_t *) context;
  const filter_flat_string_t *word = filter_flat_list_string_data(words);
  char joined[256];
  int len = 0;
  for (uint32_t i = 0; i < words->len && len < (int) sizeof(joined); ++i) {
    len += snprintf(joined + len, sizeof(joined) - (size_t) len, "%s%.*s", i > 0 ? " " : "", (int) word[i].len, filter_flat_string_data(&word[i]));
  }
  if (len >= (int) sizeof(joined)) {
    abort();
  }
  return filter_flat_string_set(w, text, joined, (size_t) len);
}

// the function which doesn't belong to an interface
void exports_filter_join(filter_flat_list_string_borrow_t argument, filter_own_memory_block_t result_buffer, filter_returned_t *ret) {
  filter_shm_reader_t reader;
  const filter_flat_list_string_t *words;
  check(filter_flat_list_string_read(argument, &reader, &words));
  filter_flat_string_owned_t result;
  check(filter_flat_string_fill(result_buffer, fill_joined, (void *) words, &result));
  filter_flat_string_return(result, ret);
  filter_shm_close(&reader);
  filter_flat_list_string_drop_borrow(argument);
}
