#include "common.h"

#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

static int run_tcp_client(int fd, size_t bytes, unsigned int rounds)
{
    unsigned char tx[STCP_TEST_CHUNK];
    unsigned char rx[STCP_TEST_CHUNK];
    unsigned int round;

    for (round = 0; round < rounds; ++round) {
        size_t offset = 0;

        while (offset < bytes) {
            size_t length = bytes - offset;
            size_t bad_offset;
            uint8_t actual, expected;

            if (length > sizeof(tx))
                length = sizeof(tx);

            stcp_fill_pattern(tx, length, offset, round);

            if (stcp_send_all(fd, tx, length) < 0) {
                perror("TCP client send");
                return -1;
            }
            if (stcp_recv_exact(fd, rx, length) < 0) {
                perror("TCP client recv");
                return -1;
            }
            if (stcp_verify_pattern(rx, length, offset, round,
                                    &bad_offset, &actual, &expected) < 0) {
                fprintf(stderr,
                        "TCP client echo mismatch round=%u offset=%zu got=%u expected=%u\n",
                        round, bad_offset, actual, expected);
                return -1;
            }

            offset += length;
        }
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

        while (offset < bytes) {
            size_t length = bytes - offset;
            ssize_t received;
            size_t bad_offset;
            uint8_t actual, expected;

            if (length > sizeof(tx))
                length = sizeof(tx);

            stcp_fill_pattern(tx, length, offset, round);

            if (send(fd, tx, length, MSG_NOSIGNAL) != (ssize_t)length) {
                perror("UDP client send");
                return -1;
            }

            do {
                received = recv(fd, rx, sizeof(rx), 0);
            } while (received < 0 && errno == EINTR);

            if (received < 0) {
                perror("UDP client recv");
                return -1;
            }
            if ((size_t)received != length) {
                fprintf(stderr,
                        "UDP client echo length mismatch: got=%zd expected=%zu\n",
                        received, length);
                return -1;
            }
            if (stcp_verify_pattern(rx, length, offset, round,
                                    &bad_offset, &actual, &expected) < 0) {
                fprintf(stderr,
                        "UDP client echo mismatch round=%u offset=%zu got=%u expected=%u\n",
                        round, bad_offset, actual, expected);
                return -1;
            }

            offset += length;
        }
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

    if (stcp_make_address(&address, host, port) < 0) {
        perror("client address");
        return 1;
    }

    fd = stcp_make_socket(type);
    if (fd < 0) {
        perror("STCP socket");
        return 1;
    }

    if (connect(fd, (struct sockaddr *)&address, sizeof(address)) < 0) {
        perror("STCP connect");
        close(fd);
        return 1;
    }

    if (type == SOCK_STREAM)
        result = run_tcp_client(fd, bytes, rounds);
    else
        result = run_udp_client(fd, bytes, rounds);

    if (result == 0)
        printf("CLIENT_PASS %s bytes=%zu rounds=%u\n", kind, bytes, rounds);

    close(fd);
    return result == 0 ? 0 : 1;
}
