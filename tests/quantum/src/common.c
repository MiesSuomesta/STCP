#include "common.h"

#include <arpa/inet.h>
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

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
