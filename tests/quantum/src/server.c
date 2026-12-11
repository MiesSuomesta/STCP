#include "common.h"

#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>
#include <pthread.h>

#define TCP_PROGRESS_BYTES (1024u * 1024u)
#define UDP_PROGRESS_BYTES (64u * 1024u)

static int run_tcp_session(int fd, size_t bytes, unsigned int rounds)
{
    unsigned char buffer[STCP_TEST_CHUNK];
    unsigned int round;

    for (round = 0; round < rounds; ++round) {
        size_t offset = 0;
        size_t next_log = TCP_PROGRESS_BYTES;

        stcp_logf("SERVER", "TCP", "ROUND_START round=%u/%u bytes=%zu",
                  round + 1, rounds, bytes);
        while (offset < bytes) {
            size_t wanted = bytes - offset;
            ssize_t received;
            size_t bad_offset;
            uint8_t actual, expected;

            if (wanted > sizeof(buffer))
                wanted = sizeof(buffer);

            do {
                received = recv(fd, buffer, wanted, 0);
            } while (received < 0 && errno == EINTR);

            if (received <= 0) {
                int saved_errno = received == 0 ? ECONNRESET : errno;
                stcp_logf("SERVER", "TCP",
                          "RECV_FAIL round=%u offset=%zu expected_chunk=%zu returned=%zd errno=%d (%s)",
                          round + 1, offset, wanted, received,
                          saved_errno, strerror(saved_errno));
                return -1;
            }

            if (stcp_verify_pattern(buffer, (size_t)received, offset,
                                    round, &bad_offset, &actual,
                                    &expected) < 0) {
                stcp_logf("SERVER", "TCP",
                          "VERIFY_FAIL round=%u offset=%zu got=%u expected=%u",
                          round + 1, bad_offset, actual, expected);
                return -1;
            }

            if (stcp_send_all(fd, buffer, (size_t)received) < 0) {
                stcp_logf("SERVER", "TCP",
                          "ECHO_FAIL round=%u offset=%zu bytes=%zd errno=%d (%s)",
                          round + 1, offset, received, errno, strerror(errno));
                return -1;
            }

            offset += (size_t)received;
            if (offset >= next_log || offset == bytes) {
                stcp_logf("SERVER", "TCP",
                          "PROGRESS round=%u/%u rx_echoed=%zu/%zu bytes (%.1f%%)",
                          round + 1, rounds, offset, bytes,
                          100.0 * (double)offset / (double)bytes);
                next_log = offset + TCP_PROGRESS_BYTES;
            }
        }
        stcp_logf("SERVER", "TCP", "ROUND_PASS round=%u/%u", round + 1, rounds);
    }

    return 0;
}

static int run_udp_session(int fd, size_t bytes, unsigned int rounds)
{
    unsigned char buffer[STCP_UDP_MAX_PAYLOAD];
    unsigned int round;

    for (round = 0; round < rounds; ++round) {
        size_t offset = 0;
        size_t next_log = UDP_PROGRESS_BYTES;
        size_t datagram = 0;

        stcp_logf("SERVER", "UDP", "ROUND_START round=%u/%u bytes=%zu chunk=%u",
                  round + 1, rounds, bytes, STCP_UDP_CHUNK);
        while (offset < bytes) {
            size_t wanted = bytes - offset;
            ssize_t received;
            size_t bad_offset;
            uint8_t actual, expected;

            if (wanted > STCP_UDP_CHUNK)
                wanted = STCP_UDP_CHUNK;

            do {
                received = recv(fd, buffer, sizeof(buffer), 0);
            } while (received < 0 && errno == EINTR);

            if (received < 0) {
                stcp_logf("SERVER", "UDP",
                          "RECV_FAIL round=%u datagram=%zu offset=%zu errno=%d (%s)",
                          round + 1, datagram + 1, offset, errno, strerror(errno));
                return -1;
            }
            if ((size_t)received != wanted) {
                stcp_logf("SERVER", "UDP",
                          "LENGTH_FAIL round=%u datagram=%zu offset=%zu got=%zd expected=%zu buffer_capacity=%zu",
                          round + 1, datagram + 1, offset, received, wanted,
                          sizeof(buffer));
                return -1;
            }

            if (stcp_verify_pattern(buffer, wanted, offset, round,
                                    &bad_offset, &actual, &expected) < 0) {
                stcp_logf("SERVER", "UDP",
                          "VERIFY_FAIL round=%u datagram=%zu offset=%zu got=%u expected=%u",
                          round + 1, datagram + 1, bad_offset, actual, expected);
                return -1;
            }

            if (send(fd, buffer, wanted, MSG_NOSIGNAL) != (ssize_t)wanted) {
                stcp_logf("SERVER", "UDP",
                          "ECHO_FAIL round=%u datagram=%zu offset=%zu bytes=%zu errno=%d (%s)",
                          round + 1, datagram + 1, offset, wanted,
                          errno, strerror(errno));
                return -1;
            }

            offset += wanted;
            ++datagram;
            if (datagram <= 3 || offset >= next_log || offset == bytes) {
                stcp_logf("SERVER", "UDP",
                          "PROGRESS round=%u/%u datagrams=%zu rx_echoed=%zu/%zu bytes (%.1f%%)",
                          round + 1, rounds, datagram, offset, bytes,
                          100.0 * (double)offset / (double)bytes);
                next_log = offset + UDP_PROGRESS_BYTES;
            }
        }
        stcp_logf("SERVER", "UDP", "ROUND_PASS round=%u/%u datagrams=%zu",
                  round + 1, rounds, datagram);
    }

    return 0;
}

struct server_worker_args {
    int type;
    int fd;
    size_t bytes;
    unsigned int rounds;
    unsigned int worker_id;
    unsigned int thread_count;
    int result;
};

