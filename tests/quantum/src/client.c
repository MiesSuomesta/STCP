#define _POSIX_C_SOURCE 200809L
#include "common.h"

#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <stdint.h>
#include <unistd.h>
#include <pthread.h>

#define TCP_PROGRESS_BYTES (1024u * 1024u)
#define UDP_PROGRESS_BYTES (64u * 1024u)

static int run_tcp_client(int fd, size_t bytes, unsigned int rounds)
{
    unsigned char tx[STCP_TEST_CHUNK];
    unsigned char rx[STCP_TEST_CHUNK];
    unsigned int round;

    for (round = 0; round < rounds; ++round) {
        size_t offset = 0;
        size_t next_log = TCP_PROGRESS_BYTES;

        stcp_logf("CLIENT", "TCP", "ROUND_START round=%u/%u bytes=%zu",
                  round + 1, rounds, bytes);
        while (offset < bytes) {
            size_t length = bytes - offset;
            size_t bad_offset;
            uint8_t actual, expected;

            if (length > sizeof(tx))
                length = sizeof(tx);

            stcp_fill_pattern(tx, length, offset, round);
            if (stcp_send_all(fd, tx, length) < 0) {
                stcp_logf("CLIENT", "TCP",
                          "SEND_FAIL round=%u offset=%zu chunk=%zu errno=%d (%s)",
                          round + 1, offset, length, errno, strerror(errno));
                return -1;
            }
            if (stcp_recv_exact(fd, rx, length) < 0) {
                stcp_logf("CLIENT", "TCP",
                          "RECV_FAIL round=%u offset=%zu expected=%zu errno=%d (%s)",
                          round + 1, offset, length, errno, strerror(errno));
                return -1;
            }
            if (stcp_verify_pattern(rx, length, offset, round,
                                    &bad_offset, &actual, &expected) < 0) {
                stcp_logf("CLIENT", "TCP",
                          "VERIFY_FAIL round=%u offset=%zu got=%u expected=%u",
                          round + 1, bad_offset, actual, expected);
                return -1;
            }

            offset += length;
            if (offset >= next_log || offset == bytes) {
                stcp_logf("CLIENT", "TCP",
                          "PROGRESS round=%u/%u tx_echo_verified=%zu/%zu bytes (%.1f%%)",
                          round + 1, rounds, offset, bytes,
                          100.0 * (double)offset / (double)bytes);
                next_log = offset + TCP_PROGRESS_BYTES;
            }
        }
        stcp_logf("CLIENT", "TCP", "ROUND_PASS round=%u/%u", round + 1, rounds);
    }

    return 0;
}

static int monotonic_now_ns(uint64_t *value)
{
    struct timespec now;

    if (clock_gettime(CLOCK_MONOTONIC, &now) < 0)
        return -1;
    if ((uint64_t)now.tv_sec > (UINT64_MAX - (uint64_t)now.tv_nsec) / 1000000000ULL) {
        errno = EOVERFLOW;
        return -1;
    }
    *value = (uint64_t)now.tv_sec * 1000000000ULL + (uint64_t)now.tv_nsec;
    return 0;
}

static int wait_until_ns(uint64_t deadline_ns)
{
    struct timespec deadline = {
        .tv_sec = (time_t)(deadline_ns / 1000000000ULL),
        .tv_nsec = (long)(deadline_ns % 1000000000ULL),
    };
    int rc;

    do {
        rc = clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &deadline, NULL);
    } while (rc == EINTR);

    if (rc != 0) {
        errno = rc;
        return -1;
    }
    return 0;
}

