// Two subscribers reading the same memory. This prints the same lines as ../main in Rust, which
// also shows how to publish.
#include "consumer.h"
#include <stdio.h>
#include <stdlib.h>

// shorter names for the flat types
#define SAMPLES(name) consumer_flat_list_test_topic_sensor_sample_##name
#define STREAM(name) test_topic_sensor_stream_own_memory_block_##name
typedef consumer_flat_test_topic_sensor_sample_t sample_t;

// `assert` depends on NDEBUG
#define CHECK(condition)                                                                           \
  do {                                                                                             \
    if (!(condition)) {                                                                            \
      fprintf(stderr, "consumer.c:%d: failed: %s\n", __LINE__, #condition);                        \
      exit(1);                                                                                     \
    }                                                                                              \
  } while (0)

static void print(SAMPLES(block_t) block) {
  consumer_shm_reader_t reader;
  const SAMPLES(t) *samples;
  CHECK(SAMPLES(read)(SAMPLES(borrow)(block), &reader, &samples) == CONSUMER_SHM_OK);
  for (uint32_t i = 0; i < samples->len; ++i) {
    const sample_t *sample = &SAMPLES(data)(samples)[i];
    const float *values = consumer_flat_list_f32_data(&sample->values);
    printf("%s%.*s [", i == 0 ? "" : ", ", (int) sample->channel.len, consumer_flat_string_data(&sample->channel));
    for (uint32_t j = 0; j < sample->values.len; ++j) {
      printf("%s%.1f", j == 0 ? "" : ", ", (double) values[j]);
    }
    printf("] ");
    if (sample->note.is_some) {
      printf("%.*s", (int) sample->note.val.len, consumer_flat_string_data(&sample->note.val));
    }
  }
  printf("\n");
  consumer_shm_close(&reader);
}

typedef struct {
  STREAM(t) stream;
  test_topic_sensor_own_memory_block_t next;
  unsigned count;
  bool ended, show;
} subscriber_t;

static void received(subscriber_t *s, consumer_waitable_status_t status);

// Wait for the next element, or handle the ones which are already there
static void start_reading(subscriber_t *s) {
  consumer_waitable_status_t status = STREAM(read)(s->stream, &s->next, 1);
  if (status != CONSUMER_WAITABLE_STATUS_BLOCKED) {
    received(s, status);
  }
}

static void received(subscriber_t *s, consumer_waitable_status_t status) {
  if (CONSUMER_WAITABLE_COUNT(status) == 1) {
    SAMPLES(block_t) block = SAMPLES(from_memory_block)(s->next);
    if (s->show) {
      print(block);
    }
    // the publisher can use this memory again
    SAMPLES(drop)(block);
    ++s->count;
  }
  if (CONSUMER_WAITABLE_STATE(status) == CONSUMER_WAITABLE_DROPPED) {
    s->ended = true;
  } else {
    start_reading(s);
  }
}

int main(void) {
  // each call subscribes
  subscriber_t subscribers[2] = { { .show = true }, { .show = false } };
  consumer_waitable_set_t set = consumer_waitable_set_new();
  for (int i = 0; i < 2; ++i) {
    subscribers[i].stream = test_topic_sensor_samples(1);
    start_reading(&subscribers[i]);
    consumer_waitable_join(subscribers[i].stream, set);
  }
  consumer_subtask_status_t status = test_topic_sensor_run(3);
  bool running = CONSUMER_SUBTASK_STATE(status) != CONSUMER_SUBTASK_RETURNED;
  consumer_subtask_t run = CONSUMER_SUBTASK_HANDLE(status);
  if (running) {
    consumer_waitable_join(run, set);
  }
  while (running || !subscribers[0].ended || !subscribers[1].ended) {
    consumer_event_t event;
    consumer_waitable_set_wait(set, &event);
    if (running && event.waitable == run) {
      if (CONSUMER_SUBTASK_STATE(event.code) == CONSUMER_SUBTASK_RETURNED) {
        consumer_waitable_join(run, 0);
        consumer_subtask_drop(run);
        running = false;
      }
      continue;
    }
    for (int i = 0; i < 2; ++i) {
      if (event.waitable == subscribers[i].stream) {
        received(&subscribers[i], event.code);
      }
    }
  }
  for (int i = 0; i < 2; ++i) {
    consumer_waitable_join(subscribers[i].stream, 0);
    STREAM(drop_readable)(subscribers[i].stream);
    CHECK(subscribers[i].count == 3);
  }
  consumer_waitable_set_drop(set);
  puts("ok: both subscribers got the same data");
  return 0;
}
