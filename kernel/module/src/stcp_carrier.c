// SPDX-License-Identifier: GPL-2.0

#include <linux/completion.h>
#include <linux/delay.h>
#include <linux/errno.h>
#include <linux/fcntl.h>
#include <linux/in.h>
#include <linux/kthread.h>
#include <linux/ktime.h>
#include <linux/timekeeping.h>
#include <linux/mutex.h>
#include <linux/module.h>
#include <linux/net.h>
#include <linux/refcount.h>
#include <linux/slab.h>
#include <linux/vmalloc.h>
#include <linux/socket.h>
#include <linux/wait.h>
#include <linux/atomic.h>

#include <net/net_namespace.h>
#include <net/sock.h>
#include <linux/tcp.h>

#include "stcp_carrier.h"
#include <linux/ktime.h>
#include "stcp_kernel_compat.h"
#include "stcp_test.h"

#define STCP_CARRIER_TCP_RX_BUFFER_SIZE (256 * 1024)
#define STCP_CARRIER_UDP_RX_BUFFER_SIZE (64 * 1024)
#define STCP_TCP_SOCKET_BUFFER_SIZE (16 * 1024 * 1024)
#define STCP_UDP_SOCKET_BUFFER_SIZE (16 * 1024 * 1024)


/* Always-on, module-wide TCP receive metrics. No RX-path logging or locks. */
static atomic64_t perf_rx_calls = ATOMIC64_INIT(0);
static atomic64_t perf_rx_bytes = ATOMIC64_INIT(0);
static atomic64_t perf_rx_allowance_calls = ATOMIC64_INIT(0);
static atomic64_t perf_rx_allowance_zero = ATOMIC64_INIT(0);
static atomic64_t perf_rx_allowance_ns = ATOMIC64_INIT(0);
static atomic64_t perf_rx_wait_ns = ATOMIC64_INIT(0);
static atomic64_t perf_rx_callback_calls = ATOMIC64_INIT(0);
static atomic64_t perf_rx_callback_ns = ATOMIC64_INIT(0);
static atomic64_t perf_rx_callback_max_ns = ATOMIC64_INIT(0);

static void stcp_rx_perf_record_max(u64 duration)
{
    s64 old = atomic64_read(&perf_rx_callback_max_ns);

    while (duration > (u64)old) {
        s64 seen = atomic64_cmpxchg(&perf_rx_callback_max_ns, old, (s64)duration);
        if (seen == old)
            break;
        old = seen;
    }
}

void stcp_rx_perf_snapshot(struct stcp_rx_perf *out)
{
    if (!out)
        return;
    out->rx_calls = atomic64_read(&perf_rx_calls);
    out->rx_bytes = atomic64_read(&perf_rx_bytes);
    out->rx_allowance_calls = atomic64_read(&perf_rx_allowance_calls);
    out->rx_allowance_zero = atomic64_read(&perf_rx_allowance_zero);
    out->rx_allowance_ns = atomic64_read(&perf_rx_allowance_ns);
    out->rx_wait_ns = atomic64_read(&perf_rx_wait_ns);
    out->rx_callback_calls = atomic64_read(&perf_rx_callback_calls);
    out->rx_callback_ns = atomic64_read(&perf_rx_callback_ns);
    out->rx_callback_max_ns = atomic64_read(&perf_rx_callback_max_ns);
}

bool stcp_verbose_debug;
module_param_named(verbose_debug, stcp_verbose_debug, bool, 0644);
MODULE_PARM_DESC(verbose_debug, "Enable verbose STCP hot-path RX/TX diagnostics (default: false)");

static atomic64_t stcp_tcp_close_started = ATOMIC64_INIT(0);
static atomic64_t stcp_tcp_close_drained = ATOMIC64_INIT(0);
static atomic64_t stcp_tcp_close_drain_timeouts = ATOMIC64_INIT(0);
static atomic64_t stcp_tcp_close_fin_acked = ATOMIC64_INIT(0);
static atomic64_t stcp_tcp_close_fin_timeouts = ATOMIC64_INIT(0);

struct stcp_carrier {
	enum stcp_carrier_kind kind;
	u64 debug_id;
	atomic_t rx_callbacks;
	atomic_t debug_rx_budget;
	atomic_t debug_tx_budget;
	atomic_t terminal_error;
	bool destroy_started;
	struct socket *socket;
	struct task_struct *receiver;
	struct stcp_carrier *parent;
	refcount_t refs;

	/* Serializes receiver start/stop and prevents stale task pointers. */
	struct mutex lifecycle_lock;
	struct completion stop_done;
	bool stopping;
	bool stopped;

	/*
	 * UDP children share the listener/root socket.  Do not hold
	 * lifecycle_lock across kernel_sendmsg(): doing so serializes every
	 * connection and makes pipelined bursts slower than stop-and-wait.
	 * stopping is published under lifecycle_lock; active_sends keeps the
	 * root socket alive until all in-flight sends have returned.
	 */
	atomic_t active_sends;
	wait_queue_head_t send_wait;

	void *rust_ctx;
	void *owner;

	struct sockaddr_storage peer;
	bool has_peer;
	bool listening;
	bool connected;

	/* Deterministic reliability test state, protected per carrier. */
	struct mutex test_lock;
	u8 *held_frame;
	size_t held_frame_len;
};

static atomic64_t stcp_carrier_debug_seq = ATOMIC64_INIT(0);

static void stcp_carrier_record_terminal_error(
	struct stcp_carrier *carrier,
	int error
);

extern int stcp_rust_carrier_receive_from(
	void *rust_ctx,
	const u8 *data,
	size_t len,
	u32 peer_addr,
	u16 peer_port
);

extern ssize_t stcp_rust_rx_allowance(void *ctx, size_t maximum);

u64 stcp_diag_now_ns(void);
u64 stcp_diag_now_ns(void)
{
    return ktime_get_ns();
}

u64 stcp_kernel_monotonic_ms(void);
u64 stcp_kernel_monotonic_ms(void)
{
    return (u64)ktime_to_ms(ktime_get());
}

extern void *stcp_rust_get_carrier(void *rust_ctx);

extern int stcp_rust_get_udp_peer(
	void *rust_ctx,
	u32 *out_addr,
	u16 *out_port
);

extern void stcp_kernel_wake_recv(void *owner);

static struct stcp_carrier *stcp_carrier_root(
	struct stcp_carrier *carrier
)
{
	if (!carrier)
		return NULL;

	return carrier->parent ? carrier->parent : carrier;
}



static void stcp_tune_tcp_socket(struct socket *socket)
{
	struct sock *sk;

	if (!socket || !socket->sk)
		return;

	sk = socket->sk;
	tcp_sock_set_nodelay(sk);

	/*
	 * STCP carries multi-megabyte encrypted frames.  The kernel defaults are
	 * often too small for eight pipelined 1 MiB messages and force frequent
	 * sender stalls.  Keep enough queued data per direction to cover the
	 * benchmark bandwidth-delay product without changing global sysctls.
	 */
	WRITE_ONCE(sk->sk_sndbuf, max_t(int, READ_ONCE(sk->sk_sndbuf),
		STCP_TCP_SOCKET_BUFFER_SIZE));
	WRITE_ONCE(sk->sk_rcvbuf, max_t(int, READ_ONCE(sk->sk_rcvbuf),
		STCP_TCP_SOCKET_BUFFER_SIZE));
}


