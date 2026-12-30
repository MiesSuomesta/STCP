#include <stcp/stcp_buffer_pool.h>
#include <errno.h>
#include <zephyr/kernel.h>
#include <zephyr/logging/log.h>
#include <zephyr/net/socket.h>
#include <zephyr/sys/util.h>
#include <stcp/stcp_internal.h>
#include <stcp/stcp_debug.h>
#include <stcp/stcp_rust_ffi.h>
LOG_MODULE_REGISTER(stcp_rust_rx, CONFIG_STCP_LOG_LEVEL);

static void log_current_stack(const char *where)
{
#if defined(CONFIG_THREAD_STACK_INFO)
    size_t unused = 0;
    int rc = k_thread_stack_space_get(k_current_get(), &unused);

    if (rc == 0) {
        STCP_RX_INF("stack %s: unused=%zu used=%zu total=%u",
                where, unused,
                (size_t)CONFIG_STCP_RUST_RX_STACK_SIZE - unused,
                CONFIG_STCP_RUST_RX_STACK_SIZE);
    } else {
        STCP_RX_WRN("stack %s: measurement failed rc=%d", where, rc);
    }
#else
    ARG_UNUSED(where);
#endif
}

/* RX periodically drives reliability processing.
 * Rust measures elapsed time using the monotonic millisecond clock.
 * Do not catch up with a burst after slow crypto or modem work.
 */
#define STCP_RELIABILITY_TICK_MS 20
static int rust_rx_tick(struct stcp_ctx *ctx, int64_t *next_tick)
{
    if (ctx->socket_type != SOCK_DGRAM) return 0;
    int64_t now = k_uptime_get();
    if (now < *next_tick) return 0;
    *next_tick = now + STCP_RELIABILITY_TICK_MS;
    int64_t started = k_uptime_get();
    int rc = stcp_rust_tick(ctx->rust_ctx);
    int64_t elapsed = k_uptime_get() - started;

    if (elapsed >= 100) {
        LOG_WRN("STCP_SLOW_TICK elapsed_ms=%u rc=%d",
                (unsigned)elapsed, rc);
    }
    if (rc == -EAGAIN || rc == -ENOMEM) return 0;
    return rc < 0 ? rc : 0;
}

