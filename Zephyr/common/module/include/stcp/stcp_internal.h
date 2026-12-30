#ifndef STCP2_INTERNAL_H
#define STCP2_INTERNAL_H
#include <stdbool.h>
#include <zephyr/kernel.h>
#include <zephyr/sys/atomic.h>
#include <zephyr/net/socket.h>
#include <stcp/stcp.h>

enum stcp_state {
    STCP_FREE=0, STCP_CREATED, STCP_BOUND, STCP_LISTENING,
    STCP_CONNECTING, STCP_CONNECTED, STCP_CLOSED
};

#define STCP_SO_HNDL 12
#define STCP_SO_HNDL_STATS 13
struct stcp_hndl_stats {
    uint64_t legacy_tx_bytes, legacy_rx_bytes;
    uint64_t hndl_tx_bytes, hndl_rx_bytes;
    uint64_t hndl_tx_calls, hndl_rx_calls;
    uint64_t legacy_handshake_calls, hndl_handshake_calls;
};

struct stcp_ctx {
    struct k_spinlock hndl_lock;
    bool hndl_enabled;
    struct stcp_hndl_stats hndl_stats;
    bool used;
    int fd;
    int socket_type;
    int protocol;
    int carrier_fd;
    int last_error;
    bool nonblocking;
#ifdef CONFIG_STCP_RUST_CORE
    /* The Rust receive queue has its own wait, separate from carrier recv(). */
    struct zsock_timeval recv_timeout;
    int64_t recv_timeout_ms;
    struct zsock_timeval send_timeout;
    int64_t send_timeout_ms;
#endif
    bool peer_closed;
    bool read_shutdown;
    bool write_shutdown;
    volatile bool poll_read_wakeup;
    enum stcp_state state;
    struct sockaddr_in local;
    struct sockaddr_in peer;
    struct k_mutex lock;
    struct k_mutex tx_lock;
    struct k_mutex rx_lock;
    /* FD-table mutex protects socket state; never hold it while waiting. */
    struct k_mutex *fd_lock;
    unsigned int io_waiters;
    bool closing;
#ifdef CONFIG_STCP_RUST_CORE
    void *rust_ctx;
    struct k_sem rust_event;
    struct k_thread rust_rx_thread;
    K_KERNEL_STACK_MEMBER(rust_rx_stack, CONFIG_STCP_RUST_RX_STACK_SIZE);
    atomic_t rust_rx_stop;
    volatile bool rust_rx_running;
    bool rust_rx_created;
    uint8_t *rust_rx_buffer;
#endif
};

struct stcp_ctx *stcp_ctx_alloc(void);
void stcp_ctx_free(struct stcp_ctx *ctx);
int stcp_carrier_open(int socket_type);
int stcp_carrier_wait_connected(int fd, int timeout_ms);
#ifdef CONFIG_STCP_RUST_CORE
int stcp_rust_rx_start(struct stcp_ctx *ctx);
void stcp_rust_rx_stop(struct stcp_ctx *ctx);
#endif
#endif