static void stcp_tune_udp_socket(struct socket *socket)
{
	struct sock *sk;

	if (!socket || !socket->sk)
		return;

	sk = socket->sk;
	WRITE_ONCE(sk->sk_sndbuf, max_t(int, READ_ONCE(sk->sk_sndbuf),
		STCP_UDP_SOCKET_BUFFER_SIZE));
	WRITE_ONCE(sk->sk_rcvbuf, max_t(int, READ_ONCE(sk->sk_rcvbuf),
		STCP_UDP_SOCKET_BUFFER_SIZE));
}

static int stcp_sockaddr(
	u32 address,
	u16 port,
	struct sockaddr_storage *storage
)
{
	struct sockaddr_in *result;

	if (!storage)
		return -EINVAL;

	memset(storage, 0, sizeof(*storage));
	result = (struct sockaddr_in *)storage;
	result->sin_family = AF_INET;
	result->sin_addr.s_addr = (__force __be32)address;
	result->sin_port = (__force __be16)port;
	return 0;
}

static bool stcp_is_data_frame(const u8 *data, size_t len)
{
	if (!data || len < 5)
		return false;

	return data[0] == 'S' && data[1] == 'T' &&
	       data[2] == 'C' && data[3] == 'P' &&
	       (data[4] == 3 || data[4] == 4);
}

static ssize_t stcp_udp_send_one(
	struct stcp_carrier *carrier,
	const u8 *data,
	size_t len,
	int flags
)
{
	struct stcp_carrier *root = stcp_carrier_root(carrier);
	struct msghdr message;
	struct kvec vector;
	int ret;

	if (!root || !data)
		return -EINVAL;

	memset(&message, 0, sizeof(message));
	message.msg_flags = flags;
	message.msg_name = &carrier->peer;
	message.msg_namelen = sizeof(struct sockaddr_in);

	vector.iov_base = (void *)data;
	vector.iov_len = len;

	/*
	 * Grab a short-lived send reference while holding lifecycle_lock, then
	 * release the mutex before kernel_sendmsg().  The UDP socket itself is
	 * safe for concurrent sendmsg calls; keeping the lifecycle mutex held
	 * here unnecessarily serialized every accepted UDP child.
	 */
	mutex_lock(&root->lifecycle_lock);
	if (root->stopping || !root->socket) {
		mutex_unlock(&root->lifecycle_lock);
		return -ESHUTDOWN;
	}
	atomic_inc(&root->active_sends);
	mutex_unlock(&root->lifecycle_lock);

	ret = kernel_sendmsg(root->socket, &message, &vector, 1, len);
	if (ret >= 0 && (size_t)ret != len)
		ret = -EIO;

	if (atomic_dec_and_test(&root->active_sends))
		wake_up_all(&root->send_wait);

	return ret;
}

static bool stcp_carrier_stop_root(struct stcp_carrier *carrier)
{
	struct task_struct *receiver;
	struct socket *socket;
	bool wait_for_other = false;

	if (!carrier || carrier->parent)
		return false;

	no_printk("stcp-lifetime: CARRIER-STOP-ENTER cid=%llu carrier=%px ctx=%px owner=%px receiver=%px rx_active=%d stopping=%d stopped=%d pid=%d comm=%s\n",
	       READ_ONCE(carrier->debug_id), carrier, READ_ONCE(carrier->rust_ctx),
	       READ_ONCE(carrier->owner), READ_ONCE(carrier->receiver),
	       atomic_read(&carrier->rx_callbacks), READ_ONCE(carrier->stopping),
	       READ_ONCE(carrier->stopped), current->pid, current->comm);

	/*
	 * Exactly one caller performs shutdown.  Concurrent destroy/free paths
	 * wait for stop_done before they are allowed to release the root memory.
	 */
	mutex_lock(&carrier->lifecycle_lock);

	if (carrier->stopped) {
		mutex_unlock(&carrier->lifecycle_lock);
		return true;
	}

	/* Never join our own receiver, including while another stopper waits. */
	if (WARN_ON_ONCE(carrier->receiver == current)) {
		mutex_unlock(&carrier->lifecycle_lock);
		return false;
	}

	if (carrier->stopping) {
		wait_for_other = true;
		receiver = NULL;
		socket = NULL;
	} else {
		carrier->stopping = true;
		receiver = carrier->receiver;
		socket = carrier->socket;
	}

	mutex_unlock(&carrier->lifecycle_lock);

	if (!wait_for_other)
		wait_event(carrier->send_wait,
			   atomic_read(&carrier->active_sends) == 0);

	if (wait_for_other) {
		wait_for_completion(&carrier->stop_done);
		return true;
	}

	/* Wake kernel_recvmsg() before joining the thread. */
	if (receiver && socket)
		kernel_sock_shutdown(socket, SHUT_RDWR);

	if (receiver && !IS_ERR(receiver))
		kthread_stop(receiver);

	/* No receiver callback can run after kthread_stop() returns. */
	mutex_lock(&carrier->lifecycle_lock);
	carrier->receiver = NULL;
	carrier->rust_ctx = NULL;
	carrier->owner = NULL;
	carrier->connected = false;
	carrier->listening = false;
	carrier->has_peer = false;
	carrier->stopped = true;
	mutex_unlock(&carrier->lifecycle_lock);

	complete_all(&carrier->stop_done);
	no_printk("stcp-lifetime: CARRIER-STOP-EXIT cid=%llu carrier=%px ctx=%px owner=%px rx_active=%d stopped=%d pid=%d comm=%s\n",
	       READ_ONCE(carrier->debug_id), carrier, READ_ONCE(carrier->rust_ctx),
	       READ_ONCE(carrier->owner), atomic_read(&carrier->rx_callbacks),
	       READ_ONCE(carrier->stopped), current->pid, current->comm);
	WARN_ON_ONCE(atomic_read(&carrier->rx_callbacks) != 0);
	return true;
}

/* Run only after stop_root has joined RX and excluded all send callbacks.
 * EOF can clear connected before graceful_close is called; shutdown during
 * stop can also move CLOSE_WAIT to LAST_ACK after the earlier FIN check.
 * Do not leave these final FIN retries holding a dead STCP listener port.
 * FIN_WAIT2/TIME_WAIT have acknowledged our FIN and retain normal TCP cleanup.
 */
