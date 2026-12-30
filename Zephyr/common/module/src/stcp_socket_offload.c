#include <zephyr/sys/printk.h>
#include <errno.h>
#include <stdint.h>
#include <stdarg.h>
#include <string.h>
#include <zephyr/kernel.h>
#include <zephyr/logging/log.h>
#include <zephyr/net/socket.h>
#include <zephyr/net/socket_offload.h>
#include <zephyr/posix/fcntl.h>
#include <zephyr/sys/fdtable.h>
#include <stcp/stcp_internal.h>
#include <stcp/stcp_debug.h>
#ifdef CONFIG_STCP_RUST_CORE
#include <stcp/stcp_rust_ffi.h>
#endif

LOG_MODULE_REGISTER(stcp_offload, CONFIG_STCP_LOG_LEVEL);

#define STCPPOLL_INF(...) STCP_POLL_INF(__VA_ARGS__)
#define STCPPOLL_WRN(...) STCP_POLL_WRN(__VA_ARGS__)
#define STCPPOLL_ERR(...) LOG_ERR(__VA_ARGS__)

#ifdef CONFIG_STCP_RUST_CORE
static int rust_errno(int rc)
{
    if (rc >= 0) return rc;
    errno = -rc;
    return -1;
}

static int wait_rust_ready(struct stcp_ctx *ctx, int timeout_ms)
{
    int64_t deadline = k_uptime_get() + timeout_ms;
    while (k_uptime_get() < deadline) {
        int ready = stcp_rust_is_connected(ctx->rust_ctx);
        if (ready > 0) return 0;
        if (ready < 0 && ready != -EAGAIN) return ready;
        (void)k_sem_take(&ctx->rust_event, K_MSEC(25));
    }
    return -ETIMEDOUT;
}
#endif

/* FULL_DUPLEX_WAIT_FIX: socket dispatch enters with the FD mutex held.
 * Drop only that mutex during a wait so the opposite direction can run.
 * The waiter count pins the context until close has woken/drained all waits.
 * All counter/state accesses occur with the FD mutex held.
 */
#ifdef CONFIG_STCP_RUST_CORE
static int stcp_wait_io(struct stcp_ctx *ctx, k_timeout_t timeout)
{
    struct k_mutex *lock = ctx->fd_lock;

    ctx->io_waiters++;
    if (lock) {
        (void)k_mutex_unlock(lock);
    }
    (void)k_sem_take(&ctx->rust_event, timeout);
    if (lock) {
        (void)k_mutex_lock(lock, K_FOREVER);
    }
    ctx->io_waiters--;
    if (ctx->closing) {
        errno = EBADF;
        return -1;
    }
    return 0;
}
#endif

static int stcp_close(void *obj)
{
    struct stcp_ctx *ctx = obj;
    if (!ctx) return 0;
    int shutdown_rc = 0;
    struct k_mutex *fd_lock = ctx->fd_lock;
    /* close() dispatch differs between Zephyr versions. Acquire the FD lock
     * only if the dispatcher did not already acquire it for this thread. */
    bool acquired = fd_lock && fd_lock->owner != k_current_get();
    if (acquired) {
        (void)k_mutex_lock(fd_lock, K_FOREVER);
    }
    printk("STCP_DIAG close-enter ctx=%p fd=%d carrier=%d\n", ctx, ctx->fd, ctx->carrier_fd);
    ctx->closing = true;
#ifdef CONFIG_STCP_RUST_CORE
    k_sem_give(&ctx->rust_event);
    while (ctx->io_waiters != 0) {
        if (fd_lock) {
            (void)k_mutex_unlock(fd_lock);
        }
        k_sleep(K_MSEC(1));
        if (fd_lock) {
            (void)k_mutex_lock(fd_lock, K_FOREVER);
        }
        k_sem_give(&ctx->rust_event);
    }
    /* Join RX before Rust changes the session to Closed. Keep the carrier
     * writable until the peer has been notified. Final release is local-only.
     * Rust shutdown is idempotent if shutdown(2) already closed the session. */
    bool rx_created = ctx->rust_rx_created;
    stcp_rust_rx_stop(ctx);
    if (ctx->rust_ctx && ctx->carrier_fd >= 0) {
        LOG_DBG("STCP_CLOSE_NOTIFY carrier_fd=%d", ctx->carrier_fd);
        shutdown_rc = stcp_rust_shutdown(ctx->rust_ctx, ZSOCK_SHUT_RDWR);
    }
    if (rx_created && ctx->carrier_fd >= 0) {
        (void)zsock_shutdown(ctx->carrier_fd, ZSOCK_SHUT_RDWR);
    }
    if (ctx->rust_ctx) {
        stcp_rust_set_carrier(ctx->rust_ctx, NULL);
        stcp_rust_release(ctx->rust_ctx);
        ctx->rust_ctx = NULL;
    }
#endif
    if (ctx->carrier_fd >= 0) zsock_close(ctx->carrier_fd);
    printk("STCP_DIAG close-cleanup ctx=%p\n", ctx);
    stcp_ctx_free(ctx);
    if (acquired) {
        (void)k_mutex_unlock(fd_lock);
    }
    if (shutdown_rc < 0) {
        errno = -shutdown_rc;
        return -1;
    }
    return 0;
}

#ifdef CONFIG_STCP_RUST_CORE
/* One deadline covers both RX serialization and waiting for application data.
 * Zero SO_RCVTIMEO retains the normal indefinitely blocking socket semantics.
 */
static int64_t stcp_recv_deadline(const struct stcp_ctx *ctx)
{
    int64_t now = k_uptime_get();
    if (ctx->recv_timeout_ms == 0 || ctx->recv_timeout_ms > INT64_MAX - now)
        return INT64_MAX;
    return now + ctx->recv_timeout_ms;
}

