#include "common.h"

#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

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

static int run_udp_client(int fd, size_t bytes, unsigned int rounds)
{
    unsigned char tx[STCP_UDP_CHUNK];
    unsigned char rx[STCP_UDP_MAX_PAYLOAD];
    unsigned int round;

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

            if (length > sizeof(tx))
                length = sizeof(tx);

            stcp_fill_pattern(tx, length, offset, round);
            sent = send(fd, tx, length, MSG_NOSIGNAL);
            if (sent != (ssize_t)length) {
                stcp_logf("CLIENT", "UDP",
                          "SEND_FAIL round=%u datagram=%zu offset=%zu returned=%zd expected=%zu errno=%d (%s)",
                          round + 1, datagram + 1, offset, sent, length,
                          errno, strerror(errno));
                return -1;
            }
            do {
                received = recv(fd, rx, sizeof(rx), 0);
            } while (received < 0 && errno == EINTR);

            if (received < 0) {
                stcp_logf("CLIENT", "UDP",
                          "RECV_FAIL round=%u datagram=%zu offset=%zu errno=%d (%s)",
                          round + 1, datagram + 1, offset, errno, strerror(errno));
                return -1;
            }
            if ((size_t)received != length) {
                stcp_logf("CLIENT", "UDP",
                          "LENGTH_FAIL round=%u datagram=%zu offset=%zu got=%zd expected=%zu",
                          round + 1, datagram + 1, offset, received, length);
                return -1;
            }
            if (stcp_verify_pattern(rx, length, offset, round,
                                    &bad_offset, &actual, &expected) < 0) {
                stcp_logf("CLIENT", "UDP",
                          "VERIFY_FAIL round=%u datagram=%zu offset=%zu got=%u expected=%u",
                          round + 1, datagram + 1, bad_offset, actual, expected);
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

    return 0;
}

int stcp_run_client(int type, const char *host, unsigned short port,
                    size_t bytes, unsigned int rounds)
{
    struct sockaddr_in address;
    int fd;
    int result;
    const char *kind = type == SOCK_STREAM ? "TCP" : "UDP";

    stcp_logf("CLIENT", kind,
              "START host=%s port=%u bytes_per_round=%zu rounds=%u total_each_direction=%zu",
              host, port, bytes, rounds, bytes * (size_t)rounds);
    if (stcp_make_address(&address, host, port) < 0) {
        stcp_logf("CLIENT", kind, "ADDRESS_FAIL host=%s errno=%d (%s)",
                  host, errno, strerror(errno));
        return 1;
    }

    fd = stcp_make_socket(type);
    if (fd < 0) {
        stcp_logf("CLIENT", kind, "SOCKET_FAIL errno=%d (%s)",
                  errno, strerror(errno));
        return 1;
    }
    stcp_logf("CLIENT", kind, "SOCKET_CREATED fd=%d family=%d type=%d protocol=%d",
              fd, AF_STCP, type, STCP_PROTOCOL);

    stcp_logf("CLIENT", kind, "CONNECT_START");
    if (connect(fd, (struct sockaddr *)&address, sizeof(address)) < 0) {
        stcp_logf("CLIENT", kind, "CONNECT_FAIL errno=%d (%s)",
                  errno, strerror(errno));
        close(fd);
        return 1;
    }
    stcp_logf("CLIENT", kind, "CONNECT_OK");

    result = type == SOCK_STREAM
        ? run_tcp_client(fd, bytes, rounds)
        : run_udp_client(fd, bytes, rounds);

    if (result == 0)
        stcp_logf("CLIENT", kind, "TEST_PASS bytes=%zu rounds=%u",
                  bytes, rounds);
    else
        stcp_logf("CLIENT", kind, "TEST_FAIL");

    close(fd);
    stcp_logf("CLIENT", kind, "SOCKET_CLOSED");
    return result == 0 ? 0 : 1;
}