static void stcp_tcp_prepare_final_close(struct socket *socket)
{
	struct sock *sk;

	if (!socket || !socket->sk)
		return;
	sk = socket->sk;
	lock_sock(sk);
	switch (sk->sk_state) {
	case TCP_CLOSE_WAIT:
	case TCP_FIN_WAIT1:
	case TCP_CLOSING:
	case TCP_LAST_ACK:
		sk->sk_lingertime = 0;
		sock_set_flag(sk, SOCK_LINGER);
		break;
	default:
		break;
	}
	release_sock(sk);
}

static void stcp_carrier_free_root(struct stcp_carrier *carrier)
{
	struct socket *socket;

	/*
	 * Root lifetime invariant:
	 *
	 * The root's own reference is dropped only by stcp_carrier_destroy(),
	 * and that function synchronously calls stcp_carrier_stop_root() before
	 * stcp_carrier_put_root().  UDP children may keep additional references,
	 * but when the last child eventually drops the final root reference the
	 * root is already inert/stopped.
	 *
	 * Do NOT call stcp_carrier_stop_root() again from the final-free path.
	 * Besides being redundant, the second stop entered lifecycle_lock again
	 * after stop_done had completed and was observed on KASAN builds as a
	 * general-protection fault during root carrier teardown.
	 */
	if (WARN_ON_ONCE(!READ_ONCE(carrier->stopped)))
		return;

	mutex_lock(&carrier->lifecycle_lock);
	socket = carrier->socket;
	carrier->socket = NULL;
	mutex_unlock(&carrier->lifecycle_lock);

	kfree_sensitive(carrier->held_frame);
	carrier->held_frame = NULL;
	carrier->held_frame_len = 0;

	if (socket) {
		if (carrier->kind == STCP_CARRIER_TCP)
			stcp_tcp_prepare_final_close(socket);
		sock_release(socket);
	}

	kfree(carrier);
}

static void stcp_carrier_put_root(struct stcp_carrier *carrier)
{
	if (carrier && refcount_dec_and_test(&carrier->refs))
		stcp_carrier_free_root(carrier);
}

static int stcp_receiver_thread(void *argument)
{
	struct stcp_carrier *carrier = argument;
	size_t buffer_size;
	u8 *buffer;

	buffer_size = carrier->kind == STCP_CARRIER_UDP
		? STCP_CARRIER_UDP_RX_BUFFER_SIZE
		: STCP_CARRIER_TCP_RX_BUFFER_SIZE;

	pr_debug("stcp-xconnect: RX01 thread-enter cid=%llu carrier=%px kind=%d socket=%px buffer_size=%zu pid=%d comm=%s\n",
		 READ_ONCE(carrier->debug_id), carrier, carrier->kind,
		 READ_ONCE(carrier->socket), buffer_size, current->pid, current->comm);
	buffer = kvmalloc(buffer_size, GFP_KERNEL | __GFP_NOWARN);
	if (!buffer) {
		/*
		 * Do not let the task disappear while carrier->receiver still
		 * references it.  Keep the kthread alive until its owner stops it.
		 */
		pr_err("stcp: carrier RX buffer allocation failed\n");
		while (!kthread_should_stop())
			schedule_timeout_interruptible(1);
		return -ENOMEM;
	}

	pr_debug("stcp-xconnect: RX02 buffer-ready cid=%llu carrier=%px buffer=%px size=%zu\n",
		 READ_ONCE(carrier->debug_id), carrier, buffer, buffer_size);

	while (!kthread_should_stop()) {
		struct sockaddr_storage peer;
		struct msghdr message = {
			.msg_flags = 0,
			.msg_name = &peer,
			.msg_namelen = sizeof(peer),
		};
		struct kvec vector = {
			.iov_base = buffer,
			.iov_len = buffer_size,
		};
		u32 peer_addr = 0;
		u16 peer_port = 0;
		ssize_t received_len;
		int ret;

		if (READ_ONCE(carrier->stopping)) {
			schedule_timeout_interruptible(1);
			continue;
		}

        if (carrier->kind == STCP_CARRIER_TCP && READ_ONCE(carrier->rust_ctx)) {
            u64 allowance_start = ktime_get_ns();
            ssize_t allowed = stcp_rust_rx_allowance(READ_ONCE(carrier->rust_ctx), buffer_size);
            atomic64_inc(&perf_rx_allowance_calls);
            atomic64_add(ktime_get_ns() - allowance_start, &perf_rx_allowance_ns);
            if (allowed < 0) {
                stcp_carrier_record_terminal_error(carrier, (int)allowed);
                while (!kthread_should_stop()) schedule_timeout_interruptible(HZ / 10 ?: 1);
                break;
            }
            if (!allowed) {
                u64 wait_start = ktime_get_ns();
                atomic64_inc(&perf_rx_allowance_zero);
                schedule_timeout_interruptible(msecs_to_jiffies(10) ?: 1);
                atomic64_add(ktime_get_ns() - wait_start, &perf_rx_wait_ns);
                continue;
            }
            vector.iov_len = (size_t)allowed;
        }
		memset(&peer, 0, sizeof(peer));
		{
			bool trace_recv = READ_ONCE(stcp_verbose_debug) &&
				 atomic_dec_if_positive(&carrier->debug_rx_budget) >= 0;

			if (trace_recv)
				pr_debug("stcp-xconnect: RX03 recv-enter cid=%llu carrier=%px socket=%px\n",
					 READ_ONCE(carrier->debug_id), carrier, READ_ONCE(carrier->socket));
		ret = kernel_recvmsg(
			carrier->socket,
			&message,
			&vector,
			1,
			vector.iov_len,
			0
		);

			if (trace_recv)
				pr_debug("stcp-xconnect: RX04 recv-exit cid=%llu carrier=%px ret=%d\n",
					 READ_ONCE(carrier->debug_id), carrier, ret);
		}

		if (ret <= 0) {
			if (carrier->kind == STCP_CARRIER_TCP && !kthread_should_stop() &&
			    !READ_ONCE(carrier->stopping)) {
				int terminal = ret < 0 ? ret : -ECONNRESET;

				pr_debug("stcp-xconnect: RX05 terminal cid=%llu carrier=%px ret=%d terminal=%d owner=%px\n",
					 READ_ONCE(carrier->debug_id), carrier, ret, terminal,
					 READ_ONCE(carrier->owner));
				stcp_carrier_record_terminal_error(carrier, terminal);
			}
			if (kthread_should_stop())
				break;

			/*
			 * TCP EOF and permanent disconnect errors are terminal.  The old
			 * code kept one kthread and its RX buffer alive forever for every
			 * closed stress-test connection.
			 */
			if (carrier->kind == STCP_CARRIER_TCP &&
			    (ret == 0 || ret == -ESHUTDOWN || ret == -ENOTCONN ||
			     ret == -ECONNRESET || ret == -EPIPE)) {
				/*
				 * Never let the receiver task exit on its own.
				 * carrier->receiver is consumed later by kthread_stop();
				 * returning here would leave a stale task pointer once the
				 * kthread bookkeeping has been released. Park until the
				 * owner performs the authoritative stop.
				 */
				while (!kthread_should_stop())
					schedule_timeout_interruptible(HZ / 10 ?: 1);
				break;
			}

			if (ret < 0 && ret != -EINTR && ret != -ERESTARTSYS &&
			    ret != -EAGAIN)
				pr_err_ratelimited("stcp: carrier recv failed: %d\n", ret);

			/* Only transient errors retry; yield instead of spinning. */
			schedule_timeout_interruptible(1);
			continue;
		}

		received_len = ret;
                if (carrier->kind == STCP_CARRIER_TCP) {
                    atomic64_inc(&perf_rx_calls);
                    atomic64_add(received_len, &perf_rx_bytes);
                }

		if (peer.ss_family == AF_INET) {
			struct sockaddr_in *sin = (struct sockaddr_in *)&peer;
			peer_addr = (__force u32)sin->sin_addr.s_addr;
			peer_port = (__force u16)sin->sin_port;
		}


		{
			void *callback_ctx;
			void *callback_owner;
			int active;

			/* Admit callbacks under the same lock that publishes stopping.
			 * Do not hold it across Rust: callbacks may send on this carrier. */
			mutex_lock(&carrier->lifecycle_lock);
			if (carrier->stopping || carrier->stopped) {
				mutex_unlock(&carrier->lifecycle_lock);
				while (!kthread_should_stop())
					schedule_timeout_interruptible(1);
				break;
			}
			callback_ctx = READ_ONCE(carrier->rust_ctx);
			callback_owner = READ_ONCE(carrier->owner);
			active = atomic_inc_return(&carrier->rx_callbacks);
			mutex_unlock(&carrier->lifecycle_lock);

			if (READ_ONCE(stcp_verbose_debug))
			no_printk("stcp-lifetime: RX-CB-ENTER cid=%llu carrier=%px ctx=%px owner=%px stopped=%d stopping=%d destroy=%d active=%d len=%zd pid=%d comm=%s\n",
			       READ_ONCE(carrier->debug_id), carrier, callback_ctx,
			       callback_owner, READ_ONCE(carrier->stopped),
			       READ_ONCE(carrier->stopping), READ_ONCE(carrier->destroy_started),
			       active, received_len, current->pid, current->comm);

			if (unlikely(!callback_ctx))
				pr_err("STCP-LIFETIME-BUG: RX callback after detach/teardown cid=%llu carrier=%px ctx=%px owner=%px destroy=%d stopping=%d\n",
				       READ_ONCE(carrier->debug_id), carrier, callback_ctx,
				       callback_owner, READ_ONCE(carrier->destroy_started),
				       READ_ONCE(carrier->stopping));

            if (callback_ctx) {
                do {
                    if (carrier->kind == STCP_CARRIER_TCP) {
                         u64 callback_start = ktime_get_ns();
                         u64 callback_elapsed;
                         ret = stcp_rust_carrier_receive_from(callback_ctx, buffer, (size_t)received_len, peer_addr, peer_port);
                         callback_elapsed = ktime_get_ns() - callback_start;
                         atomic64_inc(&perf_rx_callback_calls);
                         atomic64_add(callback_elapsed, &perf_rx_callback_ns);
                         stcp_rx_perf_record_max(callback_elapsed);
                     } else {
                         ret = stcp_rust_carrier_receive_from(callback_ctx, buffer, (size_t)received_len, peer_addr, peer_port);
                     }
                    if (carrier->kind != STCP_CARRIER_TCP || ret != -ENOMEM || kthread_should_stop() || READ_ONCE(carrier->stopping)) break;
                    schedule_timeout_interruptible(msecs_to_jiffies(10) ?: 1);
                } while (!kthread_should_stop());
            } else ret = -ESHUTDOWN;

			active = atomic_dec_return(&carrier->rx_callbacks);
			if (READ_ONCE(stcp_verbose_debug))
			no_printk("stcp-lifetime: RX-CB-EXIT cid=%llu carrier=%px ctx_now=%px owner_now=%px active=%d ret=%d pid=%d comm=%s\n",
			       READ_ONCE(carrier->debug_id), carrier,
			       READ_ONCE(carrier->rust_ctx), READ_ONCE(carrier->owner),
			       active, ret, current->pid, current->comm);
		}

		if (READ_ONCE(carrier->stopping))
			continue;
		cond_resched();

                if (ret) {
                        pr_err_ratelimited("stcp: Rust carrier receive failed: %d\n", ret);
                
                        if (carrier->kind == STCP_CARRIER_TCP &&
                            ret != -EAGAIN && ret != -ENOMEM) {
                                stcp_carrier_record_terminal_error(carrier, ret);
                
                                /*
                                 * The receiver task must remain alive until
                                 * kthread_stop() performs the authoritative stop.
                                 */
                                while (!kthread_should_stop())
                                        schedule_timeout_interruptible(
                                                msecs_to_jiffies(100) ?: 1);
                
                                break;
                        }
                }

		/* Rust queue_to_context() performs the normal wake.  Keep only the
		 * pre-attachment fallback used during handshake/accept. */
		if (!carrier->rust_ctx)
			stcp_kernel_wake_recv(carrier->owner);
	}

	kvfree_sensitive(buffer, buffer_size);
	return 0;
}

