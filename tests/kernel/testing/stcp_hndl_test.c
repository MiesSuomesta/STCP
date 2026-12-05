#define _POSIX_C_SOURCE 200809L
#include <arpa/inet.h>
#include <errno.h>
#include <inttypes.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>
#define N 4096
#define AF_STCP 45
#define SOL_STCP 45
#define STCP_PROTOCOL 253
#define HNDL 12
#define STATS 13
struct stats {
  uint64_t lt, lr, ht, hr, tc, rc, lh, hh;
};
_Static_assert(sizeof(struct stats) == 64, "ABI");
static void check(int ok, const char *s) {
  if (!ok) {
    fprintf(stderr, "FAIL %s errno=%d (%s)\n", s, errno, strerror(errno));
    exit(1);
  }
}
static void mode(int fd, int expected, int set) {
  int v = -1;
  socklen_t n = sizeof v;
  if (set)
    check(setsockopt(fd, SOL_STCP, HNDL, &expected, sizeof expected) == 0,
          "set HNDL");
  check(getsockopt(fd, SOL_STCP, HNDL, &v, &n) == 0 && n == sizeof v &&
            v == expected,
        "read HNDL");
}
static void transfer(int fd, unsigned char *b, int tx) {
  size_t off = 0;
  while (off < N) {
    ssize_t r = tx ? send(fd, b + off, N - off, MSG_NOSIGNAL)
                   : recv(fd, b + off, N - off, 0);
    if (r < 0 && errno == EINTR)
      continue;
    check(r > 0, "transfer");
    off += (size_t)r;
  }
}
static void endpoint(int fd, int server) {
  unsigned char b[N], want[N];
  struct stats prev = {0};
  mode(fd, 0, 0);
  for (int i = 0; i < 4; i++) {
    mode(fd, i % 2, 1);
    for (size_t j = 0; j < N; j++)
      want[j] =
          (unsigned char)((j * 31u + (unsigned)i * 73u + (j >> 8)) & 255u);
    if (server) {
      transfer(fd, b, 0);
      check(!memcmp(b, want, N), "server payload");
      transfer(fd, b, 1);
    } else {
      memcpy(b, want, N);
      transfer(fd, b, 1);
      memset(b, 0, N);
      transfer(fd, b, 0);
      check(!memcmp(b, want, N), "client payload");
    }
    struct stats s = {0};
    socklen_t n = sizeof s;
    check(getsockopt(fd, SOL_STCP, STATS, &s, &n) == 0 && n == sizeof s,
          "stats ABI");
    uint64_t l = (uint64_t)((i + 2) / 2) * N, h = (uint64_t)((i + 1) / 2) * N;
    check(s.lt == l && s.lr == l && s.ht == h && s.hr == h, "byte counters");
    check(i % 2 ? (s.tc > prev.tc && s.rc > prev.rc)
                : (s.tc == prev.tc && s.rc == prev.rc),
          "placeholder calls");
    prev = s;
    printf("PASS %s phase=%d mode=%d legacy=%" PRIu64 " hndl=%" PRIu64 "\n",
           server ? "server" : "client", i + 1, i % 2, l, h);
  }
}
int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  check(argc == 3, "usage: stcp_hndl_test tcp|udp PORT");
  int type = !strcmp(argv[1], "tcp")   ? SOCK_STREAM
             : !strcmp(argv[1], "udp") ? SOCK_DGRAM
                                       : 0;
  check(type != 0, "socket type");
  char *end;
  long port = strtol(argv[2], &end, 10);
  check(!*end && port > 1024 && port < 65536, "port");
  alarm(120);
  struct sockaddr_in a = {.sin_family = AF_INET,
                          .sin_port = htons((uint16_t)port),
                          .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
  int l = socket(AF_STCP, type, STCP_PROTOCOL);
  check(l >= 0, "listener socket");
  mode(l, 0, 0);
  check(bind(l, (struct sockaddr *)&a, sizeof a) == 0, "bind");
  check(listen(l, 4) == 0, "listen");
  pid_t p = fork();
  check(p >= 0, "fork");
  if (!p) {
    alarm(120);
    close(l);
    int fd = socket(AF_STCP, type, STCP_PROTOCOL);
    check(fd >= 0, "client socket");
    mode(fd, 0, 0);
    check(connect(fd, (struct sockaddr *)&a, sizeof a) == 0, "connect");
    endpoint(fd, 0);
    close(fd);
    return 0;
  }
  int fd = accept(l, NULL, NULL);
  check(fd >= 0, "accept");
  endpoint(fd, 1);
  close(fd);
  close(l);
  int status;
  check(waitpid(p, &status, 0) == p && WIFEXITED(status) &&
            WEXITSTATUS(status) == 0,
        "client exit");
  puts("PASS complete");
  return 0;
}
