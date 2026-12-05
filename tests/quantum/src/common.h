#ifndef STCP_LOCAL_COMMON_H
#define STCP_LOCAL_COMMON_H

#include "stcp_test.h"

#include <netinet/in.h>
#include <stddef.h>

int stcp_make_address(struct sockaddr_in *address,
                      const char *host, unsigned short port);
int stcp_run_server(int type, unsigned short port,
                    size_t bytes, unsigned int rounds);
int stcp_run_client(int type, const char *host, unsigned short port,
                    size_t bytes, unsigned int rounds);
void stcp_logf(const char *role, const char *transport,
               const char *format, ...);

#endif
