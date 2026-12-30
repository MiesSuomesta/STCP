#include <linux/errno.h>
#include <linux/atomic.h>
#include <linux/ktime.h>
#include <linux/fcntl.h>
#include <linux/in.h>
#include <linux/jiffies.h>
#include <linux/log2.h>
#include <linux/mm.h>
#include <linux/module.h>
#include <linux/net.h>
#include <linux/poll.h>
#include <linux/slab.h>
#include <linux/socket.h>
#include <linux/sockptr.h>
#include <linux/uio.h>
#include <linux/uaccess.h>

#include <net/sock.h>

#include "stcp.h"
#include "stcp_kernel_compat.h"
#include "stcp_carrier.h"
#include "stcp_proto.h"
#include "stcp_rust_ffi.h"
#include "stcp_socket.h"
#include "stcp_users.h"

/* Additive Rust snapshot ABI; kept local because the supplied module archive
 * does not include the shared stcp_rust_ffi.h header. */
extern int stcp_rust_peer_public_key_ready(void *ctx);

#define STCP_IO_BUFFER_MAX (2 * 1024 * 1024)
static unsigned int connect_timeout_ms = 18000000;
module_param(connect_timeout_ms, uint, 0644);
MODULE_PARM_DESC(connect_timeout_ms, "STCP connect and handshake timeout in milliseconds");
static unsigned int send_ready_timeout_ms = 18000000;
module_param(send_ready_timeout_ms, uint, 0644);
MODULE_PARM_DESC(send_ready_timeout_ms, "STCP send readiness timeout in milliseconds");
#define STCP_CLOSE_DRAIN_TIMEOUT_MS 750
#define STCP_CLOSE_FIN_TIMEOUT_MS 1250

static unsigned int close_drain_timeout_ms = STCP_CLOSE_DRAIN_TIMEOUT_MS;
static unsigned int close_fin_timeout_ms = STCP_CLOSE_FIN_TIMEOUT_MS;
module_param(close_drain_timeout_ms, uint, 0644);
module_param(close_fin_timeout_ms, uint, 0644);
MODULE_PARM_DESC(close_drain_timeout_ms, "TCP close drain wait in ms (effective range 1..600000)");
MODULE_PARM_DESC(close_fin_timeout_ms, "TCP FIN ACK wait in ms (effective range 1..600000)");

static int stcp_refresh_auto_compression_level(struct stcp_sock *ssk)
{
	u32 level;
	int ret;

	if (!ssk->compression_level_is_default)
		return 0;

	level = stcp_compression_get_default_compression_level();
	if (level == ssk->compression_level)
		return 0;

	ret = stcp_rust_set_compression_level(ssk->rust_ctx, level);
	if (ret)
		return ret;

	ssk->compression_level = level;
	return 0;
}

/* Opt-in diagnostics for socket lifetime and recvmsg investigations. */
static bool stcp_lifetime_debug;
module_param_named(lifetime_debug, stcp_lifetime_debug, bool, 0600);
MODULE_PARM_DESC(lifetime_debug, "Enable STCP socket lifetime diagnostics");

/*
 * Crash-debug instrumentation for the socket lifetime / LSM recvmsg race.
 *
 * security_socket_recvmsg() is called before ->recvmsg(), so a crash inside
 * AppArmor can happen before stcp_recvmsg() gets control.  The release trace
 * is therefore intentionally detailed: it records exactly when sock->sk is
 * detached and what STCP state still exists at that moment.
 */
static void stcp_debug_socket_state(const char *where, struct socket *sock)
{
    struct sock *sk;
    struct stcp_sock *ssk;
    void *security = NULL;

    if (!sock) {
        no_printk("stcp-debug: %s sock=NULL pid=%d comm=%s\n",
               where, current->pid, current->comm);
        return;
    }

    sk = READ_ONCE(sock->sk);
    if (!sk) {
        no_printk("stcp-debug: %s sock=%px sk=NULL sock_state=%d pid=%d comm=%s\n",
               where, sock, READ_ONCE(sock->state), current->pid, current->comm);
        return;
    }

    ssk = stcp_sk(sk);
#ifdef CONFIG_SECURITY
    security = READ_ONCE(sk->sk_security);
#endif

    no_printk("stcp-debug: %s sock=%px sk=%px ssk=%px sk_security=%px "
           "sock_state=%d sk_state=%u ctx=%px carrier=%px "
           "txbuf=%px rxbuf=%px pid=%d comm=%s\n",
           where,
           sock,
           sk,
           ssk,
           security,
           READ_ONCE(sock->state),
           READ_ONCE(sk->sk_state),
           READ_ONCE(ssk->rust_ctx),
           READ_ONCE(ssk->carrier),
           READ_ONCE(ssk->tx_buffer),
           READ_ONCE(ssk->rx_buffer),
           current->pid,
           current->comm);
}

static int stcp_getname(
	struct socket *sock,
	struct sockaddr *uaddr,
	int peer
)
{
	struct stcp_sock *ssk;
	struct sockaddr_in *sin = (struct sockaddr_in *)uaddr;
	u32 local_addr = 0, peer_addr = 0;
	u16 local_port = 0, peer_port = 0;
	int ret;

	if (!sock || !sock->sk || !uaddr)
		return -EINVAL;

	ssk = stcp_sk(sock->sk);

	memset(sin, 0, sizeof(*sin));
	sin->sin_family = AF_INET;

	/*
	 * Connected sockets have a carrier with the real transport
	 * endpoints.  STCP userspace address ABI is sockaddr_in/AF_INET
	 * even though the socket itself is PF_STCP.
	 */
	if (ssk->carrier) {
		ret = stcp_carrier_get_endpoints(
			ssk->carrier,
			&local_addr, &local_port,
			&peer_addr, &peer_port
		);
		if (!ret) {
			if (peer) {
				sin->sin_addr.s_addr = peer_addr;
				sin->sin_port = peer_port;
			} else {
				sin->sin_addr.s_addr = local_addr;
				sin->sin_port = local_port;
			}

			pr_debug(
				"stcp: getname peer=%d addr=%pI4 port=%u\n",
				peer,
				&sin->sin_addr.s_addr,
				ntohs(sin->sin_port)
			);
			return sizeof(*sin);
		}

		/*
		 * getpeername() requires a connected endpoint.  Do not
		 * manufacture a peer address if the carrier has none.
		 */
		if (peer)
			return ret;
	}

	/*
	 * Listener/unconnected local endpoint.
	 *
	 * If the Rust context owns the bound address instead of the carrier,
	 * use the existing bound-address accessor here. Do not invent one.
	 */
	if (peer)
		return -ENOTCONN;

	return -ENOTCONN;
}

/*
 * Multi-megabyte kmalloc() allocations require physically contiguous pages
 * and become unreliable on fragmented/KASAN kernels.  Grow each per-socket
 * scratch buffer only to the amount actually needed and use kvmalloc(), which
 * can transparently fall back to virtually contiguous memory.
 *
 * Caller must hold the corresponding tx_lock/rx_lock.
 */
static int stcp_ensure_io_buffer(
	u8 **buffer,
	size_t *capacity,
	size_t needed
)
{
	u8 *new_buffer;

	if (*buffer && *capacity >= needed)
		return 0;

	/* Grow geometrically to avoid repeated realloc/copy cycles as applications
	 * move from smoke-test sized I/O to multi-megabyte throughput buffers. */
	needed = roundup_pow_of_two(max_t(size_t, needed, PAGE_SIZE));
	needed = min_t(size_t, needed, STCP_IO_BUFFER_MAX);

	new_buffer = kvmalloc(needed, GFP_KERNEL | __GFP_NOWARN);
	if (!new_buffer)
		return -ENOMEM;

	if (*buffer)
		kvfree_sensitive(*buffer, *capacity);

	*buffer = new_buffer;
	*capacity = needed;
	return 0;
}

