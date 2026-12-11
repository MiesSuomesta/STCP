#ifndef STCP_TEST_H
#define STCP_TEST_H

#include <stddef.h>
#include <sys/socket.h>
#include <stdint.h>
#include <sys/types.h>

#define AF_STCP 45
#define STCP_PROTOCOL 253
#define STCP_TCP_TYPE SOCK_STREAM
#define STCP_UDP_TYPE SOCK_DGRAM

#define STCP_TEST_CHUNK 16384u
#define STCP_UDP_CHUNK 512u
#define STCP_UDP_MAX_PAYLOAD 1024u
#define STCP_MAX_THREADS 128u

int stcp_send_all(int fd, const void *buffer, size_t length);
int stcp_recv_exact(int fd, void *buffer, size_t length);
uint8_t stcp_pattern_byte(size_t offset, unsigned int round);
void stcp_fill_pattern(uint8_t *buffer, size_t length,
                       size_t offset, unsigned int round);
int stcp_verify_pattern(const uint8_t *buffer, size_t length,
                        size_t offset, unsigned int round,
                        size_t *bad_offset, uint8_t *actual,
                        uint8_t *expected);
int stcp_make_socket(int type);

#endif
