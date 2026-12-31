// Offers a topic to other components, the same as ../sensor in Rust. C has no coroutines, so the
// asynchronous functions are state machines.
#include "producer_c.h"
#include <stdio.h>
#include <stdlib.h>

// shorter names for the flat types
#define SAMPLES(name) producer_c_flat_list_test_topic_sensor_sample_##name
#define STREAM(name) exports_test_topic_sensor_stream_own_memory_block_##name
typedef producer_c_flat_test_topic_sensor_sample_t sample_t;

// `assert` depends on NDEBUG
#define CHECK(condition)                                                                           \
  do {                                                                                             \
    if (!(condition)) {                                                                            \
      fprintf(stderr, "sensor.c:%d: failed: %s\n", __LINE__, #condition);                          \
      abort();                                                                                     \
    }                                                                                              \
  } while (0)

// The tasks share the ownership, as they use it while they wait
typedef struct {
  SAMPLES(topic_t) topic;
  unsigned references;
} shared_topic_t;

// `run` ends it, the next call creates a new one
static shared_topic_t *current = NULL;

static shared_topic_t *acquire_topic(void) {
  if (current == NULL) {
    current = (shared_topic_t *) malloc(sizeof(*current));
    CHECK(current != NULL);
    // four buffers: this waits if the subscribers keep more than three messages
    current->topic = SAMPLES(topic_new)(4, 1024);
    current->references = 1;
  }
  ++current->references;
  return current;
}

static void release_topic(shared_topic_t *shared) {
  if (--shared->references == 0) {
    SAMPLES(topic_drop)(shared->topic);
    free(shared);
  }
}

exports_test_topic_sensor_stream_own_memory_block_t exports_test_topic_sensor_samples(uint32_t queue) {
  shared_topic_t *shared = acquire_topic();
  exports_test_topic_sensor_stream_own_memory_block_t result = SAMPLES(topic_subscribe)(shared->topic, queue);
  release_topic(shared);
  return result;
}

// Both functions are a sequence of asynchronous calls
typedef struct {
  shared_topic_t *shared;
  producer_c_waitable_set_t set;
  // the call this waits for, or 0
  producer_c_subtask_t subtask;
  enum { WAIT, ALLOCATE, SEND, READ } step;
  // arguments of the calls, valid until they return
  test_shm_exchange_own_memory_block_t block;
  test_shm_pub_sub_result_void_error_t result;
  // `merge` only
  exports_test_topic_sensor_stream_own_memory_block_t stream;
  // `run`: number of values to publish, and published so far
  uint32_t count, done;
} task_t;

#ifdef __wasm_libcall_thread_context__
static _Thread_local task_t *current_task = NULL;
static void set_task(task_t *task) { current_task = task; }
static task_t *get_task(void) { return current_task; }
#else
static void set_task(task_t *task) { producer_c_context_set_0(task); }
static task_t *get_task(void) { return (task_t *) producer_c_context_get_0(); }
#endif

static task_t *new_task(void) {
  task_t *task = (task_t *) calloc(1, sizeof(*task));
  CHECK(task != NULL);
  task->set = producer_c_waitable_set_new();
  task->shared = acquire_topic();
  set_task(task);
  return task;
}

static void free_task(task_t *task) {
  set_task(NULL);
  producer_c_waitable_set_drop(task->set);
  release_topic(task->shared);
  free(task);
}

// Did the call already return? Otherwise there will be an event
static bool returned(task_t *task, producer_c_subtask_status_t status) {
  if (PRODUCER_C_SUBTASK_STATE(status) == PRODUCER_C_SUBTASK_RETURNED) {
    return true;
  }
  task->subtask = PRODUCER_C_SUBTASK_HANDLE(status);
  producer_c_waitable_join(task->subtask, task->set);
  return false;
}

// Is this the event the task waits for? A request to cancel it is ignored, this is allowed
static bool finished(task_t *task, const producer_c_event_t *event) {
  if (event->event != PRODUCER_C_EVENT_SUBTASK || event->waitable != task->subtask ||
      PRODUCER_C_SUBTASK_STATE(event->code) != PRODUCER_C_SUBTASK_RETURNED) {
    return false;
  }
  producer_c_waitable_join(task->subtask, 0);
  producer_c_subtask_drop(task->subtask);
  task->subtask = 0;
  return true;
}

static void write_samples(task_t *task) {
  producer_c_shm_writer_t writer;
  SAMPLES(t) *samples;
  SAMPLES(block_t) block;
  CHECK(SAMPLES(create)(&writer, test_shm_exchange_borrow_memory_block(task->block), &samples) == PRODUCER_C_SHM_OK);
  sample_t *sample = SAMPLES(allocate)(&writer, samples, 2);
  for (int channel = 0; sample != NULL && channel < 2; ++channel, ++sample) {
    producer_c_flat_string_set(&writer, &sample->channel, channel == 0 ? "left" : "right", channel == 0 ? 4 : 5);
    float *values = producer_c_flat_list_f32_allocate(&writer, &sample->values, 3);
    for (uint32_t j = 0; values != NULL && j < 3; ++j) {
      values[j] = (float) (task->done * 3 + j) * (channel == 0 ? 1.0f : -0.5f);
    }
    if (task->done == 0) {
      sample->note.is_some = true;
      producer_c_flat_string_set(&writer, &sample->note.val, "first", 5);
    }
  }
  // this reports all errors since `create`
  CHECK(SAMPLES(publish)(&writer, &block) == PRODUCER_C_SHM_OK);
  // the block keeps the memory
  test_shm_exchange_memory_block_drop_own(task->block);
  task->block.__handle = block.__handle;
}

// Start the call of the current step
static producer_c_subtask_status_t start_call(task_t *task) {
  switch (task->step) {
    case WAIT:
      return wasi_clocks_monotonic_clock_wait_for(20000000);
    case ALLOCATE:
      return SAMPLES(topic_allocate)(task->shared->topic, &task->block);
    default:
      return SAMPLES(topic_send)(task->shared->topic, SAMPLES(from_memory_block)(task->block), &task->result);
  }
}

// `ready`: the call of the current step returned
static producer_c_callback_code_t continue_run(task_t *task, bool ready) {
  while (task->done < task->count) {
    if (!ready && !returned(task, start_call(task))) {
      return PRODUCER_C_CALLBACK_CODE_WAIT(task->set);
    }
    ready = false;
    switch (task->step) {
      case WAIT:
        task->step = ALLOCATE;
        break;
      case ALLOCATE:
        write_samples(task);
        task->step = SEND;
        break;
      default:
        CHECK(SAMPLES(topic_sent)(&task->result) == PRODUCER_C_SHM_OK);
        ++task->done;
        task->step = WAIT;
        break;
    }
  }
  // ends all streams
  if (current != NULL) {
    release_topic(current);
    current = NULL;
  }
  free_task(task);
  exports_test_topic_sensor_run_return();
  return PRODUCER_C_CALLBACK_CODE_EXIT;
}

producer_c_callback_code_t exports_test_topic_sensor_run(uint32_t count) {
  task_t *task = new_task();
  task->step = WAIT;
  task->count = count;
  return continue_run(task, false);
}

producer_c_callback_code_t exports_test_topic_sensor_run_callback(producer_c_event_t *event) {
  task_t *task = get_task();
  if (!finished(task, event)) {
    return PRODUCER_C_CALLBACK_CODE_WAIT(task->set);
  }
  return continue_run(task, true);
}

static bool is_valid(SAMPLES(block_t) block) {
  producer_c_shm_reader_t reader;
  const SAMPLES(t) *samples;
  if (SAMPLES(read)(SAMPLES(borrow)(block), &reader, &samples) != PRODUCER_C_SHM_OK) {
    return false;
  }
  producer_c_shm_close(&reader);
  return true;
}

// `status` is the result of reading the stream, BLOCKED if there is none yet
static producer_c_callback_code_t continue_merge(task_t *task, producer_c_waitable_status_t status) {
  while (true) {
    if (task->step == SEND) {
      CHECK(SAMPLES(topic_sent)(&task->result) == PRODUCER_C_SHM_OK);
      ++task->done;
      task->step = READ;
    }
    if (status == PRODUCER_C_WAITABLE_STATUS_BLOCKED) {
      status = STREAM(read)(task->stream, &task->block, 1);
      if (status == PRODUCER_C_WAITABLE_STATUS_BLOCKED) {
        producer_c_waitable_join(task->stream, task->set);
        return PRODUCER_C_CALLBACK_CODE_WAIT(task->set);
      }
    }
    if (PRODUCER_C_WAITABLE_COUNT(status) == 0) {
      break;
    }
    // if the stream has ended as well, the next read reports this again
    status = PRODUCER_C_WAITABLE_STATUS_BLOCKED;
    SAMPLES(block_t) block = SAMPLES(from_memory_block)(task->block);
    // the subscribers would refuse invalid data, but there is no need to bother them
    if (!is_valid(block)) {
      SAMPLES(drop)(block);
      continue;
    }
    task->step = SEND;
    if (!returned(task, start_call(task))) {
      return PRODUCER_C_CALLBACK_CODE_WAIT(task->set);
    }
  }
  uint32_t count = task->done;
  STREAM(drop_readable)(task->stream);
  free_task(task);
  exports_test_topic_sensor_merge_return(count);
  return PRODUCER_C_CALLBACK_CODE_EXIT;
}

producer_c_callback_code_t exports_test_topic_sensor_merge(exports_test_topic_sensor_stream_own_memory_block_t more) {
  task_t *task = new_task();
  task->step = READ;
  task->stream = more;
  return continue_merge(task, PRODUCER_C_WAITABLE_STATUS_BLOCKED);
}

producer_c_callback_code_t exports_test_topic_sensor_merge_callback(producer_c_event_t *event) {
  task_t *task = get_task();
  if (task->step == READ && event->event == PRODUCER_C_EVENT_STREAM_READ) {
    producer_c_waitable_join(task->stream, 0);
    return continue_merge(task, event->code);
  }
  if (task->step == SEND && finished(task, event)) {
    return continue_merge(task, PRODUCER_C_WAITABLE_STATUS_BLOCKED);
  }
  return PRODUCER_C_CALLBACK_CODE_WAIT(task->set);
}