static int stcp_release(struct socket *sock)
{
	struct stcp_carrier *carrier;
	struct stcp_sock *ssk;
	struct sock *sk;
	void *rust_ctx;
	struct stcp_reliability_stats stats;
	u64 lifetime_id;
	int retransmit_callbacks;
	u8 *tx_buffer;
	u8 *rx_buffer;
	size_t tx_buffer_size;
	size_t rx_buffer_size;

	stcp_debug_socket_state("release-enter", sock);

	if (!sock)
		return -EINVAL;

	sk = READ_ONCE(sock->sk);
	if (!sk) {
		no_printk("stcp-debug: release-no-sk sock=%px pid=%d comm=%s\n",
		       sock, current->pid, current->comm);
		return 0;
	}

	ssk = stcp_sk(sk);
	spin_lock(&ssk->retransmit_lock);
	if (xchg(&ssk->teardown_started, true))
		pr_err("STCP-LIFETIME-BUG: duplicate/concurrent release id=%llu sock=%px sk=%px ssk=%px pid=%d comm=%s\n",
		       READ_ONCE(ssk->lifetime_id), sock, sk, ssk, current->pid, current->comm);
	spin_unlock(&ssk->retransmit_lock);
	no_printk("stcp-lifetime: RELEASE-MARK id=%llu sock=%px sk=%px ssk=%px ctx=%px carrier=%px retx_active=%d retx_pending=%d pid=%d comm=%s\n",
	       READ_ONCE(ssk->lifetime_id), sock, sk, ssk,
	       READ_ONCE(ssk->rust_ctx), READ_ONCE(ssk->carrier),
	       atomic_read(&ssk->retransmit_callbacks),
	       delayed_work_pending(&ssk->retransmit_work),
	       current->pid, current->comm);
	stcp_debug_socket_state("release-before-unregister", sock);

	/* Remove it from /proc/stcp/users before freeing the socket. */
	stcp_user_unregister(ssk);

	/*
	 * Keep sock->sk attached while STCP teardown is still in progress.
	 * Generic socket/LSM hooks may still observe this socket concurrently, so
	 * detaching it here creates a long NULL window during graceful close.
	 * The final detach is done below, after sk_common_release(), matching the
	 * ordering used by the normal INET release path.
	 */
	stcp_debug_socket_state("release-sk-kept-attached", sock);

	no_printk("stcp-debug: release-stop-retransmit sk=%px ssk=%px ctx=%px carrier=%px\n",
	       sk, ssk, READ_ONCE(ssk->rust_ctx), READ_ONCE(ssk->carrier));
	stcp_stop_retransmit_work(ssk);

	/*
	 * Send protocol CLOSE before detaching the Rust context or stopping the
	 * carrier.  close(fd) normally reaches .release directly without an
	 * explicit shutdown(2), so omitting this leaves the accepted peer blocked
	 * in recv() forever and leaks churn handlers/file descriptors.
	 *
	 * shutdown() is idempotent in Rust: if userspace already called it, this
	 * becomes a no-op.  The carrier is still fully alive here, therefore the
	 * CLOSE frame can be queued synchronously before teardown begins.
	 */
	if (READ_ONCE(ssk->rust_ctx)) {
		int carrier_error = READ_ONCE(ssk->carrier)
			? stcp_carrier_last_error(READ_ONCE(ssk->carrier)) : 0;

		if (!carrier_error) {
			pr_debug("stcp-xconnect: REL01 protocol-close-send id=%llu ctx=%px carrier=%px\n",
				 READ_ONCE(ssk->lifetime_id), READ_ONCE(ssk->rust_ctx),
				 READ_ONCE(ssk->carrier));
			stcp_rust_shutdown(READ_ONCE(ssk->rust_ctx), SHUT_RDWR);
		} else {
			/* The peer has already reset/closed the TCP carrier.  Sending the
			 * STCP CLOSE frame only re-enters a dead transport during release.
			 * Rust final release below still performs local state teardown. */
			pr_debug("stcp-xconnect: REL01 protocol-close-skip id=%llu ctx=%px carrier=%px terminal=%d\n",
				 READ_ONCE(ssk->lifetime_id), READ_ONCE(ssk->rust_ctx),
				 READ_ONCE(ssk->carrier), carrier_error);
		}
	}

	/*
	 * Keep the TCP carrier alive long enough for queued STCP data and the
	 * protocol CLOSE frame to leave the write queue.  Then perform SHUT_WR and
	 * wait a bounded time for the peer to acknowledge FIN.  This prevents
	 * churn runs from accumulating sockets in FIN-WAIT-1 while still keeping
	 * close latency bounded when a peer disappears.
	 *
	 * UDP has its own reliability/teardown path and is intentionally skipped.
	 */
	if (READ_ONCE(ssk->carrier))
		stcp_carrier_graceful_close(
			READ_ONCE(ssk->carrier),
			clamp_t(unsigned int, READ_ONCE(close_drain_timeout_ms), 1, 600000),
			clamp_t(unsigned int, READ_ONCE(close_fin_timeout_ms), 1, 600000)
		);

	/* Detach pointers exactly once, including concurrent error teardown. */
	no_printk("stcp-debug: release-before-xchg sk=%px ssk=%px ctx=%px carrier=%px\n",
	       sk, ssk, READ_ONCE(ssk->rust_ctx), READ_ONCE(ssk->carrier));
	rust_ctx = xchg(&ssk->rust_ctx, NULL);
	carrier = xchg(&ssk->carrier, NULL);
	no_printk("stcp-debug: release-after-xchg sk=%px ssk=%px old_ctx=%px old_carrier=%px "
	       "ctx_now=%px carrier_now=%px\n",
	       sk, ssk, rust_ctx, carrier,
	       READ_ONCE(ssk->rust_ctx), READ_ONCE(ssk->carrier));

	if (rust_ctx &&
	    stcp_rust_get_reliability_stats(rust_ctx, &stats) == 0 &&
	    stats.sent_frames) {
		pr_debug(
			"stcp: reliability srtt=%ums rttvar=%ums rto=%ums "
			"sent=%llu acked=%llu retx=%llu dup=%llu reorder=%llu "
			"timeouts=%llu samples=%llu\n",
			stats.srtt_ms,
			stats.rttvar_ms,
			stats.rto_ms,
			stats.sent_frames,
			stats.acknowledged_frames,
			stats.retransmitted_frames,
			stats.duplicate_frames,
			stats.reordered_frames,
			stats.timeout_failures,
			stats.rtt_samples
		);
	}

	/* Join root RX first; for UDP children drain shared-root demux
	 * references before invalidating their carrier or owner. */
	if (WARN_ON_ONCE(!stcp_carrier_quiesce(carrier)))
		return -EDEADLK;
	if (rust_ctx) {
		stcp_rust_quiesce_rx(rust_ctx);
		stcp_rust_set_owner(rust_ctx, NULL);
		stcp_rust_set_carrier(rust_ctx, NULL);
	}
	if (carrier)
		stcp_carrier_destroy(carrier);

	if (rust_ctx)
		stcp_rust_release(rust_ctx);

	tx_buffer = xchg(&ssk->tx_buffer, NULL);
	tx_buffer_size = xchg(&ssk->tx_buffer_size, 0);
	rx_buffer = xchg(&ssk->rx_buffer, NULL);
	rx_buffer_size = xchg(&ssk->rx_buffer_size, 0);
	if (tx_buffer)
		kvfree_sensitive(tx_buffer, tx_buffer_size);
	if (rx_buffer)
		kvfree_sensitive(rx_buffer, rx_buffer_size);

	wake_up_interruptible_all(&ssk->accept_wq);
	wake_up_interruptible_all(&ssk->recv_wq);

	/*
	 * sk_common_release() may drop the final reference to @sk and free the
	 * containing struct stcp_sock.  Snapshot diagnostic fields before that
	 * point; nothing after sk_common_release() may dereference sk/ssk.
	 */
	lifetime_id = READ_ONCE(ssk->lifetime_id);
	retransmit_callbacks = atomic_read(&ssk->retransmit_callbacks);

	no_printk("stcp-debug: release-before-sock-orphan sock=%px sk=%px ssk=%px pid=%d comm=%s\n",
	       sock, sk, ssk, current->pid, current->comm);
	sock_orphan(sk);
	no_printk("stcp-debug: release-before-sk-common-release sock=%px sk=%px ssk=%px\n",
	       sock, sk, ssk);
	sk_common_release(sk);

	/*
	 * STCP teardown is now complete.  Only at this point detach the VFS socket
	 * from the protocol sock.  __sock_release() also clears this field after
	 * ->release() returns, so this assignment is intentionally idempotent.
	 */
	no_printk("stcp-debug: release-before-final-sk-null sock=%px old_sk=%px pid=%d comm=%s\n",
	       sock, sk, current->pid, current->comm);
	WRITE_ONCE(sock->sk, NULL);
	no_printk("stcp-debug: release-after-final-sk-null sock=%px old_sk=%px pid=%d comm=%s\n",
	       sock, sk, current->pid, current->comm);

	no_printk("stcp-lifetime: RELEASE-EXIT id=%llu sock=%px old_sk=%px retx_active=%d pid=%d comm=%s\n",
	       lifetime_id, sock, sk, retransmit_callbacks,
	       current->pid, current->comm);
	no_printk("stcp-debug: release-exit sock=%px old_sk=%px pid=%d comm=%s\n",
	       sock, sk, current->pid, current->comm);

	return 0;
}

