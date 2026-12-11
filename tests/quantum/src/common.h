#ifndef STCP_LOCAL_COMMON_H
#define STCP_LOCAL_COMMON_H

#include "stcp_test.h"

#include <netinet/in.h>
#include <stddef.h>
#include <stdint.h>

int qmem_mode(int fd, int set);
int qmem_verify(int fd, size_t bytes);

int stcp_make_address(struct sockaddr_in *address,
                      const char *host, unsigned short port);
int stcp_run_server(int type, unsigned short port,
                    size_t bytes, unsigned int rounds, unsigned int threads);
int stcp_run_client(int type, const char *host, unsigned short port,
                    size_t bytes, unsigned int rounds, unsigned int threads,
                    uint64_t udp_gap_us);
void stcp_set_worker_id(unsigned int worker_id);
void stcp_logf(const char *role, const char *transport,
               const char *format, ...);

#endif