static void *server_worker(void *opaque)
{
    struct server_worker_args *args = opaque;
    const char *kind = args->type == SOCK_STREAM ? "TCP" : "UDP";

    stcp_set_worker_id(args->worker_id);
    stcp_logf("SERVER", kind, "WORKER_START worker=%u/%u peer_fd=%d",
              args->worker_id, args->thread_count, args->fd);
    if (qmem_mode(args->fd, 0) < 0) {
        perror("QMEM accepted mode");
        args->result = 1;
        close(args->fd);
        return NULL;
    }
    args->result = args->type == SOCK_STREAM
        ? (run_tcp_session(args->fd, args->bytes, args->rounds) == 0 ? 0 : 1)
        : (run_udp_session(args->fd, args->bytes, args->rounds) == 0 ? 0 : 1);
    if (args->result == 0 && qmem_verify(args->fd, args->bytes * (size_t)args->rounds) < 0) {
        perror("QMEM stats");
        args->result = 1;
    }
    stcp_logf("SERVER", kind, "WORKER_TEST_%s worker=%u",
              args->result == 0 ? "PASS" : "FAIL", args->worker_id);
    close(args->fd);
    stcp_logf("SERVER", kind, "PEER_SOCKET_CLOSED worker=%u", args->worker_id);
    return NULL;
}

int stcp_run_server(int type, unsigned short port,
                    size_t bytes, unsigned int rounds, unsigned int threads)
{
    struct sockaddr_in address;
    int listener = -1;
    int result = 0;
    unsigned int accepted = 0;
    unsigned int index;
    pthread_t *ids = NULL;
    struct server_worker_args *workers = NULL;
    const char *kind = type == SOCK_STREAM ? "TCP" : "UDP";

    stcp_set_worker_id(0);
    stcp_logf("SERVER", kind,
              "START bind=127.0.0.1 port=%u bytes_per_round=%zu rounds=%u threads=%u total_each_direction=%zu",
              port, bytes, rounds, threads,
              bytes * (size_t)rounds * (size_t)threads);
    if (stcp_make_address(&address, "127.0.0.1", port) < 0) {
        stcp_logf("SERVER", kind, "ADDRESS_FAIL errno=%d (%s)", errno, strerror(errno));
        return 1;
    }
    ids = calloc(threads, sizeof(*ids));
    workers = calloc(threads, sizeof(*workers));
    if (!ids || !workers) {
        stcp_logf("SERVER", kind, "ALLOC_FAIL threads=%u errno=%d (%s)",
                  threads, errno, strerror(errno));
        result = 1;
        goto out;
    }

    listener = stcp_make_socket(type);
    if (listener < 0) {
        stcp_logf("SERVER", kind, "SOCKET_FAIL errno=%d (%s)", errno, strerror(errno));
        result = 1;
        goto out;
    }
    stcp_logf("SERVER", kind, "SOCKET_CREATED fd=%d family=%d type=%d protocol=%d",
              listener, AF_STCP, type, STCP_PROTOCOL);
    if (qmem_mode(listener, 1) < 0) {
        perror("QMEM listener mode");
        result = 1;
        goto out;
    }
    if (bind(listener, (struct sockaddr *)&address, sizeof(address)) < 0) {
        stcp_logf("SERVER", kind, "BIND_FAIL errno=%d (%s)", errno, strerror(errno));
        result = 1;
        goto out;
    }
    stcp_logf("SERVER", kind, "BIND_OK");
    if (listen(listener, (int)threads) < 0) {
        stcp_logf("SERVER", kind, "LISTEN_FAIL errno=%d (%s)", errno, strerror(errno));
        result = 1;
        goto out;
    }
    stcp_logf("SERVER", kind, "LISTEN_OK backlog=%u", threads);
    stcp_logf("SERVER", kind, "READY port=%u expected_clients=%u", port, threads);

    while (accepted < threads) {
        int peer;
        do {
            peer = accept(listener, NULL, NULL);
        } while (peer < 0 && errno == EINTR);
        if (peer < 0) {
            stcp_logf("SERVER", kind, "ACCEPT_FAIL worker=%u errno=%d (%s)",
                      accepted + 1, errno, strerror(errno));
            result = 1;
            break;
        }
        workers[accepted] = (struct server_worker_args) {
            .type = type, .fd = peer, .bytes = bytes, .rounds = rounds,
            .worker_id = accepted + 1, .thread_count = threads, .result = 1,
        };
        {
            int thread_rc = pthread_create(&ids[accepted], NULL, server_worker, &workers[accepted]);
            if (thread_rc != 0) {
                stcp_logf("SERVER", kind, "THREAD_CREATE_FAIL worker=%u rc=%d (%s)",
                          accepted + 1, thread_rc, strerror(thread_rc));
                close(peer);
                result = 1;
                break;
            }
        }
        ++accepted;
        stcp_logf("SERVER", kind, "ACCEPTED worker=%u/%u peer_fd=%d",
                  accepted, threads, peer);
    }

    for (index = 0; index < accepted; ++index) {
        (void)pthread_join(ids[index], NULL);
        if (workers[index].result != 0)
            result = 1;
        stcp_logf("SERVER", kind, "WORKER_EXIT worker=%u status=%s",
                  index + 1, workers[index].result == 0 ? "PASS" : "FAIL");
    }
    stcp_logf("SERVER", kind, "TEST_%s workers=%u/%u",
              (!result && accepted == threads) ? "PASS" : "FAIL", accepted, threads);

out:
    if (listener >= 0) {
        close(listener);
        stcp_logf("SERVER", kind, "LISTENER_SOCKET_CLOSED");
    }
    free(ids);
    free(workers);
    return result || accepted != threads ? 1 : 0;
}