static int stcp_bind(
	struct socket *sock,
	stcp_bind_sockaddr_t *addr,
	int addr_len
)
{
	struct sockaddr_in *sin;
	struct stcp_sock *ssk;
	int ret;

	if (!sock || !sock->sk || !addr)
		return -EINVAL;

	if (addr_len < sizeof(*sin))
		return -EINVAL;

	sin = (struct sockaddr_in *)addr;
	if (sin->sin_family != AF_INET)
		return -EAFNOSUPPORT;

	ssk = stcp_sk(sock->sk);
	if (!ssk->rust_ctx || !ssk->carrier)
		return -EINVAL;

	ret = stcp_carrier_bind(
		ssk->carrier,
		(__force u32)sin->sin_addr.s_addr,
		(__force u16)sin->sin_port
	);

	if (ret)
		return ret;

	return stcp_rust_bind(
		ssk->rust_ctx,
		(__force u32)sin->sin_addr.s_addr,
		(__force u16)sin->sin_port
	);
}

static int stcp_listen(struct socket *sock, int backlog)
{
	struct stcp_sock *ssk;
	int ret;

	if (!sock || !sock->sk)
		return -EINVAL;

	ssk = stcp_sk(sock->sk);
	if (!ssk->rust_ctx || !ssk->carrier)
		return -EINVAL;

	ret = stcp_carrier_listen(
		ssk->carrier,
		backlog
	);

	if (ret)
		return ret;

	return stcp_rust_listen(
		ssk->rust_ctx,
		backlog
	);
}

static int stcp_hndl_handshake(struct stcp_sock *ssk)
{
    atomic64_inc(&ssk->hndl_handshake_calls);
    return stcp_rust_start_handshake(ssk->rust_ctx);
}

static int stcp_route_handshake(struct stcp_sock *ssk)
{
    if (READ_ONCE(ssk->hndl_enabled))
        return stcp_hndl_handshake(ssk);
    atomic64_inc(&ssk->legacy_handshake_calls);
    return stcp_rust_start_handshake(ssk->rust_ctx);
}