static int stcp_recv_timeout_set(struct stcp_ctx *ctx, const void *value,
                                 socklen_t length)
{
    struct zsock_timeval tv;
    if (!value || length != sizeof(tv)) { errno = EINVAL; return -1; }
    memcpy(&tv, value, sizeof(tv));
    if (tv.tv_sec < 0 || tv.tv_usec < 0 || tv.tv_usec >= 1000000 ||
        (uint64_t)tv.tv_sec > (uint64_t)(INT64_MAX - 1000) / 1000) {
        errno = EINVAL;
        return -1;
    }
    /* Round up so a nonzero sub-millisecond timeout never means forever. */
    int64_t ms = (int64_t)tv.tv_sec * 1000 + ((int64_t)tv.tv_usec + 999) / 1000;
    ctx->recv_timeout = tv;
    ctx->recv_timeout_ms = ms;
    return 0;
}

static int stcp_recv_timeout_get(const struct stcp_ctx *ctx, void *value,
                                 socklen_t *length)
{
    if (!value || !length || *length < sizeof(ctx->recv_timeout)) {
        errno = EINVAL;
        return -1;
    }
    memcpy(value, &ctx->recv_timeout, sizeof(ctx->recv_timeout));
    *length = sizeof(ctx->recv_timeout);
    return 0;
}

/* A single deadline covers TX serialization and Rust send backpressure. */
static int64_t stcp_send_deadline(const struct stcp_ctx *ctx)
{
    int64_t now = k_uptime_get();
    if (ctx->send_timeout_ms == 0 || ctx->send_timeout_ms > INT64_MAX - now)
        return INT64_MAX;
    return now + ctx->send_timeout_ms;
}

static int stcp_send_timeout_set(struct stcp_ctx *ctx, const void *value,
                                 socklen_t length)
{
    struct zsock_timeval tv;
    if (!value || length != sizeof(tv)) { errno = EINVAL; return -1; }
    memcpy(&tv, value, sizeof(tv));
    if (tv.tv_sec < 0 || tv.tv_usec < 0 || tv.tv_usec >= 1000000 ||
        (uint64_t)tv.tv_sec > (uint64_t)(INT64_MAX - 1000) / 1000) {
        errno = EINVAL;
        return -1;
    }
    int64_t ms = (int64_t)tv.tv_sec * 1000 + ((int64_t)tv.tv_usec + 999) / 1000;
    ctx->send_timeout = tv;
    ctx->send_timeout_ms = ms;
    return 0;
}

static int stcp_send_timeout_get(const struct stcp_ctx *ctx, void *value,
                                 socklen_t *length)
{
    if (!value || !length || *length < sizeof(ctx->send_timeout)) {
        errno = EINVAL;
        return -1;
    }
    memcpy(value, &ctx->send_timeout, sizeof(ctx->send_timeout));
    *length = sizeof(ctx->send_timeout);
    return 0;
}
#endif

#ifdef CONFIG_STCP_RUST_CORE
static bool stcp_hndl_mode(struct stcp_ctx *ctx)
{
    k_spinlock_key_t key = k_spin_lock(&ctx->hndl_lock);
    bool enabled = ctx->hndl_enabled;
    k_spin_unlock(&ctx->hndl_lock, key);
    return enabled;
}

static ssize_t stcp_hndl_io(struct stcp_ctx *ctx, void *rx, const void *tx,
                            size_t len, int flags, bool sending)
{
    bool enabled = stcp_hndl_mode(ctx);
    k_spinlock_key_t key = k_spin_lock(&ctx->hndl_lock);
    if (enabled) {
        if (sending) ctx->hndl_stats.hndl_tx_calls++;
        else ctx->hndl_stats.hndl_rx_calls++;
    }
    k_spin_unlock(&ctx->hndl_lock, key);
    /* Both routes intentionally use the existing crypto and wire format. */
    ssize_t rc = sending ? stcp_rust_send(ctx->rust_ctx, tx, len, flags)
                         : stcp_rust_recv(ctx->rust_ctx, rx, len, flags);
    if (rc > 0) {
        key = k_spin_lock(&ctx->hndl_lock);
        if (sending) {
            if (enabled) ctx->hndl_stats.hndl_tx_bytes += rc;
            else ctx->hndl_stats.legacy_tx_bytes += rc;
        } else {
            if (enabled) ctx->hndl_stats.hndl_rx_bytes += rc;
            else ctx->hndl_stats.legacy_rx_bytes += rc;
        }
        k_spin_unlock(&ctx->hndl_lock, key);
    }
    return rc;
}

static int stcp_hndl_handshake(struct stcp_ctx *ctx)
{
    k_spinlock_key_t key = k_spin_lock(&ctx->hndl_lock);
    if (ctx->hndl_enabled) ctx->hndl_stats.hndl_handshake_calls++;
    else ctx->hndl_stats.legacy_handshake_calls++;
    k_spin_unlock(&ctx->hndl_lock, key);
    return stcp_rust_start_handshake(ctx->rust_ctx);
}
#endif

static ssize_t stcp_recv_common_locked(struct stcp_ctx *ctx, void *buf, size_t len,
                                int flags, int64_t deadline)
{
#ifdef CONFIG_STCP_RUST_CORE
    const bool nonblocking = ctx->nonblocking ||
                             ((flags & ZSOCK_MSG_DONTWAIT) != 0);

    while (true) {
        if (ctx->closing) { errno = EBADF; return -1; }
        if (ctx->read_shutdown) return 0;
        ssize_t rc = stcp_hndl_io(ctx, buf, NULL, len, flags, false);

        if (rc >= 0) {
            /* Keep the readiness latch asserted while more complete
             * application data remains buffered. */
            ctx->poll_read_wakeup = stcp_rust_has_data(ctx->rust_ctx) > 0;
            return rc;
        }
        if (rc == -EAGAIN) {
            ctx->poll_read_wakeup = false;
        }
        if (rc != -EAGAIN) {
            errno = (int)-rc;
            return -1;
        }
        if (nonblocking) {
            errno = EAGAIN;
            return -1;
        }
        int64_t now = k_uptime_get();
        if (deadline != INT64_MAX && now >= deadline) {
            errno = EAGAIN;
            return -1;
        }
        int64_t wait_ms = deadline == INT64_MAX ? 100 : MIN(100, deadline - now);
        if (stcp_wait_io(ctx, K_MSEC(wait_ms)) < 0) return -1;
    }
#else
    ARG_UNUSED(deadline);
    return zsock_recv(ctx->carrier_fd, buf, len, flags);
#endif
}