static int stcp_carrier_start_receiver(struct stcp_carrier *carrier)
{
	struct task_struct *receiver = NULL;
	int ret = 0;

	if (!carrier || !carrier->socket)
		return -EINVAL;

	pr_debug("stcp-xconnect: R01 rx-create-lock-enter cid=%llu carrier=%px socket=%px receiver=%px stopping=%d\n",
		 READ_ONCE(carrier->debug_id), carrier, READ_ONCE(carrier->socket),
		 READ_ONCE(carrier->receiver), READ_ONCE(carrier->stopping));

	mutex_lock(&carrier->lifecycle_lock);

	if (carrier->stopping) {
		ret = -ESHUTDOWN;
		goto out_unlock;
	}

	if (carrier->receiver)
		goto out_unlock;

	/*
	 * Create the worker stopped, publish carrier->receiver while holding the
	 * lifecycle mutex, then drop the mutex before waking it.  kthread_run()
	 * can schedule the worker immediately while this mutex is still held,
	 * which makes the exact connect/RX interleaving unnecessarily difficult
	 * to reason about and used to leave a small publication window during
	 * cross-host handshakes.
	 */
	pr_debug("stcp-xconnect: R02 kthread-create-enter cid=%llu carrier=%px\n",
		 READ_ONCE(carrier->debug_id), carrier);
	receiver = kthread_create(
		stcp_receiver_thread,
		carrier,
		"stcp-rx/%p",
		carrier
	);

	if (IS_ERR(receiver)) {
		ret = PTR_ERR(receiver);
		pr_debug("stcp-xconnect: R03 kthread-create-failed cid=%llu carrier=%px ret=%d\n",
			 READ_ONCE(carrier->debug_id), carrier, ret);
		goto out_unlock;
	}

	carrier->receiver = receiver;
	pr_debug("stcp-xconnect: R03 rx-published cid=%llu carrier=%px receiver=%px\n",
		 READ_ONCE(carrier->debug_id), carrier, receiver);

 out_unlock:
	if (!ret && receiver && !IS_ERR(receiver)) {
		pr_debug("stcp-xconnect: R04 rx-wake cid=%llu carrier=%px receiver=%px\n",
			 READ_ONCE(carrier->debug_id), carrier, receiver);
		wake_up_process(receiver);
	}
	mutex_unlock(&carrier->lifecycle_lock);

	pr_debug("stcp-xconnect: R05 rx-start-return cid=%llu carrier=%px ret=%d receiver=%px\n",
		 READ_ONCE(carrier->debug_id), carrier, ret, READ_ONCE(carrier->receiver));
	return ret;
}