static int stcp_connect(
	struct socket *sock,
	stcp_sockaddr_t *addr,
	int addr_len,
	int flags
)
{
	struct sockaddr_in *sin;
	struct stcp_sock *ssk;
	unsigned long now, remaining;
	u32 address;
	u16 port;
	int ret;

	if (!sock || !sock->sk || !addr)
		return -EINVAL;

	if (addr_len < sizeof(*sin))
		return -EINVAL;

	sin = (struct sockaddr_in *)addr;
	if (sin->sin_family != AF_INET)
		return -EAFNOSUPPORT;

	address = (__force u32)sin->sin_addr.s_addr;
	port = (__force u16)sin->sin_port;
	ssk = stcp_sk(sock->sk);

	ret = mutex_lock_interruptible(&ssk->connect_lock);
	if (ret)
		return -ERESTARTSYS;

	if (!ssk->rust_ctx || !ssk->carrier) {
		ret = -EINVAL;
		goto out;
	}

	if (ssk->connect_error) {
		ret = ssk->connect_error;
		goto out;
	}

	if (sock->state == SS_CONNECTED) {
		ret = -EISCONN;
		goto out;
	}

	if (sock->state == SS_CONNECTING) {
		if (ssk->connect_address != address ||
		    ssk->connect_port != port) {
			ret = -EALREADY;
			goto out;
		}

		pr_info("stcp: connect resume ctx=%px\n",
			ssk->rust_ctx);
		goto wait_ready;
	}

	if (sock->state != SS_UNCONNECTED) {
		ret = -EINVAL;
		goto out;
	}

	pr_debug("stcp-xconnect: C01 carrier-connect-enter sk=%px ctx=%px carrier=%px addr=%pI4 port=%u flags=0x%x pid=%d comm=%s\n",
		sock->sk, ssk->rust_ctx, ssk->carrier, &sin->sin_addr.s_addr,
		ntohs(sin->sin_port), flags, current->pid, current->comm);

	ret = stcp_carrier_connect(
		ssk->carrier,
		(__force u32)sin->sin_addr.s_addr,
		(__force u16)sin->sin_port,
		flags
	);

	pr_debug("stcp-xconnect: C02 carrier-connect-exit sk=%px ctx=%px carrier=%px ret=%d\n",
		sock->sk, ssk->rust_ctx, ssk->carrier, ret);
	if (ret) {
		if (ret != -EINPROGRESS && ret != -EALREADY &&
		    ret != -EINTR && ret != -ERESTARTSYS)
			pr_warn_ratelimited("stcp: connect failed stage=carrier ret=%d\n", ret);
		goto out;
	}

	ssk->connect_address = address;
	ssk->connect_port = port;
	sock->state = SS_CONNECTING;


	pr_info("stcp: connect enter sk=%px ctx=%px carrier=%px flags=0x%x\n",
		sock->sk, ssk->rust_ctx, ssk->carrier, flags);

	ret = stcp_rust_connect(
		ssk->rust_ctx,
		(__force u32)sin->sin_addr.s_addr,
		(__force u16)sin->sin_port,
		flags
	);		

	pr_info("stcp: connect rust result ctx=%px ret=%d\n",
		ssk->rust_ctx, ret);
	pr_debug("stcp-xconnect: C03 rust-connect-exit sk=%px ctx=%px carrier=%px ret=%d\n",
		sock->sk, ssk->rust_ctx, ssk->carrier, ret);
	if (ret)
		goto failed;

	/*
	 * The receiver must be running before the handshake can emit frames.
	 * Otherwise the peer may send PublicKey/HandshakeDone and application data
	 * while no carrier RX worker exists, leaving recv() asleep forever.
	 * At this point connect(), carrier attachment and owner setup are complete.
	 */
	pr_debug("stcp-xconnect: C04 rx-start-enter ctx=%px carrier=%px\n",
		ssk->rust_ctx, ssk->carrier);
	ret = stcp_carrier_start_receiver_thread(ssk->carrier);
	pr_debug("stcp-xconnect: C05 rx-start-exit ctx=%px carrier=%px ret=%d\n",
		ssk->rust_ctx, ssk->carrier, ret);
	if (ret)
		goto failed;

	pr_debug("stcp-xconnect: C06 handshake-start-enter ctx=%px carrier=%px\n",
		ssk->rust_ctx, ssk->carrier);
	ret = stcp_route_handshake(ssk);
	pr_debug("stcp-xconnect: C07 handshake-start-exit ctx=%px carrier=%px ret=%d\n",
		ssk->rust_ctx, ssk->carrier, ret);
	if (ret) {
		stcp_carrier_shutdown(ssk->carrier, SHUT_RDWR);
		goto failed;
	}

	/*
	 * connect() must not report success before the cryptographic handshake is
	 * complete.  Returning 0 while can_send()==0 creates a race where the first
	 * userspace send is accepted as a connected socket operation but returns
	 * -EAGAIN, leaving an echo peer blocked in recv().
	 *
	 * The accept side runs independently and carrier RX wakes recv_wq whenever
	 * handshake state changes.  Nonblocking connect keeps normal socket
	 * semantics and reports -EINPROGRESS until poll() observes Ready.
	 */
	pr_debug("stcp-xconnect: C08 retx-start-enter ctx=%px carrier=%px\n",
		ssk->rust_ctx, ssk->carrier);
	stcp_start_retransmit_work(ssk);

	ssk->connect_deadline = jiffies +
		msecs_to_jiffies(READ_ONCE(connect_timeout_ms));

	if (flags & O_NONBLOCK) {
		ret = stcp_carrier_last_error(ssk->carrier);
		if (ret)
			goto failed;

		if (stcp_rust_is_connected(ssk->rust_ctx) > 0)
			goto connected;

		ret = -EINPROGRESS;
		goto out;
	}

wait_ready:
	ret = stcp_rust_rx_terminal_error(ssk->rust_ctx);
	if (!ret)
		ret = stcp_carrier_last_error(ssk->carrier);
	if (ret)
		goto failed;

	if (stcp_rust_is_connected(ssk->rust_ctx) > 0)
		goto connected;

	now = jiffies;
	if (time_after_eq(now, ssk->connect_deadline)) {
		ret = -ETIMEDOUT;
		goto failed;
	}

	if (flags & O_NONBLOCK) {
		ret = -EALREADY;
		goto out;
	}

	remaining = ssk->connect_deadline - now;

	ret = wait_event_interruptible_timeout(
		ssk->recv_wq,
		stcp_rust_is_connected(ssk->rust_ctx) > 0 ||
		stcp_rust_rx_terminal_error(ssk->rust_ctx) != 0 ||
		stcp_carrier_last_error(ssk->carrier) != 0,
		remaining
	);

	if (ret < 0) {
		pr_info("stcp: connect interrupted ctx=%px ret=%d\n",
			ssk->rust_ctx, ret);
		goto out;
	}

	ret = stcp_rust_rx_terminal_error(ssk->rust_ctx);
	if (!ret)
		ret = stcp_carrier_last_error(ssk->carrier);
	if (ret)
		goto failed;

	if (stcp_rust_is_connected(ssk->rust_ctx) <= 0) {
		ret = -ETIMEDOUT;
		goto failed;
	}

connected:
	sock->state = SS_CONNECTED;
	pr_info("stcp: connect handshake complete ctx=%px\n",
		ssk->rust_ctx);
	ret = 0;
	goto out;

failed:
	ssk->connect_error = ret;
	sock->state = SS_DISCONNECTING;
	stcp_carrier_shutdown(ssk->carrier, SHUT_RDWR);
	pr_info("stcp: connect failed ctx=%px ret=%d\n",
		ssk->rust_ctx, ret);

out:
	mutex_unlock(&ssk->connect_lock);
	return ret;
}

static void stcp_accept_cleanup_child(
	struct socket *newsock,
	struct sock *newsk,
	struct stcp_sock *child
)
{
	if (child) {
		stcp_stop_retransmit_work(child);
		if (WARN_ON_ONCE(!stcp_carrier_quiesce(child->carrier)))
			return;
		if (child->rust_ctx) {
			stcp_rust_quiesce_rx(child->rust_ctx);
			stcp_rust_set_owner(child->rust_ctx, NULL);
			stcp_rust_set_carrier(child->rust_ctx, NULL);
		}
		if (child->carrier) {
			stcp_carrier_destroy(child->carrier);
			child->carrier = NULL;
		}
		if (child->rust_ctx) {
			stcp_rust_release(child->rust_ctx);
			child->rust_ctx = NULL;
		}
	}
	if (newsock)
		newsock->sk = NULL;
	if (newsk)
		sk_free(newsk);
}

