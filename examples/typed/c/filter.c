// Reads its arguments and creates its results in shared memory, the same as ../filter in Rust
#include "filter.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

// shorter names for the flat types
#define READINGS(name) filter_flat_list_test_typed_analysis_reading_##name
#define SUMMARY(name) filter_flat_result_list_string_string_##name
#define SAMPLES(name) filter_flat_list_f32_##name
typedef filter_flat_test_typed_analysis_reading_t reading_t;
typedef test_shm_exchange_borrow_memory_block_t buffer_t;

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
  const reading_t *empty = NULL;
  for (uint32_t i = 0; i < context.count && empty == NULL; ++i) {
    if (context.readings[i].samples.len == 0) {
      empty = &context.readings[i];
    }
  }
  if (empty != NULL) {
    check(SUMMARY(fill)(result_buffer, fill_error, (void *) empty, ret));
  } else {
    check(SUMMARY(fill)(result_buffer, fill_summary, &context, ret));
  }
  filter_shm_close(&reader);
  READINGS(drop_borrow)(argument);
  test_shm_exchange_memory_block_drop_borrow(result_buffer);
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
  test_shm_exchange_method_memory_block_layout(result_buffer, &layout);
  // the size is known: this function insists on the buffer of the caller
  uint32_t required = 8 + 4 * count;
  if (layout.size < required) {
    ret.tag = TEST_SHM_EXCHANGE_RETURNED_OVERFLOW;
    ret.val.overflow = required;
  } else {
    struct ramp_context context = { count, step };
    check(SAMPLES(fill)(result_buffer, fill_ramp, &context, &ret));
  }
  test_shm_exchange_memory_block_drop_borrow(result_buffer);
  exports_test_typed_analysis_ramp_return(ret);
  return FILTER_CALLBACK_CODE_EXIT;
}

filter_callback_code_t exports_test_typed_analysis_ramp_callback(filter_event_t *event) {
  (void) event;
  return FILTER_CALLBACK_CODE_EXIT;
}

struct exports_test_typed_analysis_accumulator_t {
  float *all;
  size_t len;
  bool has_latest;
  SAMPLES(block_t) latest;
};

exports_test_typed_analysis_own_accumulator_t exports_test_typed_analysis_constructor_accumulator(void) {
  exports_test_typed_analysis_accumulator_t *self =
      (exports_test_typed_analysis_accumulator_t *) calloc(1, sizeof(*self));
  if (self == NULL) {
    abort();
  }
  return exports_test_typed_analysis_accumulator_new(self);
}

void exports_test_typed_analysis_accumulator_destructor(exports_test_typed_analysis_accumulator_t *self) {
  if (self->has_latest) {
    SAMPLES(drop)(self->latest);
  }
  free(self->all);
  free(self);
}

void exports_test_typed_analysis_method_accumulator_add(exports_test_typed_analysis_accumulator_t *self, SAMPLES(borrow_t) argument) {
  // keeps the storage of the caller leased, there is no copy of the contents
  if (self->has_latest) {
    SAMPLES(drop)(self->latest);
  }
  self->latest = SAMPLES(clone)(argument);
  self->has_latest = true;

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
  SAMPLES(drop_borrow)(argument);
}

static bool fill_all(filter_shm_writer_t *w, SAMPLES(t) *list, void *context) {
  const exports_test_typed_analysis_accumulator_t *self =
      (const exports_test_typed_analysis_accumulator_t *) context;
  return SAMPLES(copy)(w, list, self->all, self->len);
}

void exports_test_typed_analysis_method_accumulator_samples(exports_test_typed_analysis_accumulator_t *self, buffer_t result_buffer, exports_test_typed_analysis_returned_t *ret) {
  check(SAMPLES(fill)(result_buffer, fill_all, self, ret));
  test_shm_exchange_memory_block_drop_borrow(result_buffer);
}

static bool fill_empty(filter_shm_writer_t *w, SAMPLES(t) *list, void *context) {
  (void) w, (void) list, (void) context;
  return true; // new values are empty
}

void exports_test_typed_analysis_method_accumulator_latest(exports_test_typed_analysis_accumulator_t *self, buffer_t result_buffer, exports_test_typed_analysis_returned_t *ret) {
  if (self->has_latest) {
    // ignores the buffer of the caller
    SAMPLES(forward)(SAMPLES(clone)(SAMPLES(borrow)(self->latest)), ret);
  } else {
    check(SAMPLES(fill)(result_buffer, fill_empty, NULL, ret));
  }
  test_shm_exchange_memory_block_drop_borrow(result_buffer);
}