struct stcp_carrier *stcp_carrier_create(
	enum stcp_carrier_kind kind,
	void *rust_ctx,
	void *owner
)
{
	struct stcp_carrier *carrier;
	int socket_type;
	int protocol;
	int ret;

	carrier = kzalloc(sizeof(*carrier), GFP_KERNEL);
	if (!carrier)
		return ERR_PTR(-ENOMEM);

	carrier->kind = kind;
	carrier->debug_id = (u64)atomic64_inc_return(&stcp_carrier_debug_seq);
	atomic_set(&carrier->rx_callbacks, 0);
	atomic_set(&carrier->debug_rx_budget, 16);
	atomic_set(&carrier->debug_tx_budget, 16);
	atomic_set(&carrier->terminal_error, 0);
	carrier->destroy_started = false;
	carrier->rust_ctx = rust_ctx;
	carrier->owner = owner;
	refcount_set(&carrier->refs, 1);
	mutex_init(&carrier->lifecycle_lock);
	init_completion(&carrier->stop_done);
	atomic_set(&carrier->active_sends, 0);
	init_waitqueue_head(&carrier->send_wait);
	mutex_init(&carrier->test_lock);

	switch (kind) {
	case STCP_CARRIER_TCP:
		socket_type = SOCK_STREAM;
		protocol = IPPROTO_TCP;
		break;
	case STCP_CARRIER_UDP:
		socket_type = SOCK_DGRAM;
		protocol = IPPROTO_UDP;
		break;
	default:
		kfree(carrier);
		return ERR_PTR(-EPROTONOSUPPORT);
	}

	ret = sock_create_kern(&init_net, AF_INET, socket_type, protocol, &carrier->socket);
	if (ret) {
		kfree(carrier);
		return ERR_PTR(ret);
	}
	if (kind == STCP_CARRIER_TCP) {
		/* Before bind so accepted TCP children inherit address reuse.
		 * This does not enable SO_REUSEPORT or sharing active listeners. */
		sock_set_reuseaddr(carrier->socket->sk);
		stcp_tune_tcp_socket(carrier->socket);
	} else
		stcp_tune_udp_socket(carrier->socket);
	return carrier;
}

struct stcp_carrier *stcp_carrier_create_udp_child(
	struct stcp_carrier *listener,
	void *child_rust_ctx,
	u32 peer_addr,
	u16 peer_port
)
{
	struct stcp_carrier *child;

	if (!listener || listener->kind != STCP_CARRIER_UDP ||
	    !child_rust_ctx || !peer_port)
		return ERR_PTR(-EINVAL);

	child = kzalloc(sizeof(*child), GFP_KERNEL);
	if (!child)
		return ERR_PTR(-ENOMEM);

	/*
	 * Acquire the parent reference only while the listener is live.  This
	 * prevents accept racing root teardown from resurrecting a zero refcount.
	 */
	mutex_lock(&listener->lifecycle_lock);
	if (listener->stopping || !listener->socket ||
	    !refcount_inc_not_zero(&listener->refs)) {
		mutex_unlock(&listener->lifecycle_lock);
		kfree(child);
		return ERR_PTR(-ESHUTDOWN);
	}
	mutex_unlock(&listener->lifecycle_lock);
	mutex_init(&child->lifecycle_lock);
	init_completion(&child->stop_done);
	atomic_set(&child->active_sends, 0);
	init_waitqueue_head(&child->send_wait);
	mutex_init(&child->test_lock);
	child->kind = STCP_CARRIER_UDP;
	child->debug_id = (u64)atomic64_inc_return(&stcp_carrier_debug_seq);
	atomic_set(&child->rx_callbacks, 0);
	atomic_set(&child->debug_rx_budget, 16);
	atomic_set(&child->debug_tx_budget, 16);
	atomic_set(&child->terminal_error, 0);
	child->destroy_started = false;
	/* UDP children borrow the root socket through parent; never copy it. */
	child->socket = NULL;
	child->parent = listener;
	child->rust_ctx = child_rust_ctx;
	child->owner = NULL;
	child->connected = true;
	child->has_peer = true;
	stcp_sockaddr(peer_addr, peer_port, &child->peer);

	return child;
}

/* Keep Linux ERR_PTR values on the C side of the Rust FFI boundary. */
int stcp_carrier_create_udp_child_checked(
	struct stcp_carrier *listener,
	void *child_rust_ctx,
	u32 peer_addr,
	u16 peer_port,
	struct stcp_carrier **out_child
)
{
	struct stcp_carrier *child;

	if (!out_child)
		return -EINVAL;
	*out_child = NULL;

	child = stcp_carrier_create_udp_child(
		listener, child_rust_ctx, peer_addr, peer_port);
	if (IS_ERR(child))
		return PTR_ERR(child);
	if (!child)
		return -ENOMEM;

	*out_child = child;
	return 0;
}

void stcp_carrier_set_owner(
	struct stcp_carrier *carrier,
	void *owner
)
{
	if (carrier)
		carrier->owner = owner;
}

int stcp_carrier_last_error(const struct stcp_carrier *carrier)
{
	if (!carrier)
		return -EINVAL;

	return atomic_read(&carrier->terminal_error);
}

static void stcp_carrier_record_terminal_error(
	struct stcp_carrier *carrier,
	int error
)
{
	if (!carrier || carrier->kind != STCP_CARRIER_TCP || error >= 0)
		return;

	/* Preserve the first transport failure: it is the most useful cause for
	 * connect()/release diagnostics.  Publish disconnected before waking the
	 * owner so a waiter cannot re-enter the dead TCP transport. */
	atomic_cmpxchg(&carrier->terminal_error, 0, error);
	WRITE_ONCE(carrier->connected, false);
	if (READ_ONCE(carrier->owner))
		stcp_kernel_wake_recv(READ_ONCE(carrier->owner));
}

