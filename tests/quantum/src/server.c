#include "common.h"

#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

static int run_tcp_session(int fd, size_t bytes, unsigned int rounds)
{
    unsigned char buffer[STCP_TEST_CHUNK];
    unsigned int round;

    for (round = 0; round < rounds; ++round) {
        size_t offset = 0;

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
                if (received == 0)
                    errno = ECONNRESET;
                perror("TCP server recv");
                return -1;
            }

            if (stcp_verify_pattern(buffer, (size_t)received, offset,
                                    round, &bad_offset, &actual,
                                    &expected) < 0) {
                fprintf(stderr,
                        "TCP server payload mismatch round=%u offset=%zu got=%u expected=%u\n",
                        round, bad_offset, actual, expected);
                return -1;
            }

            if (stcp_send_all(fd, buffer, (size_t)received) < 0) {
                perror("TCP server echo");
                return -1;
            }

            offset += (size_t)received;
        }
    }

    return 0;
}

static int run_udp_session(int fd, size_t bytes, unsigned int rounds)
{
    unsigned char buffer[STCP_UDP_MAX_PAYLOAD];
    unsigned int round;

    for (round = 0; round < rounds; ++round) {
        size_t offset = 0;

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
                perror("UDP server recv");
                return -1;
            }
            if ((size_t)received != wanted) {
                fprintf(stderr,
                        "UDP server datagram length mismatch: got=%zd expected=%zu\n",
                        received, wanted);
                return -1;
            }

            if (stcp_verify_pattern(buffer, wanted, offset, round,
                                    &bad_offset, &actual, &expected) < 0) {
                fprintf(stderr,
                        "UDP server payload mismatch round=%u offset=%zu got=%u expected=%u\n",
                        round, bad_offset, actual, expected);
                return -1;
            }

            if (send(fd, buffer, wanted, MSG_NOSIGNAL) != (ssize_t)wanted) {
                perror("UDP server echo");
                return -1;
            }

            offset += wanted;
        }
    }

    return 0;
}

int stcp_run_server(int type, unsigned short port,
                    size_t bytes, unsigned int rounds)
{
    struct sockaddr_in address;
    int listener = -1;
    int peer = -1;
    int result = 1;
    const char *kind = type == SOCK_STREAM ? "TCP" : "UDP";

    if (stcp_make_address(&address, "127.0.0.1", port) < 0) {
        perror("server address");
        return 1;
    }

    listener = stcp_make_socket(type);
    if (listener < 0) {
        perror("STCP socket");
        return 1;
    }

    if (bind(listener, (struct sockaddr *)&address, sizeof(address)) < 0) {
        perror("STCP bind");
        goto out;
    }

    /* The current STCP SOCK_DGRAM API also uses listen()/accept(). */
    if (listen(listener, 16) < 0) {
        perror("STCP listen");
        goto out;
    }

    printf("READY %s %u\n", kind, (unsigned int)port);
    fflush(stdout);

    peer = accept(listener, NULL, NULL);
    if (peer < 0) {
        perror("STCP accept");
        goto out;
    }

    printf("ACCEPTED %s\n", kind);
    fflush(stdout);

    if (type == SOCK_STREAM)
        result = run_tcp_session(peer, bytes, rounds) == 0 ? 0 : 1;
    else
        result = run_udp_session(peer, bytes, rounds) == 0 ? 0 : 1;

    if (result == 0)
        printf("SERVER_PASS %s bytes=%zu rounds=%u\n", kind, bytes, rounds);

out:
    if (peer >= 0)
        close(peer);
    if (listener >= 0)
        close(listener);
    return result;
}
