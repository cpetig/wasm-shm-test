// Creates arguments in shared memory and looks at the results in place. This does and prints the
// same as ../main in Rust.
#include "app.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

// shorter names for the flat types
#define READINGS(name) app_flat_list_test_typed_analysis_reading_##name
#define SUMMARY(name) app_flat_result_list_string_string_##name
#define SAMPLES(name) app_flat_list_f32_##name
#define EVENTS(name) app_flat_list_test_typed_analysis_event_##name
typedef app_flat_test_typed_analysis_reading_t reading_t;
typedef test_shm_exchange_own_memory_block_t buffer_t;
typedef test_typed_analysis_own_accumulator_t accumulator_t;

// `assert` depends on NDEBUG
#define CHECK(condition)                                                                           \
  do {                                                                                             \
    if (!(condition)) {                                                                            \
      fprintf(stderr, "app.c:%d: failed: %s\n", __LINE__, #condition);                             \
      exit(1);                                                                                     \
    }                                                                                              \
  } while (0)
#define OK(status) CHECK((status) == APP_SHM_OK)

// only wasm: natively there isn't any memory which the host attaches to
static size_t memory_pages(void) {
#ifdef __wasm__
  return __builtin_wasm_memory_size(0);
#else
  return 0;
#endif
}

static buffer_t new_buffer(uint32_t size) {
  return test_shm_exchange_constructor_memory_block(size);
}

static test_shm_exchange_borrow_memory_block_t lend(buffer_t buffer) {
  return test_shm_exchange_borrow_memory_block(buffer);
}

static void fill(app_shm_writer_t *w, reading_t *r, uint32_t id, const char *name, const float *samples, size_t count, const char *comment) {
  r->id = id;
  app_flat_string_set(w, &r->name, name, strlen(name));
  SAMPLES(copy)(w, &r->samples, samples, count);
  if (comment != NULL) {
    r->comment.is_some = true;
    app_flat_string_set(w, &r->comment.val, comment, strlen(comment));
  }
}

// Can the owner write to this buffer? Returns the error of the host
static app_shm_status_t write_attach(test_shm_exchange_borrow_memory_block_t block) {
  test_shm_exchange_memory_area_t area;
  test_shm_exchange_error_t error;
  if (!test_shm_exchange_method_memory_block_attach(block, TEST_SHM_EXCHANGE_ATTACH_OPTIONS_WRITE, &area, &error)) {
    return APP_SHM_HOST_ERROR(error);
  }
  test_shm_exchange_method_memory_block_detach(block, 0);
  return APP_SHM_OK;
}

static bool busy(buffer_t buffer) {
  return write_attach(lend(buffer)) == APP_SHM_HOST_ERROR(TEST_SHM_EXCHANGE_ERROR_BUSY);
}

static bool available(buffer_t buffer) {
  return write_attach(lend(buffer)) == APP_SHM_OK;
}

static SUMMARY(block_t) summarize(READINGS(block_t) readings, float threshold, buffer_t buffer) {
  test_typed_analysis_returned_t returned;
  SUMMARY(block_t) result;
  test_typed_analysis_summarize(READINGS(borrow)(readings), threshold, lend(buffer), &returned);
  OK(SUMMARY(receive)(lend(buffer), &returned, &result, NULL));
  return result;
}

static uint32_t summary_count(SUMMARY(block_t) block) {
  app_shm_reader_t reader;
  const SUMMARY(t) *summary;
  OK(SUMMARY(read)(SUMMARY(borrow)(block), &reader, &summary));
  CHECK(!summary->is_err);
  uint32_t count = summary->val.ok.len;
  app_shm_close(&reader);
  return count;
}

static uint32_t samples_count(SAMPLES(block_t) block) {
  app_shm_reader_t reader;
  const SAMPLES(t) *samples;
  OK(SAMPLES(read)(SAMPLES(borrow)(block), &reader, &samples));
  uint32_t count = samples->len;
  app_shm_close(&reader);
  return count;
}

static SAMPLES(block_t) publish_samples(buffer_t buffer, const float *data, size_t count) {
  app_shm_writer_t w;
  SAMPLES(t) *list;
  SAMPLES(block_t) result;
  OK(SAMPLES(create)(&w, lend(buffer), &list));
  SAMPLES(copy)(&w, list, data, count);
  OK(SAMPLES(publish)(&w, &result));
  return result;
}

// Wait for an event of a subtask, or of the end of a future
static uint32_t wait_for(uintptr_t waitable) {
  app_waitable_set_t set = app_waitable_set_new();
  app_event_t event;
  app_waitable_join(waitable, set);
  app_waitable_set_wait(set, &event);
  CHECK(event.waitable == waitable);
  app_waitable_join(waitable, 0);
  app_waitable_set_drop(set);
  return event.code;
}

static void wait_for_result(app_subtask_status_t status) {
  if (APP_SUBTASK_STATE(status) != APP_SUBTASK_RETURNED) {
    app_subtask_t subtask = APP_SUBTASK_HANDLE(status);
    while (APP_SUBTASK_STATE(wait_for(subtask)) != APP_SUBTASK_RETURNED) {
    }
    app_subtask_drop(subtask);
  }
}

// Call the async function and wait for the result
static void ramp(uint32_t count, float step, buffer_t buffer, test_typed_analysis_returned_t *returned) {
  wait_for_result(test_typed_analysis_ramp(count, step, lend(buffer), returned));
}

static SAMPLES(block_t) all_samples(accumulator_t accumulator, buffer_t buffer) {
  test_typed_analysis_returned_t returned;
  SAMPLES(block_t) result;
  test_typed_analysis_method_accumulator_samples(test_typed_analysis_borrow_accumulator(accumulator), lend(buffer), &returned);
  OK(SAMPLES(receive)(lend(buffer), &returned, &result, NULL));
  return result;
}

static SAMPLES(block_t) latest_samples(accumulator_t accumulator, buffer_t buffer) {
  test_typed_analysis_returned_t returned;
  SAMPLES(block_t) result;
  test_typed_analysis_method_accumulator_latest(test_typed_analysis_borrow_accumulator(accumulator), lend(buffer), &returned);
  OK(SAMPLES(receive)(lend(buffer), &returned, &result, NULL));
  return result;
}

static void add(accumulator_t accumulator, SAMPLES(block_t) samples) {
  test_typed_analysis_method_accumulator_add(test_typed_analysis_borrow_accumulator(accumulator), SAMPLES(borrow)(samples));
}

// Prints one line for all events, and drops the block
static void print_events(const char *what, buffer_t buffer, const test_typed_analysis_returned_t *returned) {
  static const char *levels[] = { "info", "warning", "alarm" };
  EVENTS(block_t) block;
  app_shm_reader_t reader;
  const EVENTS(t) *events;
  OK(EVENTS(receive)(lend(buffer), returned, &block, NULL));
  OK(EVENTS(read)(EVENTS(borrow)(block), &reader, &events));
  printf("ok: %s ", what);
  for (uint32_t i = 0; i < events->len; ++i) {
    const app_flat_test_typed_analysis_event_t *event = &EVENTS(data)(events)[i];
    if (i > 0) {
      printf(", ");
    }
    // the reader has checked that `tag` and `f2` are valid
    switch (event->tag) {
      case APP_FLAT_TEST_TYPED_ANALYSIS_EVENT_CROSSING:
        printf("%g at %u (%s)", (double) event->val.crossing.f1, (unsigned) event->val.crossing.f0,
               levels[event->val.crossing.f2]);
        break;
      case APP_FLAT_TEST_TYPED_ANALYSIS_EVENT_QUIET:
        printf("quiet (%d%d)",
               (event->val.quiet & APP_FLAT_TEST_TYPED_ANALYSIS_CHECKS_RISING) != 0,
               (event->val.quiet & APP_FLAT_TEST_TYPED_ANALYSIS_CHECKS_FALLING) != 0);
        break;
      case APP_FLAT_TEST_TYPED_ANALYSIS_EVENT_MESSAGE:
        printf("%.*s", (int) event->val.message.len, app_flat_string_data(&event->val.message));
        break;
      default:
        printf("end");
    }
  }
  printf("\n");
  app_shm_close(&reader);
  EVENTS(drop)(block);
}

// Is the value used by the callee?
static bool write_limit(test_typed_analysis_future_f32_writer_t writer, float limit) {
  app_waitable_status_t status = test_typed_analysis_future_f32_write(writer, &limit);
  if (status == APP_WAITABLE_STATUS_BLOCKED) {
    status = wait_for(writer);
  }
  test_typed_analysis_future_f32_drop_writable(writer);
  return APP_WAITABLE_STATE(status) == APP_WAITABLE_COMPLETED;
}

// Cancel a call which didn't return yet, `reader` is its argument
static void cancel(app_subtask_status_t status, test_typed_analysis_future_f32_t reader) {
  app_subtask_t subtask = APP_SUBTASK_HANDLE(status);
  status = app_subtask_cancel(subtask);
  CHECK(APP_SUBTASK_STATE(status) != APP_SUBTASK_RETURNED);
  app_subtask_drop(subtask);
  if (APP_SUBTASK_STATE(status) == APP_SUBTASK_STARTED_CANCELLED) {
    // the callee never got its arguments
    test_typed_analysis_future_f32_drop_readable(reader);
  }
}

// an argument of a constructor
static accumulator_t start(const float *data, size_t count) {
  buffer_t buffer = new_buffer(64);
  SAMPLES(block_t) samples = publish_samples(buffer, data, count);
  accumulator_t result = test_typed_analysis_constructor_accumulator(SAMPLES(borrow)(samples));
  SAMPLES(drop)(samples);
  test_shm_exchange_memory_block_drop_own(buffer);
  return result;
}

// a function which doesn't belong to an interface, and a constructor
static void other_functions(void) {
  app_shm_writer_t w;
  buffer_t arguments = new_buffer(64), buffer = new_buffer(64);
  app_flat_list_string_t *list;
  app_flat_list_string_block_t words;
  OK(app_flat_list_string_create(&w, lend(arguments), &list));
  app_flat_string_t *word = app_flat_list_string_allocate(&w, list, 2);
  if (word != NULL) {
    app_flat_string_set(&w, &word[0], "function", 8);
    app_flat_string_set(&w, &word[1], "of the world", 12);
  }
  OK(app_flat_list_string_publish(&w, &words));
  app_returned_t returned;
  app_join(app_flat_list_string_borrow(words), lend(buffer), &returned);
  app_flat_string_block_t text;
  OK(app_flat_string_receive(lend(buffer), &returned, &text, NULL));
  app_shm_reader_t reader;
  const app_flat_string_t *string;
  OK(app_flat_string_read(app_flat_string_borrow(text), &reader, &string));
  printf("ok: %.*s\n", (int) string->len, app_flat_string_data(string));
  app_shm_close(&reader);
  app_flat_string_drop(text);
  app_flat_list_string_drop(words);

  static const float data[] = { 1, 2, 3 };
  accumulator_t started = start(data, 3);
  SAMPLES(block_t) samples = all_samples(started, buffer);
  CHECK(samples_count(samples) == 3);
  SAMPLES(drop)(samples);
  test_typed_analysis_accumulator_drop_own(started);
  test_shm_exchange_memory_block_drop_own(arguments);
  test_shm_exchange_memory_block_drop_own(buffer);
}

// a `map` has the same layout as a list of tuples
#define TABLES(name) app_flat_list_tuple2_string_test_typed_analysis_table_##name
#define SUMS(name) app_flat_list_tuple2_string_tuple2_array2_f32_string_##name

// a map, and lists with a fixed length
static void tables(void) {
  static const char *names[] = { "small", "large" };
  static const float first[] = { 1, 100 };
  app_shm_writer_t w;
  buffer_t arguments = new_buffer(1024), buffer = new_buffer(256);
  TABLES(t) *list;
  TABLES(block_t) block;
  OK(TABLES(create)(&w, lend(arguments), &list));
  app_flat_tuple2_string_test_typed_analysis_table_t *entry = TABLES(allocate)(&w, list, 2);
  for (int i = 0; entry != NULL && i < 2; ++i) {
    app_flat_test_typed_analysis_table_t *table = &entry[i].f1;
    app_flat_string_set(&w, &entry[i].f0, names[i], 5);
    for (int column = 0; column < 3; ++column) {
      table->rows.items[0].items[column] = first[i];
    }
    table->rows.items[1].items[0] = first[i];
    table->rows.items[1].items[1] = 0.5f;
    app_flat_string_set(&w, &table->labels.items[0], "a", 1);
    app_flat_string_set(&w, &table->labels.items[1], names[i], 5);
  }
  OK(TABLES(publish)(&w, &block));

  test_typed_analysis_returned_t returned;
  SUMS(block_t) result;
  test_typed_analysis_sums(TABLES(borrow)(block), lend(buffer), &returned);
  OK(SUMS(receive)(lend(buffer), &returned, &result, NULL));
  app_shm_reader_t reader;
  const SUMS(t) *sums;
  OK(SUMS(read)(SUMS(borrow)(result), &reader, &sums));
  printf("ok: sums ");
  for (uint32_t i = 0; i < sums->len; ++i) {
    const app_flat_tuple2_string_tuple2_array2_f32_string_t *sum = &SUMS(data)(sums)[i];
    printf("%s%.*s %g %g %.*s", i > 0 ? ", " : "", (int) sum->f0.len, app_flat_string_data(&sum->f0),
        (double) sum->f1.f0.items[0], (double) sum->f1.f0.items[1],
        (int) sum->f1.f1.len, app_flat_string_data(&sum->f1.f1));
  }
  puts("");
  app_shm_close(&reader);
  SUMS(drop)(result);
  TABLES(drop)(block);
  test_shm_exchange_memory_block_drop_own(arguments);
  test_shm_exchange_memory_block_drop_own(buffer);
}

// calls which have to wait in the callee, while it uses the memory
static void waiting(void) {
  static const float data[] = { 1, 2, 5, 1, 3 };
  const test_typed_analysis_checks_t rising = TEST_TYPED_ANALYSIS_CHECKS_RISING;
  const test_typed_analysis_checks_t falling = TEST_TYPED_ANALYSIS_CHECKS_FALLING;
  buffer_t storage = new_buffer(64), buffer = new_buffer(1024);
  SAMPLES(block_t) samples = publish_samples(storage, data, 5);
  test_typed_analysis_returned_t returned, unused;
  test_typed_analysis_future_f32_writer_t writer, other_writer;

  test_typed_analysis_future_f32_t reader = test_typed_analysis_future_f32_new(&writer);
  app_subtask_status_t status = test_typed_analysis_watch(SAMPLES(borrow)(samples), reader, rising | falling, lend(buffer), &returned);
  CHECK(APP_SUBTASK_STATE(status) != APP_SUBTASK_RETURNED);
  CHECK(write_limit(writer, 2.5f));
  wait_for_result(status);
  print_events("waited for", buffer, &returned);

  // give up, then all of the memory has to be available again
  reader = test_typed_analysis_future_f32_new(&writer);
  status = test_typed_analysis_watch(SAMPLES(borrow)(samples), reader, rising | falling, lend(buffer), &returned);
  CHECK(APP_SUBTASK_STATE(status) != APP_SUBTASK_RETURNED);
  cancel(status, reader);
  CHECK(!write_limit(writer, 2.5f));
  reader = test_typed_analysis_future_f32_new(&writer);
  status = test_typed_analysis_watch(SAMPLES(borrow)(samples), reader, falling, lend(buffer), &returned);
  CHECK(write_limit(writer, 9));
  wait_for_result(status);
  print_events("cancelled, then", buffer, &returned);

  // the callee doesn't start yet: give up one of the calls, and finish the other one
  test_typed_analysis_pause(true);
  buffer_t other_buffer = new_buffer(1024);
  test_typed_analysis_future_f32_t other_reader = test_typed_analysis_future_f32_new(&other_writer);
  reader = test_typed_analysis_future_f32_new(&writer);
  status = test_typed_analysis_watch(SAMPLES(borrow)(samples), reader, rising, lend(buffer), &returned);
  CHECK(APP_SUBTASK_STATE(status) != APP_SUBTASK_RETURNED);
  app_subtask_status_t other = test_typed_analysis_watch(SAMPLES(borrow)(samples), other_reader, rising | falling, lend(other_buffer), &unused);
  CHECK(APP_SUBTASK_STATE(other) != APP_SUBTASK_RETURNED);
  cancel(other, other_reader);
  CHECK(!write_limit(other_writer, 0));
  test_typed_analysis_pause(false);
  CHECK(write_limit(writer, 3));
  wait_for_result(status);
  print_events("delayed, then", buffer, &returned);
  CHECK(available(other_buffer));

  SAMPLES(drop)(samples);
  CHECK(available(storage) && available(buffer));
  test_shm_exchange_memory_block_drop_own(other_buffer);
  test_shm_exchange_memory_block_drop_own(buffer);
  test_shm_exchange_memory_block_drop_own(storage);
}

#define STREAM(name) test_typed_analysis_stream_own_memory_block_##name
#define FUTURE(name) test_typed_analysis_future_own_memory_block_##name

static app_flat_string_block_t new_text(const char *text) {
  buffer_t buffer = new_buffer(64);
  app_shm_writer_t w;
  app_flat_string_t *string;
  app_flat_string_block_t result;
  OK(app_flat_string_create(&w, lend(buffer), &string));
  app_flat_string_set(&w, string, text, strlen(text));
  OK(app_flat_string_publish(&w, &result));
  test_shm_exchange_memory_block_drop_own(buffer);
  return result;
}

// Prints the text after `prefix`, and drops the block
static void print_text(const char *prefix, app_flat_string_block_t block) {
  app_shm_reader_t reader;
  const app_flat_string_t *string;
  OK(app_flat_string_read(app_flat_string_borrow(block), &reader, &string));
  printf("%s%.*s\n", prefix, (int) string->len, app_flat_string_data(string));
  app_shm_close(&reader);
  app_flat_string_drop(block);
}

// Wait until the callee got the block
static void sent(uintptr_t writer, app_waitable_status_t status) {
  if (status == APP_WAITABLE_STATUS_BLOCKED) {
    status = wait_for(writer);
  }
  // `dropped` is possible together with a transferred element
  CHECK(APP_WAITABLE_COUNT(status) == 1 || APP_WAITABLE_STATE(status) == APP_WAITABLE_COMPLETED);
}

// streams and futures inside of other types, each of their elements is a block
static void nested(void) {
  static const char *const words[] = { "a stream", "and a future" };
  buffer_t buffer = new_buffer(64);
  test_typed_analysis_returned_t returned;
  app_flat_string_block_t text;
  test_typed_analysis_tuple2_stream_own_memory_block_option_future_own_memory_block_t parts;
  STREAM(writer_t) writer;
  FUTURE(writer_t) last;
  parts.f0 = STREAM(new)(&writer);
  parts.f1.is_some = true;
  parts.f1.val = FUTURE(new)(&last);
  app_subtask_status_t status = test_typed_analysis_gather(parts, lend(buffer), &returned);
  for (int i = 0; i < 2; ++i) {
    test_typed_analysis_own_memory_block_t block = app_flat_string_into_memory_block(new_text(words[i]));
    sent(writer, STREAM(write)(writer, &block, 1));
  }
  STREAM(drop_writable)(writer);
  test_typed_analysis_own_memory_block_t block = app_flat_string_into_memory_block(new_text("in a tuple"));
  sent(last, FUTURE(write)(last, &block));
  FUTURE(drop_writable)(last);
  wait_for_result(status);
  OK(app_flat_string_receive(lend(buffer), &returned, &text, NULL));
  print_text("ok: ", text);

  // without the optional future
  parts.f0 = STREAM(new)(&writer);
  parts.f1.is_some = false;
  STREAM(drop_writable)(writer);
  wait_for_result(test_typed_analysis_gather(parts, lend(buffer), &returned));
  OK(app_flat_string_receive(lend(buffer), &returned, &text, NULL));
  app_shm_reader_t reader;
  const app_flat_string_t *string;
  OK(app_flat_string_read(app_flat_string_borrow(text), &reader, &string));
  CHECK(string->len == 0);
  app_shm_close(&reader);
  app_flat_string_drop(text);

  // the callee writes the value after it returned
  test_typed_analysis_tuple2_u32_future_own_memory_block_t later;
  text = new_text("later");
  wait_for_result(test_typed_analysis_delayed(app_flat_string_borrow(text), &later));
  app_flat_string_drop(text);
  app_waitable_status_t read = FUTURE(read)(later.f1, &block);
  if (read == APP_WAITABLE_STATUS_BLOCKED) {
    read = wait_for(later.f1);
  }
  CHECK(APP_WAITABLE_STATE(read) == APP_WAITABLE_COMPLETED);
  FUTURE(drop_readable)(later.f1);
  char prefix[32];
  snprintf(prefix, sizeof(prefix), "ok: %u bytes ", (unsigned) later.f0);
  print_text(prefix, app_flat_string_from_memory_block(block));
  // not interested
  text = new_text("ignored");
  wait_for_result(test_typed_analysis_delayed(app_flat_string_borrow(text), &later));
  app_flat_string_drop(text);
  FUTURE(drop_readable)(later.f1);
  test_shm_exchange_memory_block_drop_own(buffer);
}

int main(void) {
  static const float low[] = { 1, 2, 3 }, high[] = { 10, 20 }, higher[] = { 30 };
  app_shm_writer_t w;
  app_shm_reader_t reader;

  buffer_t arguments = new_buffer(4096);
  READINGS(t) *list;
  READINGS(block_t) readings;
  OK(READINGS(create)(&w, lend(arguments), &list));
  reading_t *r = READINGS(allocate)(&w, list, 3);
  if (r != NULL) {
    fill(&w, &r[0], 1, "low", low, 3, NULL);
    fill(&w, &r[1], 2, "high", high, 2, "suspicious");
    fill(&w, &r[2], 3, "higher", higher, 1, NULL);
  }
  // reports all errors while writing
  OK(READINGS(publish)(&w, &readings));

  CHECK(test_typed_analysis_version() == 1);
  CHECK(test_typed_analysis_count(READINGS(borrow)(readings)) == 3);
  puts("ok: the callee sees 3 readings");

  buffer_t buffer = new_buffer(1024);
  SUMMARY(block_t) summary_block = summarize(readings, 5, buffer);
  {
    static const char *expected[] = { "2: high = 15 (suspicious)", "3: higher = 30 (-)" };
    const SUMMARY(t) *summary;
    OK(SUMMARY(read)(SUMMARY(borrow)(summary_block), &reader, &summary));
    CHECK(!summary->is_err && summary->val.ok.len == 2);
    const app_flat_string_t *lines = app_flat_list_string_data(&summary->val.ok);
    for (int i = 0; i < 2; ++i) {
      CHECK(lines[i].len == strlen(expected[i]));
      CHECK(memcmp(app_flat_string_data(&lines[i]), expected[i], lines[i].len) == 0);
    }
    // strings aren't terminated by a zero
    printf("ok: summary [\"%.*s\", \"%.*s\"]\n", (int) lines[0].len, app_flat_string_data(&lines[0]),
           (int) lines[1].len, app_flat_string_data(&lines[1]));
    app_shm_close(&reader);
  }

  // the result leases the buffer, it can be written again once the result is gone
  CHECK(busy(buffer));
  test_shm_exchange_borrow_memory_block_t lease = { summary_block.__handle };
  CHECK(write_attach(lease) == APP_SHM_HOST_ERROR(TEST_SHM_EXCHANGE_ERROR_READ_ONLY));
  SUMMARY(block_t) copy = SUMMARY(clone)(SUMMARY(borrow)(summary_block));
  SUMMARY(drop)(summary_block);
  CHECK(busy(buffer));
  SUMMARY(drop)(copy);
  CHECK(available(buffer));
  summary_block = summarize(readings, 25, buffer);
  CHECK(summary_count(summary_block) == 1);
  SUMMARY(drop)(summary_block);
  puts("ok: buffer locked by the result, and reused afterwards");

  // an error of the interface travels inside of the block
  {
    buffer_t empty_buffer = new_buffer(256);
    READINGS(block_t) empty;
    OK(READINGS(create)(&w, lend(empty_buffer), &list));
    r = READINGS(allocate)(&w, list, 1);
    if (r != NULL) {
      fill(&w, r, 4, "empty", NULL, 0, NULL);
    }
    OK(READINGS(publish)(&w, &empty));
    summary_block = summarize(empty, 0, buffer);
    const SUMMARY(t) *failed;
    OK(SUMMARY(read)(SUMMARY(borrow)(summary_block), &reader, &failed));
    CHECK(failed->is_err && failed->val.err.len == 5);
    CHECK(memcmp(app_flat_string_data(&failed->val.err), "empty", 5) == 0);
    app_shm_close(&reader);
    SUMMARY(drop)(summary_block);
    READINGS(drop)(empty);
    test_shm_exchange_memory_block_drop_own(empty_buffer);
  }
  puts("ok: result::err");

  // too small buffers: the callee uses a larger one of its own ...
  buffer_t small = new_buffer(16);
  summary_block = summarize(readings, 0, small);
  CHECK(summary_count(summary_block) == 3);
  CHECK(available(small)); // not used
  SUMMARY(drop)(summary_block);
  puts("ok: result doesn't fit, returned in a different block");
  // ... or tells the size
  test_typed_analysis_returned_t returned;
  SAMPLES(block_t) ramp_block;
  uint32_t required = 0;
  ramp(20000, 0.5f, small, &returned);
  CHECK(SAMPLES(receive)(lend(small), &returned, &ramp_block, &required) == APP_SHM_OVERFLOW);
  {
    static const float zeros[9] = { 0 };
    SAMPLES(t) *too_large;
    SAMPLES(block_t) unused;
    OK(SAMPLES(create)(&w, lend(small), &too_large));
    CHECK(!SAMPLES(copy)(&w, too_large, zeros, 9));
    CHECK(SAMPLES(publish)(&w, &unused) == APP_SHM_TOO_SMALL);
  }
  printf("ok: overflow, %u bytes needed\n", (unsigned) required);

  // large enough to get attached instead of copied, async
  buffer_t large = new_buffer(required);
  ramp(20000, 0.5f, large, &returned);
  OK(SAMPLES(receive)(lend(large), &returned, &ramp_block, NULL));
  {
    const SAMPLES(t) *samples;
    OK(SAMPLES(read)(SAMPLES(borrow)(ramp_block), &reader, &samples));
    CHECK(samples->len == 20000 && SAMPLES(data)(samples)[19999] == 9999.5f);
    app_shm_close(&reader);
  }
  puts("ok: async function returned 20000 samples");

  tables();
  other_functions();

  waiting();
  nested();

  // methods, and passing a result on as an argument without touching it
  accumulator_t accumulator = start(NULL, 0);
  SAMPLES(block_t) block = latest_samples(accumulator, small);
  CHECK(samples_count(block) == 0);
  SAMPLES(drop)(block);
  add(accumulator, ramp_block);
  add(accumulator, ramp_block);
  buffer_t total = new_buffer(200000);
  block = all_samples(accumulator, total);
  CHECK(samples_count(block) == 40000);
  SAMPLES(drop)(block);
  puts("ok: result forwarded to a method");

  // the callee kept its argument: it returns the same storage, which is still locked
  {
    static const float data[] = { 1, 2 };
    buffer_t own = new_buffer(64);
    buffer_t unused = new_buffer(16);
    SAMPLES(block_t) argument = publish_samples(own, data, 2);
    add(accumulator, argument);
    SAMPLES(drop)(argument);
    CHECK(busy(own));
    SAMPLES(block_t) latest = latest_samples(accumulator, unused);
    const SAMPLES(t) *samples;
    OK(SAMPLES(read)(SAMPLES(borrow)(latest), &reader, &samples));
    CHECK(samples->len == 2 && memcmp(SAMPLES(data)(samples), data, sizeof(data)) == 0);
    app_shm_close(&reader);
    test_typed_analysis_accumulator_drop_own(accumulator);
    CHECK(busy(own));
    SAMPLES(drop)(latest);
    CHECK(available(own));
    test_shm_exchange_memory_block_drop_own(unused);
    test_shm_exchange_memory_block_drop_own(own);
  }
  puts("ok: argument kept and returned without a copy, free after the last lease");

  // caller and callee also agree on a less aligned part of a block
  accumulator = start(NULL, 0);
  {
    static const float ones[9] = { 1, 1, 1, 1, 1, 1, 1, 1, 1 };
    buffer_t whole = new_buffer(8192), part;
    test_shm_exchange_error_t error;
    test_shm_exchange_block_layout_t layout;
    CHECK(test_shm_exchange_method_memory_block_create_partition(lend(whole), 4, 1000, TEST_SHM_EXCHANGE_ATTACH_OPTIONS_WRITE, &part, &error));
    test_shm_exchange_method_memory_block_layout(lend(part), &layout);
    CHECK(layout.alignment == 4);
    block = publish_samples(part, ones, 9);
    add(accumulator, block);
    CHECK(samples_count(block) == 9);
    SAMPLES(drop)(block);
    test_typed_analysis_accumulator_drop_own(accumulator);
    test_shm_exchange_memory_block_drop_own(part);
    test_shm_exchange_memory_block_drop_own(whole);
  }
  puts("ok: partition with an alignment of 4");

  // the host reuses storage after detach, so memory doesn't grow with the number of calls
  accumulator = start(NULL, 0);
  add(accumulator, ramp_block);
  add(accumulator, ramp_block);
  size_t pages = memory_pages();
  for (int i = 0; i < 1000; ++i) {
    block = all_samples(accumulator, total);
    CHECK(samples_count(block) == 40000);
    SAMPLES(drop)(block);
  }
  CHECK(memory_pages() == pages);
  puts("ok: 1000 calls without growing memory");

  test_typed_analysis_accumulator_drop_own(accumulator);
  SAMPLES(drop)(ramp_block);
  READINGS(drop)(readings);
  test_shm_exchange_memory_block_drop_own(total);
  test_shm_exchange_memory_block_drop_own(large);
  test_shm_exchange_memory_block_drop_own(small);
  test_shm_exchange_memory_block_drop_own(buffer);
  test_shm_exchange_memory_block_drop_own(arguments);
  puts("typed example passed");
  return 0;
}