int stcp_carrier_get_endpoints(
	struct stcp_carrier *carrier,
	u32 *local_addr,
	u16 *local_port,
	u32 *peer_addr,
	u16 *peer_port
)
{
	struct sockaddr_storage local = { 0 };
	struct sockaddr_storage peer = { 0 };
	struct sockaddr_in *local4 = (struct sockaddr_in *)&local;
	struct sockaddr_in *peer4 = (struct sockaddr_in *)&peer;
	int ret;

	if (!carrier || !carrier->socket || !local_addr || !local_port ||
	    !peer_addr || !peer_port)
		return -EINVAL;

	/* kernel_getsockname()/kernel_getpeername() return the sockaddr length
	 * on success on current kernels, not necessarily zero.  Treating any
	 * positive length as an error made STCP ->accept() return +16 after it
	 * had already accepted and destroyed the TCP carrier.  The generic
	 * socket layer considers positive protocol-accept return values success,
	 * leaving userspace with an fd whose newsock->sk was never initialized. */
	ret = kernel_getsockname(carrier->socket, (struct sockaddr *)&local);
	if (ret < 0)
		return ret;
	ret = kernel_getpeername(carrier->socket, (struct sockaddr *)&peer);
	if (ret < 0)
		return ret;
	if (local4->sin_family != AF_INET || peer4->sin_family != AF_INET)
		return -EAFNOSUPPORT;

	*local_addr = (__force u32)local4->sin_addr.s_addr;
	*local_port = (__force u16)local4->sin_port;
	*peer_addr = (__force u32)peer4->sin_addr.s_addr;
	*peer_port = (__force u16)peer4->sin_port;
	return 0;
}

/* UDP children have no receiver of their own; their Rust demux must
 * be unregistered and drained by the caller before destroying them. */
bool stcp_carrier_quiesce(struct stcp_carrier *carrier)
{
	return !carrier || carrier->parent || stcp_carrier_stop_root(carrier);
}

void stcp_carrier_destroy(struct stcp_carrier *carrier)
{
	if (!carrier)
		return;

	WRITE_ONCE(carrier->destroy_started, true);
	no_printk("stcp-lifetime: CARRIER-DESTROY cid=%llu carrier=%px parent=%px ctx=%px owner=%px receiver=%px rx_active=%d pid=%d comm=%s\n",
	       READ_ONCE(carrier->debug_id), carrier, READ_ONCE(carrier->parent),
	       READ_ONCE(carrier->rust_ctx), READ_ONCE(carrier->owner),
	       READ_ONCE(carrier->receiver), atomic_read(&carrier->rx_callbacks),
	       current->pid, current->comm);

	if (carrier->parent) {
		struct stcp_carrier *parent = carrier->parent;
		carrier->parent = NULL;
		carrier->socket = NULL;
		kfree_sensitive(carrier->held_frame);
		carrier->held_frame = NULL;
		carrier->held_frame_len = 0;
		kfree(carrier);
		stcp_carrier_put_root(parent);
		return;
	}

	/*
	 * A root/listener release must stop RX immediately, before its Rust
	 * context is freed.  Child references keep only the inert root object
	 * alive until their own release.
	 */
	if (stcp_carrier_stop_root(carrier))
		stcp_carrier_put_root(carrier);
}

enum stcp_carrier_kind stcp_carrier_get_kind(
	const struct stcp_carrier *carrier
)
{
	return carrier ? carrier->kind : 0;
}

bool stcp_carrier_needs_reliability(const struct stcp_carrier *carrier)
{
	return carrier && carrier->kind == STCP_CARRIER_UDP;
}

int stcp_carrier_bind(struct stcp_carrier *carrier, u32 address, u16 port)
{
	struct sockaddr_storage socket_address;
	int ret;

	if (!carrier || carrier->parent)
		return -EINVAL;
	if (carrier->stopping || !carrier->socket)
		return -ESHUTDOWN;
	ret = stcp_sockaddr(address, port, &socket_address);
	if (ret)
		return ret;
	return kernel_bind(
		carrier->socket,
		STCP_KERNEL_BIND_SOCKADDR(&socket_address),
		sizeof(struct sockaddr_in)
	);
}

__poll_t stcp_carrier_poll(struct stcp_carrier *carrier,
                           struct file *file, poll_table *wait)
{
        if (!carrier || !carrier->socket)
                return EPOLLERR;

        if (carrier->kind != STCP_CARRIER_TCP || !carrier->listening)
                return 0;

        /* Register the outer STCP file with the TCP socket wait queue. */
        return carrier->socket->ops->poll(file, carrier->socket, wait);
}

int stcp_carrier_listen(struct stcp_carrier *carrier, int backlog)
{
	if (!carrier || carrier->parent)
		return -EINVAL;
	if (carrier->stopping || !carrier->socket)
		return -ESHUTDOWN;

	carrier->listening = true;
	if (carrier->kind == STCP_CARRIER_UDP)
		return stcp_carrier_start_receiver(carrier);

	return kernel_listen(carrier->socket, backlog);
}

int stcp_carrier_connect(
	struct stcp_carrier *carrier,
	u32 address,
	u16 port,
	int flags
)
{
	struct sockaddr_storage socket_address;
	int ret;

	if (!carrier || carrier->parent)
		return -EINVAL;
	if (carrier->stopping || !carrier->socket)
		return -ESHUTDOWN;
	ret = stcp_sockaddr(address, port, &socket_address);
	if (ret)
		return ret;

	ret = kernel_connect(
		carrier->socket,
		STCP_KERNEL_SOCKADDR(&socket_address),
		sizeof(struct sockaddr_in),
		flags
	);
	if (ret)
		return ret;

	carrier->peer = socket_address;
	carrier->has_peer = true;
	atomic_set(&carrier->terminal_error, 0);
	/* The socket was already tuned immediately after creation. Repeating
	 * tcp_sock_set_nodelay() here races teardown after failed/aborted connects
	 * and was observed by KASAN as a slab-use-after-free. */
	carrier->connected = true;
	return 0;
}


int stcp_carrier_accept_unattached(
	struct stcp_carrier *listener,
	struct stcp_carrier **out_child,
	int flags
)
{
	struct stcp_carrier *child;
	struct socket *accepted = NULL;
	int ret;

	if (!listener || !out_child)
		return -EINVAL;
	*out_child = NULL;
	if (listener->kind != STCP_CARRIER_TCP)
		return -EOPNOTSUPP;

	ret = kernel_accept(listener->socket, &accepted, flags);
	if (ret)
		return ret;

	child = kzalloc(sizeof(*child), GFP_KERNEL);
	if (!child) {
		sock_release(accepted);
		return -ENOMEM;
	}

	child->kind = STCP_CARRIER_TCP;
	child->debug_id = (u64)atomic64_inc_return(&stcp_carrier_debug_seq);
	atomic_set(&child->rx_callbacks, 0);
	atomic_set(&child->debug_rx_budget, 16);
	atomic_set(&child->debug_tx_budget, 16);
	atomic_set(&child->terminal_error, 0);
	child->destroy_started = false;
	child->socket = accepted;
	child->connected = true;
	stcp_tune_tcp_socket(child->socket);
	refcount_set(&child->refs, 1);
	mutex_init(&child->lifecycle_lock);
	init_completion(&child->stop_done);
	atomic_set(&child->active_sends, 0);
	init_waitqueue_head(&child->send_wait);
	mutex_init(&child->test_lock);

	*out_child = child;
	return 0;
}