static ssize_t stcp_recv_common(struct stcp_ctx *ctx, void *buf,
                                  size_t len, int flags)
{
#ifdef CONFIG_STCP_RUST_CORE
    const bool nonblocking = ctx->nonblocking ||
                             ((flags & ZSOCK_MSG_DONTWAIT) != 0);
    int64_t deadline = stcp_recv_deadline(ctx);
    while (k_mutex_lock(&ctx->rx_lock, K_NO_WAIT) != 0) {
        if (ctx->closing) { errno = EBADF; return -1; }
        if (nonblocking || (deadline != INT64_MAX && k_uptime_get() >= deadline)) {
            errno = EAGAIN;
            return -1;
        }
        if (stcp_wait_io(ctx, K_MSEC(1)) < 0) return -1;
    }
    ssize_t rc = stcp_recv_common_locked(ctx, buf, len, flags, deadline);
    (void)k_mutex_unlock(&ctx->rx_lock);
    return rc;
#else
    return stcp_recv_common_locked(ctx, buf, len, flags, INT64_MAX);
#endif
}

static ssize_t stcp_send_common_locked(struct stcp_ctx *ctx, const void *buf,
                                size_t len, int flags, int64_t deadline)
{
#ifdef CONFIG_STCP_RUST_CORE
    const bool nonblocking = ctx->nonblocking ||
                             ((flags & ZSOCK_MSG_DONTWAIT) != 0);

    while (true) {
        if (ctx->closing) { errno = EBADF; return -1; }
        if (ctx->write_shutdown) { errno = EPIPE; return -1; }
        ssize_t rc = stcp_hndl_io(ctx, NULL, buf, len, flags, true);

        if (rc >= 0) {
            return rc;
        }
        if (rc != -EAGAIN) {
            int err = (int)-rc;
            printk("STCP_SEND_FAIL len=%u rust_rc=%d carrier_fd=%d type=%d\n",
                   (unsigned)len, (int)rc, ctx->carrier_fd, ctx->socket_type);
            LOG_ERR("STCP_SOCKET_SEND_FAIL ctx=%p carrier_fd=%d len=%u "
                    "flags=0x%x rust_rc=%d errno=%d nonblocking=%d",
                    (void *)ctx, ctx->carrier_fd, (unsigned int)len,
                    (unsigned int)flags, (int)rc, err, (int)nonblocking);
            errno = err;
            return -1;
        }
        if (nonblocking) {
            errno = EAGAIN;
            return -1;
        }
        int64_t now = k_uptime_get();
        if (deadline != INT64_MAX && now >= deadline) {
            errno = EAGAIN;
            return -1;
        }
        int64_t wait_ms = deadline == INT64_MAX ? 10 : MIN(10, deadline - now);
        if (stcp_wait_io(ctx, K_MSEC(wait_ms)) < 0) return -1;
    }
#else
    ARG_UNUSED(deadline);
    return zsock_send(ctx->carrier_fd, buf, len, flags);
#endif
}

static ssize_t stcp_send_common(struct stcp_ctx *ctx, const void *buf,
                                  size_t len, int flags)
{
#ifdef CONFIG_STCP_RUST_CORE
    const bool nonblocking = ctx->nonblocking ||
                             ((flags & ZSOCK_MSG_DONTWAIT) != 0);
    int64_t deadline = stcp_send_deadline(ctx);
    while (k_mutex_lock(&ctx->tx_lock, K_NO_WAIT) != 0) {
        if (ctx->closing) { errno = EBADF; return -1; }
        if (nonblocking || (deadline != INT64_MAX && k_uptime_get() >= deadline)) {
            errno = EAGAIN;
            return -1;
        }
        if (stcp_wait_io(ctx, K_MSEC(1)) < 0) return -1;
    }
    ssize_t rc = stcp_send_common_locked(ctx, buf, len, flags, deadline);
    (void)k_mutex_unlock(&ctx->tx_lock);
    return rc;
#else
    return stcp_send_common_locked(ctx, buf, len, flags, INT64_MAX);
#endif
}

static ssize_t stcp_read(void *obj, void *buf, size_t len)
{
    return stcp_recv_common(obj, buf, len, 0);
}

static ssize_t stcp_write(void *obj, const void *buf, size_t len)
{
    return stcp_send_common(obj, buf, len, 0);
}