static int stcp_accept(
	struct socket *sock,
	struct socket *newsock,
	struct proto_accept_arg *arg
)
{
	struct stcp_sock *listener;
	struct stcp_sock *child;
	struct sock *newsk = NULL;
	struct stcp_carrier *accepted_carrier = NULL;
	void *accepted_ctx = NULL;
	u32 local_addr = 0, peer_addr = 0;
	u16 local_port = 0, peer_port = 0;
	bool external_tcp = false;
	int flags = arg ? arg->flags : 0;
	int ret;

	if (!sock || !sock->sk || !newsock)
		return -EINVAL;

	listener = stcp_sk(sock->sk);
	if (!listener->rust_ctx || !listener->carrier)
		return -EINVAL;

	pr_debug("stcp-xconnect: A01 accept-enter listener=%px ctx=%px carrier=%px flags=0x%x newsock=%px\n",
		listener, listener->rust_ctx, listener->carrier, flags, newsock);

	/* Keep the mature Raspberry Pi UDP accept path unchanged. */
	if (stcp_carrier_get_kind(listener->carrier) == STCP_CARRIER_UDP) {
		for (;;) {
			ret = stcp_rust_accept(listener->rust_ctx, &accepted_ctx, flags);
			if (ret != -EAGAIN)
				break;
			if (flags & O_NONBLOCK)
				return -EAGAIN;
			ret = wait_event_interruptible(
				listener->accept_wq,
				stcp_rust_has_accept(listener->rust_ctx) > 0
			);
			if (ret)
				return ret;
		}
		if (ret)
			return ret;
	} else {
		/*
		 * TCP must accept the real carrier first.  A local Linux/Raspberry
		 * client also enqueues a Rust child through the in-kernel listener
		 * registry, while an external Zephyr client cannot.  After accepting
		 * the carrier, briefly give the local path a chance to provide its
		 * already-created child; otherwise create an external server child.
		 */
		pr_debug("stcp-xconnect: A02 kernel-accept-enter listener_carrier=%px\n",
			listener->carrier);
		ret = stcp_carrier_accept_unattached(
			listener->carrier,
			&accepted_carrier,
			flags
		);
		pr_debug("stcp-xconnect: A03 kernel-accept-exit ret=%d accepted_carrier=%px\n",
			ret, accepted_carrier);
		if (ret) {
			if (ret != -EAGAIN && ret != -EINTR && ret != -ERESTARTSYS)
				pr_warn_ratelimited("stcp: accept failed stage=kernel_accept ret=%d\n", ret);
			return ret;
		}

		/* Carrier-backed TCP always owns an independent Rust child. */
        {
            ret = stcp_carrier_get_endpoints(
				accepted_carrier,
				&local_addr, &local_port,
				&peer_addr, &peer_port
			);
			pr_debug("stcp-xconnect: A05 endpoints ret=%d local=%pI4:%u peer=%pI4:%u carrier=%px\n",
				ret, &local_addr, ntohs(local_port), &peer_addr, ntohs(peer_port),
				accepted_carrier);
			if (ret) {
				/*
				 * kernel_accept() can dequeue a TCP child which was
				 * reset before endpoint lookup (notably on delayed
				 * links). ENOTCONN here describes that child, not
				 * the listening socket. Report an aborted accept;
				 * never publish an unconnected STCP socket.
				 */
				int reported = ret == -ENOTCONN ? -ECONNABORTED : ret;

				pr_warn_ratelimited("stcp: accept failed stage=child_endpoints ret=%d reported=%d\n",
					ret, reported);
				stcp_carrier_destroy(accepted_carrier);
				return reported;
			}

			ret = stcp_rust_create_external_tcp_child(
				listener->rust_ctx,
				local_addr, local_port, peer_addr, peer_port,
				&accepted_ctx
			);
			pr_debug("stcp-xconnect: A06 external-child-create ret=%d ctx=%px carrier=%px\n",
				ret, accepted_ctx, accepted_carrier);
			if (ret) {
				pr_warn_ratelimited("stcp: accept failed stage=child_create ret=%d\n", ret);
				stcp_carrier_destroy(accepted_carrier);
				return ret;
			}
			external_tcp = true;
			pr_info(
				"stcp: external TCP child created listener_ctx=%px child_ctx=%px\n",
				listener->rust_ctx, accepted_ctx
			);
		}
	}

	if (!accepted_ctx) {
		if (accepted_carrier)
			stcp_carrier_destroy(accepted_carrier);
		pr_warn_ratelimited("stcp: accept failed stage=child_context ret=%d\n", -EIO);
		return -EIO;
	}

	pr_debug("stcp-xconnect: A07 child-sock-alloc-enter ctx=%px carrier=%px newsock=%px\n",
		accepted_ctx, accepted_carrier, newsock);
	newsk = stcp_alloc_child_sock(sock_net(sock->sk), newsock);
	pr_debug("stcp-xconnect: A08 child-sock-alloc-exit newsk=%px newsock_sk=%px\n",
		newsk, READ_ONCE(newsock->sk));
	if (IS_ERR(newsk)) {
		pr_warn_ratelimited("stcp: accept failed stage=child_alloc ret=%ld\n",
			PTR_ERR(newsk));
		/* UDP accept returns the child context, not its carrier. */
		if (!accepted_carrier)
			accepted_carrier = stcp_rust_get_carrier(accepted_ctx);
		if (WARN_ON_ONCE(!stcp_carrier_quiesce(accepted_carrier)))
			return PTR_ERR(newsk);
		stcp_rust_quiesce_rx(accepted_ctx);
		stcp_rust_set_owner(accepted_ctx, NULL);
		stcp_rust_set_carrier(accepted_ctx, NULL);
		if (accepted_carrier)
			stcp_carrier_destroy(accepted_carrier);
		stcp_rust_release(accepted_ctx);
		return PTR_ERR(newsk);
	}

	newsk->sk_protocol = sock->sk->sk_protocol;
	child = stcp_sk(newsk);
	child->rust_ctx = accepted_ctx;
	/* Transfer the already owned TCP carrier before any fallible setup.
	 * On failure stcp_accept_cleanup_child() must destroy it. UDP still
	 * obtains its shared child carrier through stcp_carrier_accept(). */
	if (accepted_carrier)
		child->carrier = accepted_carrier;
	child->compression_enabled = listener->compression_enabled;
	child->compression_threshold = listener->compression_threshold;
	WRITE_ONCE(child->hndl_enabled, READ_ONCE(listener->hndl_enabled));
	WRITE_ONCE(child->chunk_size, READ_ONCE(listener->chunk_size));
	child->chunk_auto_percent = READ_ONCE(listener->chunk_auto_percent);
	child->chunk_auto_min = READ_ONCE(listener->chunk_auto_min);
	child->chunk_auto_max = READ_ONCE(listener->chunk_auto_max);
	child->compression_level_is_default = listener->compression_level_is_default;
	child->compression_level = child->compression_level_is_default
		? stcp_compression_get_default_compression_level()
		: listener->compression_level;
	ret = stcp_rust_set_compression_threshold(
		child->rust_ctx, child->compression_threshold);
	if (!ret)
		ret = stcp_rust_set_compression_level(
			child->rust_ctx, child->compression_level);
	if (!ret)
		ret = stcp_rust_set_compression(
			child->rust_ctx, child->compression_enabled ? 1 : 0);
	if (ret) {
		pr_warn_ratelimited("stcp: accept failed stage=child_configuration ret=%d\n", ret);
		stcp_accept_cleanup_child(newsock, newsk, child);
		return ret;
	}

	if (stcp_carrier_get_kind(listener->carrier) == STCP_CARRIER_UDP) {
		ret = stcp_carrier_accept(
			listener->carrier,
			child->rust_ctx,
			child,
			&child->carrier,
			0
		);
		if (ret) {
			stcp_accept_cleanup_child(newsock, newsk, child);
			return ret;
		}
	} else {
		stcp_carrier_attach(child->carrier, child->rust_ctx, child);
		pr_debug("stcp-xconnect: A09 carrier-attached child=%px ctx=%px carrier=%px external=%d\n",
			child, child->rust_ctx, child->carrier, external_tcp);
	}

	stcp_rust_set_carrier(child->rust_ctx, child->carrier);
	stcp_rust_set_owner(child->rust_ctx, child);

	pr_debug("stcp-xconnect: A10 rx-start-enter child=%px ctx=%px carrier=%px\n",
		child, child->rust_ctx, child->carrier);
	ret = stcp_carrier_start_receiver_thread(child->carrier);
	pr_debug("stcp-xconnect: A11 rx-start-exit ret=%d child=%px ctx=%px carrier=%px\n",
		ret, child, child->rust_ctx, child->carrier);
	if (ret) {
		pr_warn_ratelimited("stcp: accept failed stage=child_receiver ret=%d\n", ret);
		stcp_accept_cleanup_child(newsock, newsk, child);
		return ret;
	}

	if (external_tcp) {
		/* Nonzero wire IDs must be adopted before our PublicKey is emitted.
		 * Legacy TCP peers may use CID 0: accept that only after RX has
		 * successfully processed their PublicKey. CID 0 is not "no frame".
		 * UDP demultiplexing keeps its existing nonzero-ID requirements. */
		pr_debug("stcp-xconnect: A12 connection-id-wait-enter child=%px ctx=%px carrier=%px\n",
			child, child->rust_ctx, child->carrier);
		ret = wait_event_interruptible_timeout(
			child->recv_wq,
			stcp_rust_connection_id(child->rust_ctx) != 0 ||
			stcp_rust_peer_public_key_ready(child->rust_ctx) > 0 ||
			stcp_carrier_last_error(child->carrier) != 0,
			msecs_to_jiffies(READ_ONCE(connect_timeout_ms))
		);
		pr_debug("stcp-xconnect: A13 connection-id-wait-exit ret=%d cid=%llu peer_key_ready=%d terminal=%d\n",
			ret, (unsigned long long)stcp_rust_connection_id(child->rust_ctx),
			stcp_rust_peer_public_key_ready(child->rust_ctx),
			stcp_carrier_last_error(child->carrier));
		if (stcp_carrier_last_error(child->carrier) != 0) {
			ret = stcp_carrier_last_error(child->carrier);
			pr_warn_ratelimited("stcp: accept failed stage=child_cid_terminal ret=%d\n", ret);
			stcp_accept_cleanup_child(newsock, newsk, child);
			return ret;
		}
		if (ret <= 0) {
			pr_info("stcp: external TCP connection-id wait failed ctx=%px ret=%d\n",
				child->rust_ctx, ret);
			stcp_accept_cleanup_child(newsock, newsk, child);
			return ret < 0 ? ret : -ETIMEDOUT;
		}
	}

	pr_debug("stcp-xconnect: A14 handshake-start-enter child=%px ctx=%px carrier=%px external=%d\n",
		child, child->rust_ctx, child->carrier, external_tcp);
	ret = stcp_route_handshake(child);
	pr_debug("stcp-xconnect: A15 handshake-start-exit ret=%d child=%px ctx=%px carrier=%px cid=%llu\n",
		ret, child, child->rust_ctx, child->carrier,
		(unsigned long long)stcp_rust_connection_id(child->rust_ctx));

	/*
	 * The accepted carrier RX worker is started before this point.  On a fast
	 * same-host TCP connection (notably RPi -> RPi) it can consume the peer's
	 * PublicKey and advance the Rust handshake before stcp_accept() reaches
	 * this call.  start_handshake() then correctly reports -EINVAL because the
	 * state is no longer the initial handshake state.
	 *
	 * A non-zero connection id proves that RX has already accepted a valid
	 * STCP handshake frame for this child, so treat only that specific -EINVAL
	 * as the benign "already started by RX" race. An already-Ready CID-0
	 * child is also valid. Keep every other error
	 * fatal so genuine invalid-state bugs are not hidden.
	 */
	if (ret == -EINVAL && (stcp_rust_connection_id(child->rust_ctx) != 0 ||
	    stcp_rust_is_connected(child->rust_ctx) > 0)) {
		pr_debug("stcp-xconnect: A15B handshake already advanced by RX; continuing child=%px ctx=%px cid=%llu\n",
			child, child->rust_ctx,
			(unsigned long long)stcp_rust_connection_id(child->rust_ctx));
		ret = 0;
	}

	if (ret) {
		pr_warn_ratelimited("stcp: accept failed stage=child_handshake_start ret=%d\n", ret);
		stcp_accept_cleanup_child(newsock, newsk, child);
		return ret;
	}

	pr_debug("stcp-xconnect: A16 handshake-wait-enter child=%px ctx=%px carrier=%px\n",
		child, child->rust_ctx, child->carrier);
	ret = wait_event_interruptible_timeout(
		child->recv_wq,
		stcp_rust_is_connected(child->rust_ctx) > 0 ||
		stcp_rust_rx_terminal_error(child->rust_ctx) != 0 ||
		stcp_carrier_last_error(child->carrier) != 0,
		msecs_to_jiffies(READ_ONCE(connect_timeout_ms))
	);
	pr_debug("stcp-xconnect: A17 handshake-wait-exit ret=%d connected=%d terminal=%d\n",
		ret, stcp_rust_is_connected(child->rust_ctx),
		stcp_carrier_last_error(child->carrier));
	if (stcp_rust_rx_terminal_error(child->rust_ctx) != 0 ||
	    stcp_carrier_last_error(child->carrier) != 0) {
		ret = stcp_rust_rx_terminal_error(child->rust_ctx);
		if (!ret)
			ret = stcp_carrier_last_error(child->carrier);
		pr_warn_ratelimited("stcp: accept failed stage=child_handshake_terminal ret=%d\n", ret);
		stcp_accept_cleanup_child(newsock, newsk, child);
		return ret;
	}
	if (ret <= 0) {
		pr_info("stcp: accepted handshake wait failed ctx=%px external=%d ret=%d\n",
			child->rust_ctx, external_tcp, ret);
		stcp_accept_cleanup_child(newsock, newsk, child);
		return ret < 0 ? ret : -ETIMEDOUT;
	}

	stcp_start_retransmit_work(child);
	stcp_user_register(child);
	newsock->state = SS_CONNECTED;
	pr_info(
		"stcp: accept complete child=%px ctx=%px carrier=%px external=%d connection_id=%llu\n",
		child, child->rust_ctx, child->carrier, external_tcp,
		(unsigned long long)stcp_rust_connection_id(child->rust_ctx)
	);
	return 0;
}