static void rust_rx_thread(void *p1, void *p2, void *p3)
{
    struct stcp_ctx *ctx = p1;
    uint8_t *buffer;
    ARG_UNUSED(p2); ARG_UNUSED(p3);

    buffer = ctx->rust_rx_buffer;
    int64_t next_tick = k_uptime_get() + STCP_RELIABILITY_TICK_MS;

    STCP_RX_INF("RX thread started: stack=%u heap_buffer=%u",
            CONFIG_STCP_RUST_RX_STACK_SIZE,
            CONFIG_STCP_RUST_RX_BUFFER_SIZE);
    unsigned rx_packets = 0, rx_bytes = 0, zero_allowance = 0;
    unsigned recv_again = 0, recv_errors = 0;
    int64_t last_packet = -1;
    int64_t next_report = k_uptime_get() + 5000;
    ssize_t last_allowance = -1;
    log_current_stack("thread-start");
    while (!atomic_get(&ctx->rust_rx_stop) && ctx->carrier_fd >= 0) {
        int64_t now = k_uptime_get();
        if (now >= next_report) {
            LOG_INF("STCP_RX_HEARTBEAT fd=%d packets=%u bytes=%u zero_allowance=%u again=%u errors=%u allowance=%d last_rx_ms=%lld",
                    ctx->carrier_fd, rx_packets, rx_bytes, zero_allowance,
                    recv_again, recv_errors, (int)last_allowance,
                    (long long)(last_packet < 0 ? -1 : now - last_packet));
            next_report = now + 5000;
            rx_packets = rx_bytes = zero_allowance = recv_again = recv_errors = 0;
        }
        int tick_rc = rust_rx_tick(ctx, &next_tick);
        if (tick_rc < 0) {
            LOG_ERR("STCP_RX_TICK_FAIL rc=%d", tick_rc);
            ctx->last_error = -tick_rc;
            ctx->state = STCP_CLOSED;
            ctx->poll_read_wakeup = true;
            k_sem_give(&ctx->rust_event);
            break;
        }
        int64_t allowance_started = k_uptime_get();
        ssize_t allowance = stcp_rust_rx_allowance(ctx->rust_ctx, CONFIG_STCP_RUST_RX_BUFFER_SIZE);
        int64_t allowance_elapsed = k_uptime_get() - allowance_started;

        if (ctx->socket_type == SOCK_DGRAM && allowance_elapsed >= 100) {
            LOG_WRN("STCP_SLOW_RX_ALLOWANCE elapsed_ms=%u rc=%d",
                    (unsigned)allowance_elapsed, (int)allowance);
        }
        if (allowance < 0) {
            if (ctx->socket_type == SOCK_DGRAM) {
                LOG_ERR("STCP_RX_ALLOWANCE_FAIL rc=%d", (int)allowance);
            }
            ctx->last_error = (int)-allowance; ctx->state = STCP_CLOSED;
            ctx->poll_read_wakeup = true; k_sem_give(&ctx->rust_event); break;
        }
        last_allowance = allowance;
        if (!allowance) { zero_allowance++; k_sleep(K_MSEC(10)); continue; }
        int64_t recv_started = k_uptime_get();
        ssize_t n = zsock_recv(ctx->carrier_fd, buffer, (size_t)allowance, ZSOCK_MSG_DONTWAIT);
        int recv_errno = errno;
        int64_t recv_elapsed = k_uptime_get() - recv_started;

        if (ctx->socket_type == SOCK_DGRAM && recv_elapsed >= 100) {
            LOG_WRN("STCP_SLOW_UDP_RECV fd=%d elapsed_ms=%u rc=%d errno=%d",
                    ctx->carrier_fd, (unsigned)recv_elapsed,
                    (int)n, n < 0 ? recv_errno : 0);
        }
        errno = recv_errno;
        if (n > 0) {
            int rc;
            if (IS_ENABLED(CONFIG_STCP_RUST_TRACE_WIRE)) {
                STCP_RX_HEXDUMP(buffer, MIN((size_t)n, (size_t)CONFIG_STCP_RUST_HEXDUMP_BYTES),
                                "Rust STCP RX");
            }
            rx_packets++;
            rx_bytes += (unsigned)n;
            last_packet = k_uptime_get();
            do {
                int64_t receive_started = k_uptime_get();
                rc = stcp_rust_carrier_receive(ctx->rust_ctx, buffer, (size_t)n);
                int64_t receive_elapsed = k_uptime_get() - receive_started;

                if (ctx->socket_type == SOCK_DGRAM && receive_elapsed >= 100) {
                    LOG_WRN("STCP_SLOW_CARRIER_RECEIVE bytes=%d elapsed_ms=%u rc=%d",
                            (int)n, (unsigned)receive_elapsed, rc);
                }
                if (ctx->socket_type != SOCK_STREAM || rc != -ENOMEM || atomic_get(&ctx->rust_rx_stop)) break;
                k_sleep(K_MSEC(10));
            } while (!atomic_get(&ctx->rust_rx_stop));
            if (rc < 0 && rc != -EAGAIN) {
                recv_errors++;
                LOG_ERR("rust carrier receive rc=%d", rc);
            }
            /* Synchronize poll readiness after Rust has parsed every complete
             * frame.  The Rust wake callback also latches this bit, but this
             * explicit check covers backends that complete parsing without a
             * separate callback. */
            if (stcp_rust_has_data(ctx->rust_ctx) > 0) {
                ctx->poll_read_wakeup = true;
            }
            k_sem_give(&ctx->rust_event);
            continue;
        }
        if (n == 0) {
            if (!atomic_get(&ctx->rust_rx_stop)) {
                ctx->peer_closed = true;
                ctx->state = STCP_CLOSED;
            }
            k_sem_give(&ctx->rust_event);
            break;
        }
        if (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR) {
            recv_again++;
            k_sleep(K_MSEC(1));
            continue;
        }
        if (!atomic_get(&ctx->rust_rx_stop)) {
            ctx->last_error = errno != 0 ? errno : EIO;
            ctx->state = STCP_CLOSED;
            LOG_ERR("carrier recv failed errno=%d", errno);
        }
        k_sem_give(&ctx->rust_event);
        break;
    }
    log_current_stack("thread-exit");
    (void)stcp_buffer_free(buffer);
    ctx->rust_rx_buffer = NULL;
    ctx->rust_rx_running = false;
    k_sem_give(&ctx->rust_event);
}

/* RX_POOL_LIFETIME_FIX: close joins before Rust context/stack reuse. */
int stcp_rust_rx_start(struct stcp_ctx *ctx)
{
    if (!ctx) return -EINVAL;
    if (ctx->rust_rx_running) return 0;
    if (ctx->rust_rx_created) {
        (void)k_thread_join(&ctx->rust_rx_thread, K_FOREVER);
        ctx->rust_rx_created = false;
    }
    ctx->rust_rx_buffer = stcp_buffer_alloc(CONFIG_STCP_RUST_RX_BUFFER_SIZE);
    if (!ctx->rust_rx_buffer) {
        LOG_ERR("RX thread buffer allocation failed: bytes=%u",
                CONFIG_STCP_RUST_RX_BUFFER_SIZE);
        return -ENOMEM;
    }
    atomic_clear(&ctx->rust_rx_stop);
    ctx->rust_rx_running = true;
    ctx->rust_rx_created = true;
    k_thread_create(&ctx->rust_rx_thread, ctx->rust_rx_stack,
                    K_KERNEL_STACK_SIZEOF(ctx->rust_rx_stack),
                    rust_rx_thread, ctx, NULL, NULL,
                    CONFIG_STCP_RUST_RX_PRIORITY, 0, K_NO_WAIT);
    k_thread_name_set(&ctx->rust_rx_thread, "stcp-rust-rx");
    return 0;
}

void stcp_rust_rx_stop(struct stcp_ctx *ctx)
{
    if (!ctx || !ctx->rust_rx_created) return;
    atomic_set(&ctx->rust_rx_stop, 1);
    /* Quiesce RX without shutting down the carrier: close notification
     * still needs a writable carrier. RX polls with DONTWAIT.
     * Never abort a thread inside Rust/crypto: cleanup must run. */
    (void)k_thread_join(&ctx->rust_rx_thread, K_FOREVER);
    ctx->rust_rx_created = false;
}