static short stcp_poll_revents(struct stcp_ctx *ctx, short events)
{
    short revents = 0;

    if (!ctx) {
        return ZSOCK_POLLNVAL;
    }

    if (ctx->last_error != 0) {
        revents |= ZSOCK_POLLERR;
    }

    if (ctx->peer_closed || ctx->state == STCP_CLOSED || ctx->read_shutdown) {
        revents |= ZSOCK_POLLHUP;
    }

#ifdef CONFIG_STCP_RUST_CORE
    if ((events & ZSOCK_POLLIN) != 0) {
        int ready;

        if (ctx->state == STCP_LISTENING) {
            ready = stcp_rust_has_accept(ctx->rust_ctx);
        } else {
            ready = stcp_rust_has_data(ctx->rust_ctx);
        }

        STCPPOLL_INF("STCPPOLL READY CHECK fd=%d state=%d has_data=%d wake_latch=%d peer_closed=%d error=%d events=0x%x",
                ctx->fd, (int)ctx->state, ready,
                ctx->poll_read_wakeup ? 1 : 0,
                ctx->peer_closed ? 1 : 0, ctx->last_error, events);

        if (ready > 0 || ctx->poll_read_wakeup ||
            ctx->peer_closed || ctx->read_shutdown) {
            revents |= ZSOCK_POLLIN;
        } else if (ready < 0 && ready != -EAGAIN) {
            ctx->last_error = -ready;
            revents |= ZSOCK_POLLERR;
        }
    }

    if ((events & ZSOCK_POLLOUT) != 0 && !ctx->write_shutdown &&
        !ctx->peer_closed) {
        int connected = stcp_rust_is_connected(ctx->rust_ctx);

        if (connected > 0 && stcp_rust_can_send(ctx->rust_ctx, 1) > 0) {
            revents |= ZSOCK_POLLOUT;
        } else if (connected < 0 && connected != -EAGAIN) {
            ctx->last_error = -connected;
            revents |= ZSOCK_POLLERR;
        }
    }
#else
    ARG_UNUSED(events);
#endif

    return revents;
}

static int normalize_poll_ioctl_result(int rc, const char *phase,
                                       struct stcp_ctx *ctx)
{
    if (rc == -1) {
        int err = errno != 0 ? errno : EIO;

        STCPPOLL_ERR("STCPPOLL %s returned POSIX -1; normalize errno=%d ctx=%p fd=%d state=%d",
                phase, err, ctx, ctx ? ctx->fd : -1,
                ctx ? (int)ctx->state : -1);
        return -err;
    }

    return rc;
}

extern const struct socket_op_vtable stcp_vtable;

static int stcp_poll_offload(struct zsock_pollfd *fds, int nfds, int timeout_ms)
{
    struct k_poll_event poll_events[CONFIG_NET_SOCKETS_POLL_MAX];
    struct stcp_ctx *contexts[CONFIG_NET_SOCKETS_POLL_MAX];
    int64_t deadline = timeout_ms < 0 ? INT64_MAX : k_uptime_get() + timeout_ms;
    int event_count;

    if (!fds || nfds < 0 || nfds > CONFIG_NET_SOCKETS_POLL_MAX) {
        errno = EINVAL;
        return -1;
    }

    STCPPOLL_INF("STCPPOLL OFFLOAD enter nfds=%d timeout_ms=%d", nfds, timeout_ms);

    for (;;) {
        int ready_count = 0;
        int i;

        event_count = 0;
        memset(contexts, 0, sizeof(contexts));

        for (i = 0; i < nfds; i++) {
            struct stcp_ctx *ctx;

            fds[i].revents = 0;
            if (fds[i].fd < 0) {
                continue;
            }

            ctx = zvfs_get_fd_obj(fds[i].fd,
                    &stcp_vtable.fd_vtable,
                    ENOTSUP);
            if (!ctx) {
                if (errno == EBADF) {
                    fds[i].revents = ZSOCK_POLLNVAL;
                    ready_count++;
                    continue;
                }

                /* Zephyr does not allow mixing this offload provider with
                 * native sockets or another offload provider in one poll(). */
                errno = EINVAL;
                STCPPOLL_ERR("STCPPOLL OFFLOAD foreign fd=%d index=%d", fds[i].fd, i);
                return -1;
            }

            contexts[i] = ctx;
            fds[i].revents = stcp_poll_revents(ctx, fds[i].events);
            if (fds[i].revents != 0) {
                ready_count++;
                STCPPOLL_INF("STCPPOLL OFFLOAD ready fd=%d events=0x%x revents=0x%x state=%d",
                        fds[i].fd, fds[i].events, fds[i].revents,
                        (int)ctx->state);
            }

#ifdef CONFIG_STCP_RUST_CORE
            if (fds[i].revents == 0 && ctx->state != STCP_LISTENING &&
                event_count < CONFIG_NET_SOCKETS_POLL_MAX) {
                k_poll_event_init(&poll_events[event_count],
                        K_POLL_TYPE_SEM_AVAILABLE,
                        K_POLL_MODE_NOTIFY_ONLY,
                        &ctx->rust_event);
                event_count++;
            }
#endif
        }

        if (ready_count > 0) {
            STCPPOLL_INF("STCPPOLL OFFLOAD return ready=%d", ready_count);
            return ready_count;
        }

        if (timeout_ms == 0) {
            STCPPOLL_INF("STCPPOLL OFFLOAD return timeout=0");
            return 0;
        }

        if (timeout_ms > 0 && k_uptime_get() >= deadline) {
            STCPPOLL_INF("STCPPOLL OFFLOAD return timeout expired");
            return 0;
        }

        /* Session sockets are event driven through rust_event. Listener
         * readiness originates in the native carrier listener, so cap the
         * wait to 25 ms when a listener is present and re-check it. */
        {
            bool has_listener = false;
            int wait_ms;
            int rc;

            for (i = 0; i < nfds; i++) {
                if (contexts[i] && contexts[i]->state == STCP_LISTENING) {
                    struct zsock_pollfd carrier_pfd = {
                        .fd = contexts[i]->carrier_fd,
                        .events = fds[i].events,
                        .revents = 0,
                    };
                    int carrier_rc = zsock_poll(&carrier_pfd, 1, 0);

                    has_listener = true;
                    if (carrier_rc > 0) {
                        fds[i].revents |= carrier_pfd.revents;
                        ready_count++;
                    } else if (carrier_rc < 0) {
                        fds[i].revents |= ZSOCK_POLLERR;
                        ready_count++;
                    }
                }
            }

            if (ready_count > 0) {
                STCPPOLL_INF("STCPPOLL OFFLOAD listener ready=%d", ready_count);
                return ready_count;
            }

            if (timeout_ms < 0) {
                wait_ms = has_listener ? 25 : SYS_FOREVER_MS;
            } else {
                int64_t remaining = deadline - k_uptime_get();

                if (remaining <= 0) {
                    return 0;
                }
                wait_ms = (int)MIN(remaining, has_listener ? 25 : remaining);
            }

            if (event_count == 0) {
                k_msleep(wait_ms == SYS_FOREVER_MS ? 25 : wait_ms);
                continue;
            }

            STCPPOLL_INF("STCPPOLL OFFLOAD wait events=%d wait_ms=%d", event_count, wait_ms);
            rc = k_poll(poll_events, event_count,
                    wait_ms == SYS_FOREVER_MS ? K_FOREVER : K_MSEC(wait_ms));
            if (rc != 0 && rc != -EAGAIN && rc != -EINTR) {
                errno = -rc;
                STCPPOLL_ERR("STCPPOLL OFFLOAD k_poll failed rc=%d errno=%d", rc, errno);
                return -1;
            }

            for (i = 0; i < nfds; i++) {
                if (contexts[i] && contexts[i]->state != STCP_LISTENING) {
                    (void)k_sem_take(&contexts[i]->rust_event, K_NO_WAIT);
                }
            }
        }
    }
}

