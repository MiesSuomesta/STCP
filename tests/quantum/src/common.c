#define _POSIX_C_SOURCE 200809L
#include "common.h"

#include <arpa/inet.h>
#include <errno.h>
#include <stdarg.h>
#include <stdlib.h>
#include <stdio.h>
#include <pthread.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

static struct timespec log_epoch;
static int log_epoch_set;
static pthread_mutex_t log_mutex = PTHREAD_MUTEX_INITIALIZER;
static _Thread_local unsigned int current_worker_id;

void stcp_set_worker_id(unsigned int worker_id)
{
    current_worker_id = worker_id;
}

void stcp_logf(const char *role, const char *transport,
               const char *format, ...)
{
    struct timespec now;
    struct timespec wall;
    struct tm local;
    char date_time[40];
    double elapsed;
    va_list args;

    pthread_mutex_lock(&log_mutex);
    if (clock_gettime(CLOCK_MONOTONIC, &now) != 0) {
        now.tv_sec = 0;
        now.tv_nsec = 0;
    }
    if (clock_gettime(CLOCK_REALTIME, &wall) == 0 &&
        localtime_r(&wall.tv_sec, &local) != NULL &&
        strftime(date_time, sizeof(date_time), "%Y-%m-%d %H:%M:%S", &local) > 0) {
        size_t used = strlen(date_time);
        (void)snprintf(date_time + used, sizeof(date_time) - used,
                       ".%03ld", wall.tv_nsec / 1000000L);
    } else {
        (void)snprintf(date_time, sizeof(date_time), "date-unavailable");
    }
    if (!log_epoch_set) {
        log_epoch = now;
        log_epoch_set = 1;
    }
    elapsed = (double)(now.tv_sec - log_epoch.tv_sec) +
              (double)(now.tv_nsec - log_epoch.tv_nsec) / 1000000000.0;

    fprintf(stdout, "[%s] [+%9.3fs] [worker=%u] %-6s %-3s ",
            date_time, elapsed, current_worker_id, role, transport);
    va_start(args, format);
    vfprintf(stdout, format, args);
    va_end(args);
    fputc('\n', stdout);
    fflush(stdout);
    pthread_mutex_unlock(&log_mutex);
}

int stcp_make_socket(int type)
{
    return socket(AF_STCP, type, STCP_PROTOCOL);
}

int stcp_make_address(struct sockaddr_in *address,
                      const char *host, unsigned short port)
{
    memset(address, 0, sizeof(*address));
    address->sin_family = AF_INET;
    address->sin_port = htons(port);

    if (inet_pton(AF_INET, host, &address->sin_addr) != 1) {
        errno = EINVAL;
        return -1;
    }

    return 0;
}

int stcp_send_all(int fd, const void *buffer, size_t length)
{
    const unsigned char *cursor = buffer;
    size_t sent = 0;

    while (sent < length) {
        ssize_t result = send(fd, cursor + sent, length - sent, MSG_NOSIGNAL);

        if (result < 0 && errno == EINTR)
            continue;
        if (result <= 0) {
            if (result == 0)
                errno = EPIPE;
            return -1;
        }

        sent += (size_t)result;
    }

    return 0;
}

int stcp_recv_exact(int fd, void *buffer, size_t length)
{
    unsigned char *cursor = buffer;
    size_t received = 0;

    while (received < length) {
        ssize_t result = recv(fd, cursor + received,
                              length - received, 0);

        if (result < 0 && errno == EINTR)
            continue;
        if (result <= 0) {
            if (result == 0)
                errno = ECONNRESET;
            return -1;
        }

        received += (size_t)result;
    }

    return 0;
}

uint8_t stcp_pattern_byte(size_t offset, unsigned int round)
{
    return (uint8_t)((offset * 31u + round * 73u + (offset >> 8)) & 0xffu);
}

void stcp_fill_pattern(uint8_t *buffer, size_t length,
                       size_t offset, unsigned int round)
{
    size_t index;

    for (index = 0; index < length; ++index)
        buffer[index] = stcp_pattern_byte(offset + index, round);
}

int stcp_verify_pattern(const uint8_t *buffer, size_t length,
                        size_t offset, unsigned int round,
                        size_t *bad_offset, uint8_t *actual,
                        uint8_t *expected)
{
    size_t index;

    for (index = 0; index < length; ++index) {
        uint8_t wanted = stcp_pattern_byte(offset + index, round);
        if (buffer[index] != wanted) {
            if (bad_offset)
                *bad_offset = offset + index;
            if (actual)
                *actual = buffer[index];
            if (expected)
                *expected = wanted;
            return -1;
        }
    }

    return 0;
}

/* Test-only ABI, matching stcp_hndl_lifecycle_test.c. */
int qmem_mode(int fd, int set)
{
    const char *env = getenv("STCP_QMEM_HNDL");
    int expected, actual = -1;
    socklen_t len = sizeof(actual);
    if (!env) return 0;
    if (strcmp(env, "0") && strcmp(env, "1")) { errno = EINVAL; return -1; }
    expected = env[0] - '0';
    if (set && setsockopt(fd, 45, 12, &expected, sizeof(expected)) < 0) return -1;
    if (getsockopt(fd, 45, 12, &actual, &len) < 0) return -1;
    if (len != sizeof(actual) || actual != expected) { errno = EPROTO; return -1; }
    return 0;
}

int qmem_verify(int fd, size_t bytes)
{
    const char *env = getenv("STCP_QMEM_HNDL");
    uint64_t s[8] = {0};
    socklen_t len = sizeof(s);
    int h;
    if (!env) return 0;
    h = env[0] == '1';
    if (qmem_mode(fd, 0) < 0 || getsockopt(fd, 45, 13, s, &len) < 0) return -1;
    if (len != sizeof(s) || s[h ? 2 : 0] != bytes || s[h ? 3 : 1] != bytes ||
        s[h ? 0 : 2] || s[h ? 1 : 3] || !s[h ? 7 : 6] || s[h ? 6 : 7]) {
        errno = EPROTO; return -1;
    }
    stcp_logf("QMEM", "ABI", "HNDL_VERIFIED mode=%d bytes_each_way=%zu", h, bytes);
    return 0;
}