static atomic64_t diag_wait_count = ATOMIC64_INIT(0);
static atomic64_t diag_wait_sum = ATOMIC64_INIT(0);
static atomic64_t diag_wait_max = ATOMIC64_INIT(0);
void stcp_diag_wait_snapshot(u64 *out);
void stcp_diag_wait_snapshot(u64 *out)
{
    out[0] = atomic64_read(&diag_wait_count);
    out[1] = atomic64_read(&diag_wait_sum);
    out[2] = atomic64_read(&diag_wait_max);
}
static void stcp_diag_wait_record(u64 ns)
{
    s64 old = atomic64_read(&diag_wait_max);
    atomic64_inc(&diag_wait_count);
    atomic64_add(ns, &diag_wait_sum);
    while ((u64)old < ns && !atomic64_try_cmpxchg(&diag_wait_max, &old, ns))
        ;
}

/* Phase 1 pass-through hooks. No cryptographic or wire changes. */
static ssize_t stcp_hndl_send(struct stcp_sock *ssk, const u8 *buf,
                              size_t len, int flags)
{
    atomic64_inc(&ssk->hndl_tx_calls);
    return stcp_rust_send(ssk->rust_ctx, buf, len, flags);
}

static ssize_t stcp_hndl_recv(struct stcp_sock *ssk, u8 *buf,
                              size_t len, int flags)
{
    atomic64_inc(&ssk->hndl_rx_calls);
    return stcp_rust_recv(ssk->rust_ctx, buf, len, flags);
}

static int stcp_sendmsg(
	struct socket *sock,
	struct msghdr *msg,
	size_t len
)
{
	struct stcp_sock *ssk;
	u8 *buffer;
	size_t total = 0;
	ssize_t ret = 0;

	if (!sock || !sock->sk || !msg)
		return -EINVAL;
	if (!len)
		return 0;

	ssk = stcp_sk(sock->sk);
	if (!ssk->rust_ctx)
		return -EINVAL;

	mutex_lock(&ssk->tx_lock);

	ret = stcp_refresh_auto_compression_level(ssk);
	if (ret) {
		mutex_unlock(&ssk->tx_lock);
		return ret;
	}

	while (total < len) {
		u32 configured = READ_ONCE(ssk->chunk_size);
		u32 percent = READ_ONCE(ssk->chunk_auto_percent);
		size_t lower = READ_ONCE(ssk->chunk_auto_min);
		size_t upper = READ_ONCE(ssk->chunk_auto_max);
		size_t target = (len / 100) * percent + ((len % 100) * percent) / 100;
		size_t limit = configured ? configured : min_t(size_t, upper, max_t(size_t, lower, target));
		size_t chunk = min_t(size_t, len - total, min_t(size_t, limit, STCP_IO_BUFFER_MAX));
		int wait_ret;
		bool hndl = READ_ONCE(ssk->hndl_enabled);
		u64 wait_start;

		ret = stcp_ensure_io_buffer(
			&ssk->tx_buffer,
			&ssk->tx_buffer_size,
			chunk
		);
		if (ret < 0)
			break;
		buffer = ssk->tx_buffer;

		if (!copy_from_iter_full(buffer, chunk, &msg->msg_iter)) {
			ret = total ? (ssize_t)total : -EFAULT;
			break;
		}


		for (;;) {
			ret = hndl ? stcp_hndl_send(ssk, buffer, chunk, msg->msg_flags) :
                stcp_rust_send(ssk->rust_ctx, buffer, chunk, msg->msg_flags);
			if (ret != -EAGAIN)
				break;
			if (msg->msg_flags & MSG_DONTWAIT)
				break;
			wait_start = ktime_get_ns();
			wait_ret = wait_event_interruptible_timeout(
				ssk->recv_wq,
				/* Terminal errno also ends the wait; retry send to
                 * preserve the error and normal partial-write handling. */
                stcp_rust_can_send(ssk->rust_ctx, chunk) != 0,
				msecs_to_jiffies(READ_ONCE(send_ready_timeout_ms))
			);
			stcp_diag_wait_record(ktime_get_ns() - wait_start);
			if (wait_ret < 0) {
				ret = wait_ret;
				break;
			}
			if (wait_ret == 0) {
				ret = -ETIMEDOUT;
				break;
			}
		}

		if (ret < 0) {
			if (total)
				ret = total;
			break;
		}
		if (!ret)
			break;
		atomic64_add(ret, hndl ? &ssk->hndl_tx_bytes : &ssk->legacy_tx_bytes);
		total += ret;
		if ((size_t)ret < chunk)
			break;
	}

	mutex_unlock(&ssk->tx_lock);
	return total ? (int)total : (int)ret;
}