static int stcp_ioctl(void *obj, unsigned int request, va_list args)
{
    struct stcp_ctx *ctx = obj;

    if (!ctx) {
        return -EINVAL;
    }

    switch (request) {
    case F_GETFL:
        return ctx->nonblocking ? O_NONBLOCK : 0;

    case F_SETFL: {
        int flags = va_arg(args, int);

        ctx->nonblocking = (flags & O_NONBLOCK) != 0;
        return 0;
    }

    case ZFD_IOCTL_POLL_PREPARE:
        /* AF_STCP is a registered socket-offload provider. Zephyr's socket
         * core requires PREPARE to return -EXDEV, after which it delegates
         * the complete poll() call through ZFD_IOCTL_POLL_OFFLOAD. */
        STCPPOLL_INF("STCPPOLL PREPARE fd=%d -> EXDEV", ctx->fd);
        return -EXDEV;

    case ZFD_IOCTL_POLL_UPDATE:
        STCPPOLL_WRN("STCPPOLL UPDATE unexpected fd=%d", ctx->fd);
        return -EOPNOTSUPP;

    case ZFD_IOCTL_POLL_OFFLOAD: {
        struct zsock_pollfd *fds = va_arg(args, struct zsock_pollfd *);
        int nfds = va_arg(args, int);
        int timeout_ms = va_arg(args, int);

        STCPPOLL_INF("STCPPOLL IOCTL OFFLOAD owner_fd=%d nfds=%d timeout_ms=%d",
                ctx->fd, nfds, timeout_ms);
        return stcp_poll_offload(fds, nfds, timeout_ms);
    }

    case ZFD_IOCTL_SET_LOCK:
        ctx->fd_lock = va_arg(args, struct k_mutex *);
        return 0;

    default:
        STCPPOLL_WRN("STCPPOLL unsupported ioctl fd=%d request=0x%x", ctx->fd,
                request);
        return -EOPNOTSUPP;
    }
}

static int stcp_bind(void *obj, const struct sockaddr *addr, socklen_t addrlen)
{
    struct stcp_ctx *ctx = obj;
    const struct sockaddr_in *sin = (const struct sockaddr_in *)addr;
    if (!ctx || !addr || addrlen < sizeof(*sin)) { errno = EINVAL; return -1; }
    if (zsock_bind(ctx->carrier_fd, addr, addrlen) < 0) return -1;
#ifdef CONFIG_STCP_RUST_CORE
    if (rust_errno(stcp_rust_bind(ctx->rust_ctx, sin->sin_addr.s_addr, sin->sin_port)) < 0) return -1;
#endif
    memcpy(&ctx->local, addr, sizeof(ctx->local));
    ctx->state = STCP_BOUND;
    return 0;
}

static int stcp_build_carrier_peer(const struct sockaddr *addr,
                                   socklen_t addrlen,
                                   struct sockaddr_in *carrier_peer)
{
    const struct sockaddr_in *stcp_peer;

    if (!addr || !carrier_peer || addrlen < sizeof(struct sockaddr_in)) {
        errno = EINVAL;
        return -1;
    }

    /*
     * The public AF_STCP socket still receives an IPv4 sockaddr_in from the
     * application. Never pass that object directly to the carrier socket:
     * build a separate AF_INET sockaddr_in so the W5500 offload sees only
     * the native IPv4 family, port and address.
     */
    stcp_peer = (const struct sockaddr_in *)addr;
    memset(carrier_peer, 0, sizeof(*carrier_peer));
    carrier_peer->sin_family = AF_INET;
    carrier_peer->sin_port = stcp_peer->sin_port;
    carrier_peer->sin_addr.s_addr = stcp_peer->sin_addr.s_addr;

    if (carrier_peer->sin_port == 0 ||
        carrier_peer->sin_addr.s_addr == INADDR_ANY) {
        errno = EDESTADDRREQ;
        return -1;
    }

    return 0;
}