static void log_udp_pacing_summary(uint64_t requested_gap_us,
                                   size_t interval_samples,
                                   uint64_t min_interval_ns,
                                   long double interval_sum_ns,
                                   uint64_t max_interval_ns)
{
    if (interval_samples != 0) {
        stcp_logf("CLIENT", "UDP",
                  "PACING_SUMMARY requested_gap_us=%llu intervals=%zu min_us=%.3Lf avg_us=%.3Lf max_us=%.3Lf",
                  (unsigned long long)requested_gap_us, interval_samples,
                  (long double)min_interval_ns / 1000.0L,
                  interval_sum_ns / (long double)interval_samples / 1000.0L,
                  (long double)max_interval_ns / 1000.0L);
    } else {
        stcp_logf("CLIENT", "UDP",
                  "PACING_SUMMARY requested_gap_us=%llu intervals=0 min_us=0 avg_us=0 max_us=0",
                  (unsigned long long)requested_gap_us);
    }
}

static int run_udp_client(int fd, size_t bytes, unsigned int rounds,
                          uint64_t udp_gap_us)
{
    unsigned char tx[STCP_UDP_CHUNK];
    unsigned char rx[STCP_UDP_MAX_PAYLOAD];
    unsigned int round;
    uint64_t previous_send_ns = 0;
    uint64_t min_interval_ns = UINT64_MAX;
    uint64_t max_interval_ns = 0;
    long double interval_sum_ns = 0.0L;
    size_t interval_samples = 0;
    const uint64_t gap_ns = udp_gap_us * 1000ULL;

    for (round = 0; round < rounds; ++round) {
        size_t offset = 0;
        size_t next_log = UDP_PROGRESS_BYTES;
        size_t datagram = 0;

        stcp_logf("CLIENT", "UDP", "ROUND_START round=%u/%u bytes=%zu chunk=%u",
                  round + 1, rounds, bytes, STCP_UDP_CHUNK);
        while (offset < bytes) {
            size_t length = bytes - offset;
            ssize_t sent;
            ssize_t received;
            size_t bad_offset;
            uint8_t actual, expected;
            uint64_t send_time_ns;

            if (length > sizeof(tx))
                length = sizeof(tx);

            if (previous_send_ns != 0 && gap_ns != 0) {
                if (previous_send_ns > UINT64_MAX - gap_ns) {
                    errno = EOVERFLOW;
                    stcp_logf("CLIENT", "UDP", "PACING_DEADLINE_OVERFLOW gap_us=%llu",
                              (unsigned long long)udp_gap_us);
                    log_udp_pacing_summary(udp_gap_us, interval_samples,
                                           min_interval_ns, interval_sum_ns,
                                           max_interval_ns);
                    return -1;
                }
                if (wait_until_ns(previous_send_ns + gap_ns) < 0) {
                    stcp_logf("CLIENT", "UDP",
                              "PACING_WAIT_FAIL datagram=%zu errno=%d (%s)",
                              datagram + 1, errno, strerror(errno));
                    log_udp_pacing_summary(udp_gap_us, interval_samples,
                                           min_interval_ns, interval_sum_ns,
                                           max_interval_ns);
                    return -1;
                }
            }

            stcp_fill_pattern(tx, length, offset, round);
            sent = send(fd, tx, length, MSG_NOSIGNAL);
            if (sent != (ssize_t)length) {
                stcp_logf("CLIENT", "UDP",
                          "SEND_FAIL round=%u datagram=%zu offset=%zu returned=%zd expected=%zu errno=%d (%s)",
                          round + 1, datagram + 1, offset, sent, length,
                          errno, strerror(errno));
                log_udp_pacing_summary(udp_gap_us, interval_samples,
                                       min_interval_ns, interval_sum_ns,
                                       max_interval_ns);
                return -1;
            }
            if (monotonic_now_ns(&send_time_ns) < 0) {
                stcp_logf("CLIENT", "UDP",
                          "PACING_CLOCK_FAIL datagram=%zu errno=%d (%s)",
                          datagram + 1, errno, strerror(errno));
                log_udp_pacing_summary(udp_gap_us, interval_samples,
                                       min_interval_ns, interval_sum_ns,
                                       max_interval_ns);
                return -1;
            }
            if (previous_send_ns != 0) {
                uint64_t interval_ns = send_time_ns - previous_send_ns;
                if (interval_ns < min_interval_ns)
                    min_interval_ns = interval_ns;
                if (interval_ns > max_interval_ns)
                    max_interval_ns = interval_ns;
                interval_sum_ns += (long double)interval_ns;
                ++interval_samples;
            }
            previous_send_ns = send_time_ns;

            do {
                received = recv(fd, rx, sizeof(rx), 0);
            } while (received < 0 && errno == EINTR);

            if (received < 0) {
                stcp_logf("CLIENT", "UDP",
                          "RECV_FAIL round=%u datagram=%zu offset=%zu errno=%d (%s)",
                          round + 1, datagram + 1, offset, errno, strerror(errno));
                log_udp_pacing_summary(udp_gap_us, interval_samples,
                                       min_interval_ns, interval_sum_ns,
                                       max_interval_ns);
                return -1;
            }
            if ((size_t)received != length) {
                stcp_logf("CLIENT", "UDP",
                          "LENGTH_FAIL round=%u datagram=%zu offset=%zu got=%zd expected=%zu",
                          round + 1, datagram + 1, offset, received, length);
                log_udp_pacing_summary(udp_gap_us, interval_samples,
                                       min_interval_ns, interval_sum_ns,
                                       max_interval_ns);
                return -1;
            }
            if (stcp_verify_pattern(rx, length, offset, round,
                                    &bad_offset, &actual, &expected) < 0) {
                stcp_logf("CLIENT", "UDP",
                          "VERIFY_FAIL round=%u datagram=%zu offset=%zu got=%u expected=%u",
                          round + 1, datagram + 1, bad_offset, actual, expected);
                log_udp_pacing_summary(udp_gap_us, interval_samples,
                                       min_interval_ns, interval_sum_ns,
                                       max_interval_ns);
                return -1;
            }

            offset += length;
            ++datagram;
            if (offset >= next_log || offset == bytes) {
                stcp_logf("CLIENT", "UDP",
                          "PROGRESS round=%u/%u datagrams=%zu tx_echo_verified=%zu/%zu bytes (%.1f%%)",
                          round + 1, rounds, datagram, offset, bytes,
                          100.0 * (double)offset / (double)bytes);
                next_log = offset + UDP_PROGRESS_BYTES;
            }
        }
        stcp_logf("CLIENT", "UDP", "ROUND_PASS round=%u/%u datagrams=%zu",
                  round + 1, rounds, datagram);
    }

    log_udp_pacing_summary(udp_gap_us, interval_samples,
                           min_interval_ns, interval_sum_ns, max_interval_ns);

    return 0;
}