static int stcp_recvmsg(
	struct socket *sock,
	struct msghdr *msg,
	size_t len,
	int flags
)
{
	struct stcp_sock *ssk;
	struct sock *sk;
	u8 *buffer;
	ssize_t ret;
	int wait_ret;
	bool hndl;

	if (unlikely(stcp_lifetime_debug))
		stcp_debug_socket_state("recvmsg-enter", sock);

	if (!sock || !msg)
		return -EINVAL;

	sk = READ_ONCE(sock->sk);
	if (!sk) {
		no_printk("stcp-debug: recvmsg-no-sk sock=%px msg=%px len=%zu flags=0x%x "
		       "pid=%d comm=%s\n",
		       sock, msg, len, flags, current->pid, current->comm);
		return -EINVAL;
	}

	if (!len)
		return 0;

	/*
	 * SOCK_STREAM recv() may return fewer bytes than requested.
	 * Do not reject a large userspace buffer with -EMSGSIZE;
	 * cap only the temporary kernel allocation.
	 */
	len = min_t(size_t, len, STCP_IO_BUFFER_MAX);

	ssk = stcp_sk(sk);
	if (!READ_ONCE(ssk->rust_ctx)) {
		no_printk("stcp-debug: recvmsg-no-ctx sock=%px sk=%px ssk=%px carrier=%px\n",
		       sock, sk, ssk, READ_ONCE(ssk->carrier));
		return -EINVAL;
	}

	mutex_lock(&ssk->rx_lock);
	ret = stcp_ensure_io_buffer(
		&ssk->rx_buffer,
		&ssk->rx_buffer_size,
		len
	);
	if (ret < 0) {
		mutex_unlock(&ssk->rx_lock);
		return ret;
	}
	buffer = ssk->rx_buffer;

	for (;;) {
		hndl = READ_ONCE(ssk->hndl_enabled);
        ret = hndl ? stcp_hndl_recv(ssk, buffer, len, flags) :
            stcp_rust_recv(ssk->rust_ctx, buffer, len, flags);


		if (ret != -EAGAIN)
			break;

		if (flags & MSG_DONTWAIT)
			break;


		wait_ret = wait_event_interruptible(
			ssk->recv_wq,
			stcp_rust_has_data(ssk->rust_ctx) != 0
		);

		if (wait_ret) {
			ret = wait_ret;
			break;
		}
	}

	if (ret > 0 &&
	    copy_to_iter(buffer, ret, &msg->msg_iter) != ret)
		ret = -EFAULT;

	if (ret > 0 && !(flags & MSG_PEEK))
		atomic64_add(ret, hndl ? &ssk->hndl_rx_bytes : &ssk->legacy_rx_bytes);
	mutex_unlock(&ssk->rx_lock);
	if (READ_ONCE(stcp_verbose_debug))
	no_printk("stcp-debug: recvmsg-exit sock=%px sk=%px ssk=%px ctx=%px carrier=%px "
	       "ret=%zd len=%zu flags=0x%x pid=%d comm=%s\n",
	       sock, sk, ssk, READ_ONCE(ssk->rust_ctx), READ_ONCE(ssk->carrier),
	       ret, len, flags, current->pid, current->comm);
	return ret;
}

static int stcp_shutdown(struct socket *sock, int how)
{
	struct stcp_sock *ssk;

	if (!sock || !sock->sk)
		return -EINVAL;

	ssk = stcp_sk(sock->sk);
	if (!ssk->rust_ctx)
		return -EINVAL;

	/* Send the protocol Close frame while the carrier is still alive. */
	stcp_rust_shutdown(ssk->rust_ctx, how);

	stcp_carrier_shutdown(
		ssk->carrier,
		how
	);
	wake_up_interruptible_all(&ssk->recv_wq);

	return 0;
}

static __poll_t stcp_poll(
	struct file *file,
	struct socket *sock,
	struct poll_table_struct *wait
)
{
	struct stcp_sock *ssk;
	__poll_t mask = 0;

	if (!sock || !sock->sk)
		return EPOLLERR;

	ssk = stcp_sk(sock->sk);
	if (!ssk->rust_ctx)
		return EPOLLERR;

	poll_wait(file, &ssk->accept_wq, wait);
	poll_wait(file, &ssk->recv_wq, wait);
	if (ssk->carrier &&
	    stcp_carrier_get_kind(ssk->carrier) == STCP_CARRIER_TCP)
		mask |= stcp_carrier_poll(ssk->carrier, file, wait);


	if (stcp_rust_has_accept(ssk->rust_ctx) > 0)
		mask |= EPOLLIN | EPOLLRDNORM;

	if (stcp_rust_has_data(ssk->rust_ctx) != 0)
		mask |= EPOLLIN | EPOLLRDNORM;

	if (stcp_rust_is_connected(ssk->rust_ctx) > 0) {
		if (ssk->carrier &&
		    stcp_carrier_get_kind(ssk->carrier) == STCP_CARRIER_UDP) {
			int ready = stcp_rust_can_send(ssk->rust_ctx, 1);

			if (ready > 0)
				mask |= EPOLLOUT | EPOLLWRNORM;
			else if (ready < 0)
				mask |= EPOLLERR;
		} else {
			mask |= EPOLLOUT | EPOLLWRNORM;
		}
	}

	return mask;
}