static int stcp_connect(void *obj, const struct sockaddr *addr, socklen_t addrlen)
{
    struct stcp_ctx *ctx = obj;
    const struct sockaddr_in *peer = (const struct sockaddr_in *)addr;
    struct sockaddr_in carrier_peer;
    int rc;

    if (!ctx || !addr) {
        errno = EINVAL;
        return -1;
    }

    if (stcp_build_carrier_peer(addr, addrlen, &carrier_peer) < 0) {
        LOG_ERR("carrier peer conversion failed: source_family=%d source_len=%u errno=%d",
                addr ? addr->sa_family : -1,
                (unsigned int)addrlen, errno);
        return -1;
    }

    if (ctx->closing) { errno = EBADF; return -1; }
    if (ctx->state == STCP_CONNECTED) { errno = EISCONN; return -1; }
    if (ctx->state == STCP_CONNECTING) { errno = EALREADY; return -1; }
    if (ctx->state != STCP_CREATED && ctx->state != STCP_BOUND) {
        errno = ctx->last_error ? ctx->last_error : EINVAL;
        return -1;
    }

    ctx->last_error = 0;
    ctx->state = STCP_CONNECTING;
    rc = zsock_connect(ctx->carrier_fd,
                       (const struct sockaddr *)&carrier_peer,
                       sizeof(carrier_peer));
    if (rc < 0) {
        int error = errno ? errno : EIO;
        if (error != EINPROGRESS && error != EALREADY) {
            rc = -error;
            goto connect_failed;
        }
        /* A pending native connect is not an established carrier.
         * Complete it exactly once before entering the Rust handshake. */
        rc = stcp_carrier_wait_connected(ctx->carrier_fd,
                                         CONFIG_STCP_CONNECT_TIMEOUT_MS);
        if (rc < 0) goto connect_failed;
    }
#ifdef CONFIG_STCP_RUST_CORE
    rc = stcp_rust_connect(ctx->rust_ctx, peer->sin_addr.s_addr,
                           peer->sin_port, 0);
    if (rc < 0) goto connect_failed;
    rc = stcp_rust_rx_start(ctx);
    if (rc < 0) goto connect_failed;
    STCP_HANDSHAKE_INF("Rust STCP handshake start fd=%d rust_ctx=%p", ctx->fd, ctx->rust_ctx);
    rc = stcp_hndl_handshake(ctx);
    if (rc < 0) goto connect_failed;
    rc = wait_rust_ready(ctx, CONFIG_STCP_CONNECT_TIMEOUT_MS);
    if (rc < 0) {
        LOG_ERR("Rust STCP handshake failed rc=%d", rc);
        goto connect_failed;
    }
    STCP_HANDSHAKE_INF("Rust STCP handshake complete fd=%d", ctx->fd);
#endif
    if (ctx->state == STCP_CLOSED) {
        rc = -(ctx->last_error ? ctx->last_error : ECONNRESET);
        goto connect_failed;
    }
    memcpy(&ctx->peer, &carrier_peer, sizeof(ctx->peer));
    ctx->state = STCP_CONNECTED;
    return 0;

connect_failed:
    /* Neither the native socket nor the Rust session can be assumed fresh.
     * Require close/recreate rather than replaying a partially sent handshake. */
    ctx->last_error = rc < 0 ? -rc : EIO;
    ctx->state = STCP_CLOSED;
    errno = ctx->last_error;
    return -1;
}

static int stcp_listen(void *obj, int backlog)
{
    struct stcp_ctx *ctx = obj;
    if (zsock_listen(ctx->carrier_fd, backlog) < 0) return -1;
#ifdef CONFIG_STCP_RUST_CORE
    if (rust_errno(stcp_rust_listen(ctx->rust_ctx, backlog)) < 0) return -1;
#endif
    ctx->state = STCP_LISTENING;
    return 0;
}

static void stcp_poll_fd_diagnostic(int fd, struct stcp_ctx *expected_ctx,
                                    const char *origin);

static int stcp_accept(void *obj, struct sockaddr *addr, socklen_t *addrlen)
{
    /* Phase 1 keeps server-side accept on the existing C carrier path.
     * Client connect/send/recv already use the shared Raspberry Rust core. */
    struct stcp_ctx *listener = obj;
    int cfd = zsock_accept(listener->carrier_fd, addr, addrlen);
    if (cfd < 0) return -1;
    struct stcp_ctx *child = stcp_ctx_alloc();
    if (!child) { zsock_close(cfd); errno = ENOMEM; return -1; }
    int fd = zvfs_reserve_fd();
    if (fd < 0) { zsock_close(cfd); stcp_ctx_free(child); return -1; }
    child->fd = fd; child->carrier_fd = cfd;
    child->socket_type = listener->socket_type;
    child->protocol = listener->protocol;
    child->state = STCP_CONNECTED;
    extern const struct socket_op_vtable stcp_vtable;
    zvfs_finalize_typed_fd(fd, child, &stcp_vtable.fd_vtable, ZVFS_MODE_IFSOCK);
    stcp_poll_fd_diagnostic(fd, child, "accept");
    return fd;
}

static ssize_t stcp_sendto(void *obj, const void *buf, size_t len, int flags,
                           const struct sockaddr *dst, socklen_t dstlen)
{
    struct stcp_ctx *ctx = obj;

#ifdef CONFIG_STCP_RUST_CORE
    ARG_UNUSED(dst);
    ARG_UNUSED(dstlen);
    return stcp_send_common(ctx, buf, len, flags);
#else
    return dst ? zsock_sendto(ctx->carrier_fd, buf, len, flags, dst, dstlen)
               : zsock_send(ctx->carrier_fd, buf, len, flags);
#endif
}

static ssize_t stcp_recvfrom(void *obj, void *buf, size_t len, int flags,
                             struct sockaddr *src, socklen_t *srclen)
{
    struct stcp_ctx *ctx = obj;

#ifdef CONFIG_STCP_RUST_CORE
    ARG_UNUSED(src);
    ARG_UNUSED(srclen);
    return stcp_recv_common(ctx, buf, len, flags);
#else
    return src ? zsock_recvfrom(ctx->carrier_fd, buf, len, flags, src, srclen)
               : zsock_recv(ctx->carrier_fd, buf, len, flags);
#endif
}

