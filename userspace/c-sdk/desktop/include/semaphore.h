#pragma once
#include <pthread.h>
#include <errno.h>
#include <limits.h>

/* Process-local counting semaphores for the foot worker pool. */
typedef struct { pthread_mutex_t lock; pthread_cond_t ready; unsigned count; } sem_t;
static inline int sem_init(sem_t *s, int shared, unsigned count) {
    if (shared) { errno = ENOSYS; return -1; }
    int rc = pthread_mutex_init(&s->lock, NULL);
    if (!rc) {
        rc = pthread_cond_init(&s->ready, NULL);
        if (rc) pthread_mutex_destroy(&s->lock);
    }
    if (rc) { errno = rc; return -1; }
    s->count = count;
    return 0;
}
static inline int sem_wait(sem_t *s) {
    int rc = pthread_mutex_lock(&s->lock);
    if (rc) { errno = rc; return -1; }
    while (!s->count && !rc) rc = pthread_cond_wait(&s->ready, &s->lock);
    if (!rc) --s->count;
    pthread_mutex_unlock(&s->lock);
    if (rc) { errno = rc; return -1; }
    return 0;
}
static inline int sem_post(sem_t *s) {
    int rc = pthread_mutex_lock(&s->lock);
    if (rc) { errno = rc; return -1; }
    if (s->count == UINT_MAX) rc = EOVERFLOW;
    else { ++s->count; rc = pthread_cond_signal(&s->ready); }
    pthread_mutex_unlock(&s->lock);
    if (rc) { errno = rc; return -1; }
    return 0;
}
static inline int sem_destroy(sem_t *s) {
    int rc = pthread_cond_destroy(&s->ready);
    if (!rc) rc = pthread_mutex_destroy(&s->lock);
    if (rc) { errno = rc; return -1; }
    return 0;
}
