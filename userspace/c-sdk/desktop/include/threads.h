/* C11 thread operations used by fcft and foot, backed by SaeOS pthreads. */
#pragma once
#include <pthread.h>
#include <stdint.h>
#include <stdlib.h>

typedef pthread_mutex_t mtx_t;
typedef pthread_cond_t cnd_t;
typedef pthread_t thrd_t;
typedef int (*thrd_start_t)(void *);
enum { mtx_plain = 0, thrd_success = 0, thrd_error, thrd_nomem, thrd_timedout, thrd_busy };

static inline int mtx_init(mtx_t *mutex, int type) {
    if (type != mtx_plain) return thrd_error;
    return pthread_mutex_init(mutex, NULL) ? thrd_error : thrd_success;
}
#define mtx_lock pthread_mutex_lock
#define mtx_unlock pthread_mutex_unlock
#define mtx_destroy pthread_mutex_destroy
#define cnd_init(c) pthread_cond_init(c, NULL)
#define cnd_wait pthread_cond_wait
#define cnd_destroy pthread_cond_destroy
#define cnd_broadcast pthread_cond_broadcast

struct saeos_thread_start { thrd_start_t fn; void *arg; };
static inline void *saeos_thread_entry(void *data) {
    struct saeos_thread_start start = *(struct saeos_thread_start *)data;
    free(data);
    return (void *)(intptr_t)start.fn(start.arg);
}
static inline int thrd_create(thrd_t *thread, thrd_start_t fn, void *arg) {
    struct saeos_thread_start *start = malloc(sizeof(*start));
    if (!start) return thrd_nomem;
    *start = (struct saeos_thread_start){fn, arg};
    if (pthread_create(thread, NULL, saeos_thread_entry, start)) {
        free(start);
        return thrd_error;
    }
    return thrd_success;
}
static inline int thrd_join(thrd_t thread, int *result) {
    void *value;
    if (pthread_join(thread, &value)) return thrd_error;
    if (result) *result = (int)(intptr_t)value;
    return thrd_success;
}