static int stcp_shutdown(void *obj, int how)
{
    struct stcp_ctx *ctx = obj;

    if (how == ZSOCK_SHUT_RD || how == ZSOCK_SHUT_RDWR) {
        ctx->read_shutdown = true;
    }
    if (how == ZSOCK_SHUT_WR || how == ZSOCK_SHUT_RDWR) {
        ctx->write_shutdown = true;
    }
#ifdef CONFIG_STCP_RUST_CORE
    int shutdown_rc = stcp_rust_shutdown(ctx->rust_ctx, how);
    k_sem_give(&ctx->rust_event);
    int carrier_rc = zsock_shutdown(ctx->carrier_fd, how);
    if (shutdown_rc < 0) {
        return rust_errno(shutdown_rc);
    }
    return carrier_rc;
#else
    return zsock_shutdown(ctx->carrier_fd, how);
#endif
}
/* Reserved STCP socket option namespace for compression benchmarking.
 * No compression implementation is wired into this Zephyr Rust core yet.
 * Fail explicitly rather than silently forwarding an STCP option to TCP/UDP.
 */
#define STCP_SOL_PROTOCOL 253
#define STCP_SO_COMPRESSION_LEVEL 1

static int stcp_getsockopt(void *obj,int level,int optname,void *optval,socklen_t *optlen)
{
    struct stcp_ctx *ctx = obj;
#ifdef CONFIG_STCP_RUST_CORE
    if (level == SOL_SOCKET && optname == SO_RCVTIMEO)
        return stcp_recv_timeout_get(ctx, optval, optlen);
    if (level == SOL_SOCKET && optname == SO_SNDTIMEO)
        return stcp_send_timeout_get(ctx, optval, optlen);
#endif
#ifdef CONFIG_STCP_RUST_CORE
    if ((level == STCP_SOL_PROTOCOL || level == 45) &&
        (optname == STCP_SO_HNDL || optname == STCP_SO_HNDL_STATS)) {
        size_t size = optname == STCP_SO_HNDL ? sizeof(int) : sizeof(struct stcp_hndl_stats);
        if (!optval || !optlen || *optlen < size) { errno = EINVAL; return -1; }
        k_spinlock_key_t key = k_spin_lock(&ctx->hndl_lock);
        if (optname == STCP_SO_HNDL) {
            int value = ctx->hndl_enabled;
            memcpy(optval, &value, size);
        } else {
            memcpy(optval, &ctx->hndl_stats, size);
        }
        k_spin_unlock(&ctx->hndl_lock, key);
        *optlen = size;
        return 0;
    }
#endif
    if (level == STCP_SOL_PROTOCOL) {
        errno = (optname == STCP_SO_COMPRESSION_LEVEL) ? ENOTSUP : ENOPROTOOPT;
        return -1;
    }
    return zsock_getsockopt(ctx->carrier_fd, level, optname, optval, optlen);
}
static int stcp_setsockopt(void *obj,int level,int optname,const void *optval,socklen_t optlen)
{
    struct stcp_ctx *ctx = obj;
#ifdef CONFIG_STCP_RUST_CORE
    if (level == SOL_SOCKET && optname == SO_RCVTIMEO)
        return stcp_recv_timeout_set(ctx, optval, optlen);
    if (level == SOL_SOCKET && optname == SO_SNDTIMEO)
        return stcp_send_timeout_set(ctx, optval, optlen);
#endif
#ifdef CONFIG_STCP_RUST_CORE
    if ((level == STCP_SOL_PROTOCOL || level == 45) && optname == STCP_SO_HNDL) {
        int value;
        if (!optval || optlen != sizeof(value)) { errno = EINVAL; return -1; }
        memcpy(&value, optval, sizeof(value));
        if (value != 0 && value != 1) { errno = EINVAL; return -1; }
        k_spinlock_key_t key = k_spin_lock(&ctx->hndl_lock);
        ctx->hndl_enabled = value != 0;
        k_spin_unlock(&ctx->hndl_lock, key);
        return 0;
    }
#endif
    if (level == STCP_SOL_PROTOCOL) {
        if (optname != STCP_SO_COMPRESSION_LEVEL) {
            errno = ENOPROTOOPT;
            return -1;
        }
        if (!optval || optlen != sizeof(int)) {
            errno = EINVAL;
            return -1;
        }
        const int compression_level = *(const int *)optval;
        if (compression_level < -1 || compression_level > 5) {
            errno = EINVAL;
            return -1;
        }
        /* Set before handshake; Rust checks peer capability before TX. */
#ifdef CONFIG_STCP_RUST_CORE
        int rc = stcp_rust_set_compression_level(ctx->rust_ctx, compression_level);
        if (rc != 0) { errno = rc; return -1; }
        return 0;
#else
        errno = ENOTSUP;
        return -1;
#endif
    }
    return zsock_setsockopt(ctx->carrier_fd, level, optname, optval, optlen);
}
static int stcp_getpeername(void *obj, struct sockaddr *addr, socklen_t *len)
{ return zsock_getpeername(((struct stcp_ctx *)obj)->carrier_fd,addr,len); }
static int stcp_getsockname(void *obj, struct sockaddr *addr, socklen_t *len)
{ return zsock_getsockname(((struct stcp_ctx *)obj)->carrier_fd,addr,len); }

const struct socket_op_vtable stcp_vtable = {
    .fd_vtable = { .read = stcp_read, .write = stcp_write, .close = stcp_close, .ioctl = stcp_ioctl },
    .bind = stcp_bind, .connect = stcp_connect, .listen = stcp_listen, .accept = stcp_accept,
    .sendto = stcp_sendto, .recvfrom = stcp_recvfrom, .shutdown = stcp_shutdown,
    .getsockopt = stcp_getsockopt, .setsockopt = stcp_setsockopt,
    .getpeername = stcp_getpeername, .getsockname = stcp_getsockname,
};

/*
 * One-shot fd-table diagnostic used while bringing up AF_STCP poll support.
 * This verifies the exact object/vtable stored by zvfs_finalize_typed_fd(),
 * then directly invokes POLL_PREPARE through the vtable Zephyr will use.
 */