void stcp_carrier_attach(
	struct stcp_carrier *carrier,
	void *rust_ctx,
	void *owner
)
{
	if (!carrier)
		return;
	WRITE_ONCE(carrier->rust_ctx, rust_ctx);
	WRITE_ONCE(carrier->owner, owner);
}


int stcp_carrier_accept(
	struct stcp_carrier *listener,
	void *child_rust_ctx,
	void *child_owner,
	struct stcp_carrier **out_child,
	int flags
)
{
	struct stcp_carrier *child;
	int ret;

	if (!listener || !out_child)
		return -EINVAL;
	*out_child = NULL;

	if (listener->kind == STCP_CARRIER_UDP) {
		child = stcp_rust_get_carrier(child_rust_ctx);
		if (child) {
			stcp_carrier_set_owner(child, child_owner);
			*out_child = child;
			return 0;
		}

		/* Fallback for legacy children created before early UDP carrier setup. */
		{
			u32 peer_addr;
			u16 peer_port;

			ret = stcp_rust_get_udp_peer(child_rust_ctx, &peer_addr, &peer_port);
			if (ret)
				return ret;

			child = stcp_carrier_create_udp_child(
				listener, child_rust_ctx, peer_addr, peer_port);
			if (IS_ERR(child))
				return PTR_ERR(child);

			stcp_carrier_set_owner(child, child_owner);
			*out_child = child;
			return 0;
		}
	}

	ret = stcp_carrier_accept_unattached(listener, &child, flags);
	if (ret)
		return ret;

	stcp_carrier_attach(child, child_rust_ctx, child_owner);
	*out_child = child;
	return 0;
}

int stcp_carrier_start_receiver_thread(struct stcp_carrier *carrier)
{
	if (!carrier)
		return -EINVAL;
	if (carrier->kind == STCP_CARRIER_UDP && carrier->parent)
		return 0;
	return stcp_carrier_start_receiver(carrier);
}

ssize_t stcp_carrier_send(
	struct stcp_carrier *carrier,
	const u8 *data,
	size_t len,
	int flags
)
{
	struct msghdr message = { .msg_flags = flags | MSG_NOSIGNAL };
	struct kvec vector;
	size_t position = 0;
	ssize_t send_result = 0;

	if (!carrier)
		return -EINVAL;
	if (!data && len)
		return -EINVAL;

	if (carrier->kind == STCP_CARRIER_UDP) {
		ssize_t ret;

		if (!READ_ONCE(carrier->connected))
			return -ENOTCONN;
		bool data_frame;

		if (!carrier->has_peer)
			return -ENOTCONN;

		data_frame = stcp_is_data_frame(data, len);

		/* Normal production path: avoid the fault-injection mutex entirely. */
		if (!stcp_test_active())
			return stcp_udp_send_one(carrier, data, len, flags);

		/* Pretend success: reliability must recover intentionally lost frames. */
		if (data_frame &&
		    (stcp_test_should_drop_data() ||
		     stcp_test_should_drop_percent()))
			return (ssize_t)len;

		if (data_frame) {
			u32 delay_ms = stcp_test_take_delay_ms();

			if (delay_ms)
				msleep(delay_ms);
		}

		mutex_lock(&carrier->test_lock);

		/*
		 * Hold the first DATA frame. The next DATA frame is sent first and the
		 * held frame second, creating deterministic packet reordering.
		 */
		if (data_frame && !carrier->held_frame &&
		    stcp_test_should_reorder_data()) {
			carrier->held_frame = kmemdup(data, len, GFP_KERNEL);
			if (!carrier->held_frame) {
				mutex_unlock(&carrier->test_lock);
				return -ENOMEM;
			}
			carrier->held_frame_len = len;
			mutex_unlock(&carrier->test_lock);
			return (ssize_t)len;
		}

		ret = stcp_udp_send_one(carrier, data, len, flags);
		if (ret >= 0 && data_frame && carrier->held_frame) {
			ssize_t held_ret = stcp_udp_send_one(
				carrier,
				carrier->held_frame,
				carrier->held_frame_len,
				flags
			);
			kfree_sensitive(carrier->held_frame);
			carrier->held_frame = NULL;
			carrier->held_frame_len = 0;
			if (held_ret < 0)
				ret = held_ret;
		}

		if (ret >= 0 && data_frame && stcp_test_should_duplicate_data()) {
			ssize_t duplicate_ret = stcp_udp_send_one(carrier, data, len, flags);
			if (duplicate_ret < 0)
				ret = duplicate_ret;
		}

		mutex_unlock(&carrier->test_lock);
		return ret;
	}

	/*
	 * Protect the TCP socket against concurrent close.  release() waits for
	 * active_sends to reach zero before beginning the FIN sequence.  Snapshot
	 * the socket under the same lock; all send iterations then use that exact
	 * socket while active_sends pins the carrier's transport lifetime.
	 */
	{
		struct socket *send_socket;
		bool trace_send = READ_ONCE(stcp_verbose_debug) &&
			     atomic_dec_if_positive(&carrier->debug_tx_budget) >= 0;

		if (trace_send)
		pr_debug("stcp-xconnect: TX01 send-lock-enter cid=%llu carrier=%px len=%zu stopping=%d connected=%d socket=%px\n",
			 READ_ONCE(carrier->debug_id), carrier, len, READ_ONCE(carrier->stopping),
			 READ_ONCE(carrier->connected), READ_ONCE(carrier->socket));
		mutex_lock(&carrier->lifecycle_lock);
		if (carrier->stopping || !carrier->socket || !carrier->connected) {
			mutex_unlock(&carrier->lifecycle_lock);
			return -ESHUTDOWN;
		}
		send_socket = carrier->socket;
		atomic_inc(&carrier->active_sends);
		mutex_unlock(&carrier->lifecycle_lock);

		if (trace_send)
		pr_debug("stcp-xconnect: TX02 send-active cid=%llu carrier=%px socket=%px active=%d len=%zu\n",
			 READ_ONCE(carrier->debug_id), carrier, send_socket,
			 atomic_read(&carrier->active_sends), len);

		while (position < len) {
		int ret;
		vector.iov_base = (void *)(data + position);
		vector.iov_len = len - position;
		if (trace_send)
		pr_debug("stcp-xconnect: TX03 kernel-send-enter cid=%llu carrier=%px socket=%px pos=%zu remain=%zu\n",
			 READ_ONCE(carrier->debug_id), carrier, send_socket, position, len - position);
		ret = kernel_sendmsg(
			send_socket,
			&message,
			&vector,
			1,
			len - position
		);
		if (trace_send)
		pr_debug("stcp-xconnect: TX04 kernel-send-exit cid=%llu carrier=%px ret=%d pos=%zu\n",
			 READ_ONCE(carrier->debug_id), carrier, ret, position);
		if (ret < 0) {
			send_result = ret;
			break;
		}
		if (ret == 0) {
			send_result = -EPIPE;
			break;
		}
		position += (size_t)ret;
	}

		if (atomic_dec_and_test(&carrier->active_sends))
			wake_up_all(&carrier->send_wait);
		if (trace_send)
		pr_debug("stcp-xconnect: TX05 send-done cid=%llu carrier=%px result=%zd bytes=%zu active=%d\n",
			 READ_ONCE(carrier->debug_id), carrier, send_result, position,
			 atomic_read(&carrier->active_sends));
	}

	if (send_result < 0) {
		stcp_carrier_record_terminal_error(carrier, (int)send_result);
		pr_debug("stcp-xconnect: TX06 send-return-error cid=%llu carrier=%px error=%zd terminal=%d connected=%d\n",
			 READ_ONCE(carrier->debug_id), carrier, send_result,
			 atomic_read(&carrier->terminal_error), READ_ONCE(carrier->connected));
		return send_result;
	}
	if (READ_ONCE(stcp_verbose_debug))
	pr_debug("stcp-xconnect: TX06 send-return-ok cid=%llu carrier=%px bytes=%zu\n",
		 READ_ONCE(carrier->debug_id), carrier, position);
	return (ssize_t)position;
}

