#include <zephyr/kernel.h>
#include <zephyr/net/socket.h>
int main(void) { int fd = zsock_socket(AF_INET, SOCK_STREAM, 253); if (fd >= 0) zsock_close(fd); return 0; }
