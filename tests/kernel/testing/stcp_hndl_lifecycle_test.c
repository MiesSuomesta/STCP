#define _POSIX_C_SOURCE 200809L
#include <arpa/inet.h>
#include <errno.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>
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
static int sock(int type) {
  int fd = socket(AF_STCP, type, STCP_PROTOCOL);
  check(fd >= 0, "socket");
  return fd;
}
static void readmode(int fd, int expected) {
  int v = -1;
  socklen_t n = sizeof v;
  check(getsockopt(fd, SOL_STCP, HNDL, &v, &n) == 0 && n == sizeof v &&
            v == expected,
        "mode readback");
}
static void setmode(int fd, int v) {
  check(setsockopt(fd, SOL_STCP, HNDL, &v, sizeof v) == 0, "set mode");
  readmode(fd, v);
}
static struct stats readstats(int fd) {
  struct stats s = {0};
  socklen_t n = sizeof s;
  check(getsockopt(fd, SOL_STCP, STATS, &s, &n) == 0 && n == sizeof s,
        "stats ABI");
  return s;
}
static void zero(int fd) {
  struct stats s = readstats(fd), z = {0};
  check(!memcmp(&s, &z, sizeof s), "fresh counters");
}
static void invalid(int fd, int expected) {
  int vals[] = {-1, 2, 2147483647};
  for (size_t i = 0; i < sizeof vals / sizeof vals[0]; i++) {
    errno = 0;
    check(setsockopt(fd, SOL_STCP, HNDL, &vals[i], sizeof(int)) == -1 &&
              errno == EINVAL,
          "invalid mode");
    readmode(fd, expected);
  }
}
static void handshake(int fd, int mode, const char *side) {
  struct stats s = readstats(fd);
  printf("HANDSHAKE %s mode=%d legacy=%llu hndl=%llu\n", side, mode,
         (unsigned long long)s.lh, (unsigned long long)s.hh);
  check(mode ? (s.hh > 0 && s.lh == 0) : (s.lh > 0 && s.hh == 0),
        "handshake routing");
}
static void run(int type, int port, int mode) {
  int l = sock(type), other = sock(type);
  readmode(l, 0);
  readmode(other, 0);
  zero(l);
  zero(other);
  setmode(l, mode);
  invalid(l, mode);
  readmode(other, 0);
  zero(other);
  struct sockaddr_in a = {.sin_family = AF_INET,
                          .sin_port = htons((uint16_t)port),
                          .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
  check(bind(l, (struct sockaddr *)&a, sizeof a) == 0, "bind");
  check(listen(l, 4) == 0, "listen");
  pid_t p = fork();
  check(p >= 0, "fork");
  if (!p) {
    alarm(120);
    close(l);
    close(other);
    int fd = sock(type);
    readmode(fd, 0);
    zero(fd);
    setmode(fd, mode);
    check(connect(fd, (struct sockaddr *)&a, sizeof a) == 0, "connect");
    handshake(fd, mode, "client");
    unsigned char b = 42;
    check(send(fd, &b, 1, MSG_NOSIGNAL) == 1, "client send");
    check(recv(fd, &b, 1, 0) == 1 && b == 42, "client echo");
    close(fd);
    _exit(0);
  }
  int fd = accept(l, NULL, NULL);
  check(fd >= 0, "accept");
  readmode(fd, mode);
  handshake(fd, mode, "accepted");
  setmode(l, !mode);
  readmode(fd, mode);
  readmode(other, 0);
  zero(other);
  invalid(fd, mode);
  unsigned char b = 0;
  check(recv(fd, &b, 1, 0) == 1 && b == 42, "server recv");
  check(send(fd, &b, 1, MSG_NOSIGNAL) == 1, "server echo");
  struct stats s = readstats(fd);
  check(mode ? (s.ht == 1 && s.hr == 1 && !s.lt && !s.lr)
             : (s.lt == 1 && s.lr == 1 && !s.ht && !s.hr),
        "accepted counters");
  zero(other);
  close(fd);
  close(l);
  close(other);
  int status;
  check(waitpid(p, &status, 0) == p && WIFEXITED(status) &&
            WEXITSTATUS(status) == 0,
        "client exit");
  printf("PASS lifecycle mode=%d\n", mode);
}
int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  check(argc == 3, "usage: tcp|udp BASE_PORT");
  int type = !strcmp(argv[1], "tcp")   ? SOCK_STREAM
             : !strcmp(argv[1], "udp") ? SOCK_DGRAM
                                       : 0;
  check(type != 0, "socket type");
  char *end;
  long port = strtol(argv[2], &end, 10);
  check(!*end && port > 1024 && port < 65535, "port");
  alarm(240);
  run(type, (int)port, 0);
  run(type, (int)port + 1, 1);
  puts("PASS lifecycle complete");
  return 0;
}