static bool stcp_tcp_tx_drained(struct sock *sk)
{
	if (!sk)
		return true;

	/* sk_wmem_alloc includes one reference owned by the socket itself. */
	return sk_wmem_alloc_get(sk) <= 1;
}

static bool stcp_tcp_fin_acknowledged(struct sock *sk)
{
	u8 state;

	if (!sk)
		return true;

	state = READ_ONCE(sk->sk_state);
	return state != TCP_FIN_WAIT1 &&
	       state != TCP_CLOSING &&
	       state != TCP_LAST_ACK;
}

/* A second shutdown does not abort TCP_LAST_ACK. Arm abortive close only
 * after the bounded graceful wait failed. The existing final-free path
 * still owns sock_release(), after RX and send callbacks have stopped.
 */
static void stcp_tcp_arm_close_abort(struct socket *socket)
{
	struct sock *sk = socket->sk;

	lock_sock(sk);
	sk->sk_lingertime = 0;
	sock_set_flag(sk, SOCK_LINGER);
	release_sock(sk);
}

int stcp_carrier_graceful_close(
	struct stcp_carrier *carrier,
	unsigned int drain_timeout_ms,
	unsigned int fin_timeout_ms
)
{
	struct socket *socket;
	struct sock *sk;
	long sends_idle;
	long drained;
	long fin_acked;
	int shutdown_ret;

	if (!carrier || carrier->parent || carrier->kind != STCP_CARRIER_TCP)
		return 0;

	mutex_lock(&carrier->lifecycle_lock);
	if (carrier->stopping || carrier->stopped || !carrier->socket ||
	    carrier->listening) {
		mutex_unlock(&carrier->lifecycle_lock);
		return 0;
	}
	socket = carrier->socket;
	sk = socket->sk;
	/* Peer EOF clears connected but CLOSE_WAIT still needs our FIN.
	 * Keep the bounded drain/FIN wait for that half-closed connection. */
	if (!READ_ONCE(carrier->connected) &&
	    READ_ONCE(sk->sk_state) != TCP_CLOSE_WAIT) {
		mutex_unlock(&carrier->lifecycle_lock);
		return 0;
	}
	mutex_unlock(&carrier->lifecycle_lock);

	atomic64_inc(&stcp_tcp_close_started);

	/* First wait for all STCP kernel_sendmsg() callers to return. */
	sends_idle = wait_event_timeout(
		carrier->send_wait,
		atomic_read(&carrier->active_sends) == 0,
		msecs_to_jiffies(max_t(unsigned int, drain_timeout_ms, 1))
	);
	if (!sends_idle)
		pr_warn_ratelimited(
			"stcp: TCP close active-send timeout active_sends=%d\n",
			atomic_read(&carrier->active_sends)
		);

	/* TCP socket callbacks wake TASK_INTERRUPTIBLE waiters. */
	/* Then wait for the TCP write queue to be acknowledged before FIN. */
	drained = wait_event_interruptible_timeout(
		*sk_sleep(sk),
		stcp_tcp_tx_drained(sk),
		msecs_to_jiffies(max_t(unsigned int, drain_timeout_ms, 1))
	);
	if (drained < 0) {
		stcp_tcp_arm_close_abort(socket);
		return (int)drained;
	}

	if (drained) {
		atomic64_inc(&stcp_tcp_close_drained);
	} else {
		atomic64_inc(&stcp_tcp_close_drain_timeouts);
		pr_warn_ratelimited(
			"stcp: TCP close drain timeout state=%u wmem=%d active_sends=%d\n",
			READ_ONCE(sk->sk_state),
			sk_wmem_alloc_get(sk),
			atomic_read(&carrier->active_sends)
		);
	}

	shutdown_ret = kernel_sock_shutdown(socket, SHUT_WR);
	if (shutdown_ret && shutdown_ret != -ENOTCONN)
		pr_debug("stcp: TCP SHUT_WR returned %d\n", shutdown_ret);

	/* Wait only for FIN acknowledgement. FIN-WAIT-2 is acceptable here. */
	fin_acked = wait_event_interruptible_timeout(
		*sk_sleep(sk),
		stcp_tcp_fin_acknowledged(sk),
		msecs_to_jiffies(max_t(unsigned int, fin_timeout_ms, 1))
	);
	if (fin_acked < 0) {
		stcp_tcp_arm_close_abort(socket);
		kernel_sock_shutdown(socket, SHUT_RDWR);
		return (int)fin_acked;
	}

	if (fin_acked) {
		atomic64_inc(&stcp_tcp_close_fin_acked);
	} else {
		atomic64_inc(&stcp_tcp_close_fin_timeouts);
		pr_warn_ratelimited(
			"stcp: TCP FIN acknowledgement timeout state=%u wmem=%d; arming abortive close\n",
			READ_ONCE(sk->sk_state),
			sk_wmem_alloc_get(sk)
		);
		stcp_tcp_arm_close_abort(socket);
		kernel_sock_shutdown(socket, SHUT_RDWR);
	}

	pr_debug(
		"stcp: TCP close stats started=%lld drained=%lld drain_to=%lld fin_ack=%lld fin_to=%lld\n",
		(long long)atomic64_read(&stcp_tcp_close_started),
		(long long)atomic64_read(&stcp_tcp_close_drained),
		(long long)atomic64_read(&stcp_tcp_close_drain_timeouts),
		(long long)atomic64_read(&stcp_tcp_close_fin_acked),
		(long long)atomic64_read(&stcp_tcp_close_fin_timeouts)
	);

	return shutdown_ret;
}

void stcp_carrier_shutdown(struct stcp_carrier *carrier, int how)
{
	if (!carrier || !carrier->socket)
		return;
	if (carrier->kind == STCP_CARRIER_UDP)
		return;
	kernel_sock_shutdown(carrier->socket, how);
}
