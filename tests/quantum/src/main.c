#include "common.h"

#include <errno.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int parse_size(const char *text, size_t *value)
{
    char *end = NULL;
    unsigned long long parsed;

    errno = 0;
    parsed = strtoull(text, &end, 10);
    if (errno || !end || *end != '\0' || parsed == 0 || parsed > SIZE_MAX)
        return -1;

    *value = (size_t)parsed;
    return 0;
}

static int parse_port(const char *text, unsigned short *value)
{
    char *end = NULL;
    unsigned long parsed;

    errno = 0;
    parsed = strtoul(text, &end, 10);
    if (errno || !end || *end != '\0' || parsed == 0 || parsed > 65535)
        return -1;

    *value = (unsigned short)parsed;
    return 0;
}

static int parse_rounds(const char *text, unsigned int *value)
{
    char *end = NULL;
    unsigned long parsed;

    errno = 0;
    parsed = strtoul(text, &end, 10);
    if (errno || !end || *end != '\0' || parsed == 0 || parsed > UINT_MAX)
        return -1;

    *value = (unsigned int)parsed;
    return 0;
}

static void usage(const char *program)
{
    fprintf(stderr,
        "Usage:\n"
        "  %s server tcp|udp PORT BYTES ROUNDS\n"
        "  %s client tcp|udp HOST PORT BYTES ROUNDS\n",
        program, program);
}

int main(int argc, char **argv)
{
    setvbuf(stdout, NULL, _IOLBF, 0);
    setvbuf(stderr, NULL, _IOLBF, 0);
    int type;
    unsigned short port;
    size_t bytes;
    unsigned int rounds;

    if (argc < 2) {
        usage(argv[0]);
        return 2;
    }

    if (!strcmp(argv[1], "server")) {
        if (argc != 6) {
            usage(argv[0]);
            return 2;
        }
        type = !strcmp(argv[2], "tcp") ? SOCK_STREAM :
               !strcmp(argv[2], "udp") ? SOCK_DGRAM : 0;
        if (!type || parse_port(argv[3], &port) < 0 ||
            parse_size(argv[4], &bytes) < 0 ||
            parse_rounds(argv[5], &rounds) < 0) {
            usage(argv[0]);
            return 2;
        }
        return stcp_run_server(type, port, bytes, rounds);
    }

    if (!strcmp(argv[1], "client")) {
        if (argc != 7) {
            usage(argv[0]);
            return 2;
        }
        type = !strcmp(argv[2], "tcp") ? SOCK_STREAM :
               !strcmp(argv[2], "udp") ? SOCK_DGRAM : 0;
        if (!type || parse_port(argv[4], &port) < 0 ||
            parse_size(argv[5], &bytes) < 0 ||
            parse_rounds(argv[6], &rounds) < 0) {
            usage(argv[0]);
            return 2;
        }
        return stcp_run_client(type, argv[3], port, bytes, rounds);
    }

    usage(argv[0]);
    return 2;
}