struct client_worker_args {
    int type;
    const char *host;
    unsigned short port;
    size_t bytes;
    unsigned int rounds;
    unsigned int worker_id;
    unsigned int thread_count;
    uint64_t udp_gap_us;
    int result;
};

static void *client_worker(void *opaque)
{
    struct client_worker_args *args = opaque;
    struct sockaddr_in address;
    int fd;
    const char *kind = args->type == SOCK_STREAM ? "TCP" : "UDP";

    stcp_set_worker_id(args->worker_id);
    stcp_logf("CLIENT", kind,
              "WORKER_START worker=%u/%u host=%s port=%u bytes_per_round=%zu rounds=%u total_each_direction=%zu",
              args->worker_id, args->thread_count, args->host, args->port, args->bytes,
              args->rounds, args->bytes * (size_t)args->rounds);
    if (stcp_make_address(&address, args->host, args->port) < 0) {
        stcp_logf("CLIENT", kind, "ADDRESS_FAIL host=%s errno=%d (%s)",
                  args->host, errno, strerror(errno));
        args->result = 1;
        return NULL;
    }

    fd = stcp_make_socket(args->type);
    if (fd < 0) {
        stcp_logf("CLIENT", kind, "SOCKET_FAIL errno=%d (%s)", errno, strerror(errno));
        args->result = 1;
        return NULL;
    }
    stcp_logf("CLIENT", kind, "SOCKET_CREATED fd=%d family=%d type=%d protocol=%d",
              fd, AF_STCP, args->type, STCP_PROTOCOL);
    if (qmem_mode(fd, 1) < 0) {
        perror("QMEM mode");
        close(fd);
        args->result = 1;
        return NULL;
    }
    stcp_logf("CLIENT", kind, "CONNECT_START");
    if (connect(fd, (struct sockaddr *)&address, sizeof(address)) < 0) {
        stcp_logf("CLIENT", kind, "CONNECT_FAIL errno=%d (%s)", errno, strerror(errno));
        close(fd);
        args->result = 1;
        return NULL;
    }
    stcp_logf("CLIENT", kind, "CONNECT_OK");

    args->result = args->type == SOCK_STREAM
        ? run_tcp_client(fd, args->bytes, args->rounds)
        : run_udp_client(fd, args->bytes, args->rounds, args->udp_gap_us);

    if (args->result == 0 && qmem_verify(fd, args->bytes * (size_t)args->rounds) < 0) {
        perror("QMEM stats");
        args->result = 1;
    }
    stcp_logf("CLIENT", kind, "TEST_%s bytes=%zu rounds=%u",
              args->result == 0 ? "PASS" : "FAIL", args->bytes, args->rounds);
    close(fd);
    stcp_logf("CLIENT", kind, "SOCKET_CLOSED");
    return NULL;
}