static int stcp_setsockopt(
	struct socket *sock,
	int level,
	int optname,
	sockptr_t optval,
	unsigned int optlen
)
{
	struct stcp_sock *ssk;
	int value;
	int ret;

	if (!sock || !sock->sk)
		return -EINVAL;
	if (level != SOL_STCP)
		return -ENOPROTOOPT;
	if (optlen < sizeof(value))
		return -EINVAL;
	if (copy_from_sockptr(&value, optval, sizeof(value)))
		return -EFAULT;

	ssk = stcp_sk(sock->sk);
	if (!ssk->rust_ctx)
		return -EINVAL;

	switch (optname) {
	case STCP_SO_HNDL:
		if (value != 0 && value != 1)
			return -EINVAL;
		WRITE_ONCE(ssk->hndl_enabled, value != 0);
		return 0;
	case STCP_SO_CHUNK_AUTO_PERCENT:
		if (value < 1 || value > 100)
			return -EINVAL;
		WRITE_ONCE(ssk->chunk_auto_percent, (u32)value);
		return 0;
	case STCP_SO_CHUNK_AUTO_MIN:
		if (value < STCP_CHUNK_MIN || value > STCP_CHUNK_LEGACY)
			return -EINVAL;
		WRITE_ONCE(ssk->chunk_auto_min, (u32)value);
		return 0;
	case STCP_SO_CHUNK_AUTO_MAX:
		if (value < STCP_CHUNK_MIN || value > STCP_CHUNK_LEGACY)
			return -EINVAL;
		WRITE_ONCE(ssk->chunk_auto_max, (u32)value);
		return 0;
	case STCP_SO_CHUNK_SIZE:
		if (value != STCP_CHUNK_AUTO &&
		    (value < STCP_CHUNK_MIN || value > STCP_CHUNK_LEGACY))
			return -EINVAL;
		WRITE_ONCE(ssk->chunk_size, (u32)value);
		return 0;
	case STCP_SO_COMPRESSION:
		if (value != 0 && value != 1)
			return -EINVAL;
		ret = stcp_rust_set_compression(ssk->rust_ctx, value);
		if (ret)
			return ret;
		ssk->compression_enabled = value != 0;
		return 0;

	case STCP_SO_COMPRESSION_THRESHOLD:
		if (value < 0)
			return -EINVAL;
		ret = stcp_rust_set_compression_threshold(ssk->rust_ctx, (u32)value);
		if (ret)
			return ret;
		ssk->compression_threshold = (u32)value;
		return 0;

	case STCP_SO_AUTO_SAMPLES:
        if (value < 1 || value > STCP_AUTO_SAMPLES_MAX)
            return -EINVAL;
        return stcp_rust_set_auto_samples(ssk->rust_ctx, (u32)value);

    case STCP_SO_AUTO_SLOT_BYTES:
        if (value < 1 || value > STCP_AUTO_SLOT_BYTES_MAX)
            return -EINVAL;
        return stcp_rust_set_auto_slot_bytes(ssk->rust_ctx, (u32)value);

	case STCP_SO_COMPRESSION_LEVEL:
		if (value < STCP_COMPRESSION_LEVEL_VERY_FAST ||
		    value > STCP_COMPRESSION_LEVEL_VERY_HIGH)
			return -EINVAL;
		ret = stcp_rust_set_compression_level(ssk->rust_ctx, (u32)value);
		if (ret)
			return ret;
		ssk->compression_level_is_default = false;
		ssk->compression_level = (u32)value;
		return 0;

	default:
		return -ENOPROTOOPT;
	}
}

static int stcp_getsockopt(
	struct socket *sock,
	int level,
	int optname,
	char *optval,
	int *optlen
)
{
	struct stcp_sock *ssk;
	struct stcp_compression_stats compression_stats;
	struct stcp_auto_stats auto_stats;
	int value;
	int len;
	int ret;

	if (!sock || !sock->sk || !optval || !optlen)
		return -EINVAL;
	if (level != SOL_STCP)
		return -ENOPROTOOPT;
	if (get_user(len, optlen))
		return -EFAULT;
	ssk = stcp_sk(sock->sk);

	if (optname == STCP_SO_HNDL_STATS) {
        struct stcp_hndl_stats stats;
        if (len < sizeof(stats))
            return -EINVAL;
        stats.legacy_tx_bytes = atomic64_read(&ssk->legacy_tx_bytes);
        stats.legacy_rx_bytes = atomic64_read(&ssk->legacy_rx_bytes);
        stats.hndl_tx_bytes = atomic64_read(&ssk->hndl_tx_bytes);
        stats.hndl_rx_bytes = atomic64_read(&ssk->hndl_rx_bytes);
        stats.hndl_tx_calls = atomic64_read(&ssk->hndl_tx_calls);
        stats.hndl_rx_calls = atomic64_read(&ssk->hndl_rx_calls);
        stats.legacy_handshake_calls = atomic64_read(&ssk->legacy_handshake_calls);
        stats.hndl_handshake_calls = atomic64_read(&ssk->hndl_handshake_calls);
        if (copy_to_user(optval, &stats, sizeof(stats)) ||
            put_user(sizeof(stats), optlen))
            return -EFAULT;
        return 0;
    }

    if (optname == STCP_SO_COMPRESSION_STATS) {
		if (len < sizeof(compression_stats))
			return -EINVAL;
		ret = stcp_rust_get_compression_stats(ssk->rust_ctx, &compression_stats);
		if (ret)
			return ret;
		if (copy_to_user(optval, &compression_stats, sizeof(compression_stats)))
			return -EFAULT;
		if (put_user(sizeof(compression_stats), optlen))
			return -EFAULT;
		return 0;
	}

    if (optname == STCP_SO_AUTO_STATS) {
        if (len < sizeof(auto_stats))
            return -EINVAL;
        ret = stcp_rust_get_auto_stats(ssk->rust_ctx, &auto_stats);
        if (ret)
            return ret;
        if (copy_to_user(optval, &auto_stats, sizeof(auto_stats)))
            return -EFAULT;
        if (put_user(sizeof(auto_stats), optlen))
            return -EFAULT;
        return 0;
    }

	if (len < sizeof(value))
		return -EINVAL;

	switch (optname) {
	case STCP_SO_HNDL:
		value = READ_ONCE(ssk->hndl_enabled);
		break;
	case STCP_SO_CHUNK_AUTO_PERCENT:
		value = (int)READ_ONCE(ssk->chunk_auto_percent);
		break;
	case STCP_SO_CHUNK_AUTO_MIN:
		value = (int)READ_ONCE(ssk->chunk_auto_min);
		break;
	case STCP_SO_CHUNK_AUTO_MAX:
		value = (int)READ_ONCE(ssk->chunk_auto_max);
		break;
	case STCP_SO_CHUNK_SIZE:
		value = (int)READ_ONCE(ssk->chunk_size);
		break;
	case STCP_SO_COMPRESSION:
		value = ssk->compression_enabled ? 1 : 0;
		break;
	case STCP_SO_COMPRESSION_THRESHOLD:
		value = (int)ssk->compression_threshold;
		break;
    case STCP_SO_AUTO_SAMPLES:
        ret = stcp_rust_get_auto_samples(ssk->rust_ctx, (u32 *)&value);
        if (ret)
            return ret;
        break;
    case STCP_SO_AUTO_SLOT_BYTES:
        ret = stcp_rust_get_auto_slot_bytes(ssk->rust_ctx, (u32 *)&value);
        if (ret)
            return ret;
        break;
	case STCP_SO_COMPRESSION_LEVEL:
		value = (int)ssk->compression_level;
		break;
	default:
		return -ENOPROTOOPT;
	}

	if (copy_to_user(optval, &value, sizeof(value)))
		return -EFAULT;
	if (put_user(sizeof(value), optlen))
		return -EFAULT;
	return 0;
}

const struct proto_ops stcp_proto_ops = {
	.family        = PF_STCP,
	.owner         = THIS_MODULE,
	.release       = stcp_release,
	.bind          = stcp_bind,
	.connect       = stcp_connect,
	.socketpair    = sock_no_socketpair,
	.accept        = stcp_accept,
	.getname       = stcp_getname,
	.poll          = stcp_poll,
	.ioctl         = sock_no_ioctl,
	.gettstamp     = sock_gettstamp,
	.listen        = stcp_listen,
	.shutdown      = stcp_shutdown,
	.setsockopt    = stcp_setsockopt,
	.getsockopt    = stcp_getsockopt,
	.sendmsg       = stcp_sendmsg,
	.recvmsg       = stcp_recvmsg,
	.mmap          = sock_no_mmap,
};