static void stcp_poll_fd_diagnostic(int fd, struct stcp_ctx *expected_ctx,
                                    const char *origin)
{
    const struct fd_op_vtable *actual_vtable = NULL;
    const struct fd_op_vtable *expected_vtable = &stcp_vtable.fd_vtable;
    struct k_mutex *fd_lock = NULL;
    struct zvfs_pollfd pfd = {
        .fd = fd,
        .events = ZVFS_POLLOUT,
        .revents = 0,
    };
    struct k_poll_event events[1];
    struct k_poll_event *pev = events;
    struct k_poll_event *pev_end = events + ARRAY_SIZE(events);
    void *actual_obj;
    int rc;
    int saved_errno;

    errno = 0;
    actual_obj = zvfs_get_fd_obj_and_vtable(fd, &actual_vtable, &fd_lock);
    saved_errno = errno;

    STCPPOLL_INF("STCPPOLL FD CHECK origin=%s fd=%d obj=%p expected_obj=%p "
                 "vtable=%p expected_vtable=%p ioctl=%p expected_ioctl=%p "
                 "lock=%p errno=%d",
                 origin, fd, actual_obj, expected_ctx,
                 actual_vtable, expected_vtable,
                 actual_vtable ? actual_vtable->ioctl : NULL,
                 expected_vtable->ioctl, fd_lock, saved_errno);

    if (actual_obj == NULL || actual_vtable == NULL ||
        actual_vtable->ioctl == NULL) {
        STCPPOLL_ERR("STCPPOLL FD CHECK invalid origin=%s fd=%d", origin, fd);
        return;
    }

    errno = 0;
    rc = zvfs_fdtable_call_ioctl(actual_vtable, actual_obj,
                                 ZFD_IOCTL_POLL_PREPARE,
                                 &pfd, &pev, pev_end);
    saved_errno = errno;

    STCPPOLL_INF("STCPPOLL DIRECT PREPARE origin=%s fd=%d rc=%d errno=%d "
                 "events_used=%d revents=0x%x",
                 origin, fd, rc, saved_errno,
                 (int)(pev - events), pfd.revents);

    if (actual_obj != expected_ctx) {
        STCPPOLL_ERR("STCPPOLL FD OBJ MISMATCH origin=%s fd=%d", origin, fd);
    }
    if (actual_vtable != expected_vtable) {
        STCPPOLL_ERR("STCPPOLL FD VTABLE MISMATCH origin=%s fd=%d", origin, fd);
    }
    if (actual_vtable->ioctl != stcp_ioctl) {
        STCPPOLL_ERR("STCPPOLL FD IOCTL MISMATCH origin=%s fd=%d", origin, fd);
    }
    if (rc != -EXDEV) {
        STCPPOLL_ERR("STCPPOLL DIRECT PREPARE unexpected origin=%s fd=%d rc=%d",
                     origin, fd, rc);
    }
}

static bool stcp_supported(int family, int type, int protocol)
{
    return family == AF_STCP && (type == SOCK_STREAM || type == SOCK_DGRAM) &&
           (protocol == 0 || protocol == IPPROTO_STCP);
}

static int stcp_socket(int family, int type, int protocol)
{
    struct stcp_ctx *ctx;
    int fd;
    int rc;
    ARG_UNUSED(family);
    if (protocol == 0) protocol = IPPROTO_STCP;
#ifdef CONFIG_STCP_RUST_CORE
    extern void stcp_memory_snapshot(const char *stage, size_t requested);
    extern unsigned int stcp_rust_build_id(void);
    printk("STCP_BUILD c=full-duplex-wait-20261011 rust=%08x source=%s\n",
           stcp_rust_build_id(), __FILE__);
    stcp_memory_snapshot("socket-start", 0);
#endif
    ctx = stcp_ctx_alloc();
    if (!ctx) { errno = ENOMEM; printk("STCP_DIAG socket-failed stage=ctx errno=%d\n", errno); return -1; }
    errno = 0;
    ctx->carrier_fd = stcp_carrier_open(type);
    if (ctx->carrier_fd < 0) {
        int saved_errno = errno;
        printk("STCP_DIAG socket-failed stage=carrier errno=%d\n", saved_errno);
        LOG_ERR("carrier socket creation failed: type=%d errno=%d",
                type, saved_errno);
        stcp_ctx_free(ctx);
        errno = saved_errno;
        return -1;
    }
    STCP_SOCKET_INF("carrier socket ready: type=%d carrier_fd=%d",
            type, ctx->carrier_fd);
#ifdef CONFIG_STCP_RUST_CORE
    rc = stcp_rust_create(IPPROTO_STCP, type, &ctx->rust_ctx);
    if (rc < 0) {
        printk("STCP_DIAG socket-failed stage=rust-create rc=%d\n", rc);
        zsock_close(ctx->carrier_fd); stcp_ctx_free(ctx); errno = -rc; return -1;
    }
    stcp_rust_set_owner(ctx->rust_ctx, ctx);
    stcp_rust_set_carrier(ctx->rust_ctx, ctx);
#endif
    fd = zvfs_reserve_fd();
    if (fd < 0) {
        int saved_errno = errno;
        printk("STCP_DIAG socket-failed stage=fd-reserve errno=%d\n", saved_errno);
        stcp_close(ctx); errno = saved_errno; return -1;
    }
    ctx->fd = fd; ctx->socket_type = type; ctx->protocol = protocol;
    zvfs_finalize_typed_fd(fd, ctx, &stcp_vtable.fd_vtable, ZVFS_MODE_IFSOCK);
    stcp_poll_fd_diagnostic(fd, ctx, "socket");
    STCP_SOCKET_INF("STCP fd=%d type=%d protocol=%d carrier_fd=%d rust=%p",
            fd, type, protocol, ctx->carrier_fd,
#ifdef CONFIG_STCP_RUST_CORE
            ctx->rust_ctx
#else
            NULL
#endif
    );
    return fd;
}
NET_SOCKET_OFFLOAD_REGISTER(stcp, CONFIG_STCP_SOCKET_PRIORITY, AF_STCP, stcp_supported, stcp_socket);