int stcp_run_client(int type, const char *host, unsigned short port,
                    size_t bytes, unsigned int rounds, unsigned int threads,
                    uint64_t udp_gap_us)
{
    pthread_t *ids;
    struct client_worker_args *workers;
    unsigned int created = 0;
    unsigned int index;
    unsigned int failed = 0;
    const char *kind = type == SOCK_STREAM ? "TCP" : "UDP";

    stcp_set_worker_id(0);
    stcp_logf("CLIENT", kind,
              "START host=%s port=%u bytes_per_round=%zu rounds=%u threads=%u total_each_direction=%zu udp_gap_us=%llu",
              host, port, bytes, rounds, threads,
              bytes * (size_t)rounds * (size_t)threads,
              (unsigned long long)udp_gap_us);
    ids = calloc(threads, sizeof(*ids));
    workers = calloc(threads, sizeof(*workers));
    if (!ids || !workers) {
        stcp_logf("CLIENT", kind, "ALLOC_FAIL threads=%u errno=%d (%s)",
                  threads, errno, strerror(errno));
        free(ids);
        free(workers);
        return 1;
    }

    for (index = 0; index < threads; ++index) {
        workers[index] = (struct client_worker_args) {
            .type = type, .host = host, .port = port, .bytes = bytes,
            .rounds = rounds, .worker_id = index + 1,
            .thread_count = threads, .udp_gap_us = udp_gap_us, .result = 1,
        };
        {
            int thread_rc = pthread_create(&ids[index], NULL, client_worker, &workers[index]);
            if (thread_rc != 0) {
                stcp_logf("CLIENT", kind, "THREAD_CREATE_FAIL worker=%u rc=%d (%s)",
                          index + 1, thread_rc, strerror(thread_rc));
                failed = 1;
                break;
            }
        }
        ++created;
    }
    stcp_logf("CLIENT", kind, "THREADS_STARTED requested=%u created=%u", threads, created);

    for (index = 0; index < created; ++index) {
        (void)pthread_join(ids[index], NULL);
        if (workers[index].result != 0)
            failed = 1;
        stcp_logf("CLIENT", kind, "WORKER_EXIT worker=%u status=%s",
                  index + 1, workers[index].result == 0 ? "PASS" : "FAIL");
    }

    stcp_logf("CLIENT", kind, "TEST_%s workers=%u/%u",
              (!failed && created == threads) ? "PASS" : "FAIL", created, threads);
    free(ids);
    free(workers);
    return (!failed && created == threads) ? 0 : 1;
}
