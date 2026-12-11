#include <linux/err.h>
#include <linux/errno.h>
#include <linux/module.h>
#include <linux/net.h>
#include <linux/slab.h>
#include <linux/jiffies.h>
#include <linux/workqueue.h>

#include <net/sock.h>
#include <net/net_namespace.h>

#include "stcp.h"
#include "stcp_carrier.h"
#include "stcp_proto.h"
#include "stcp_rust_ffi.h"
#include "stcp_socket.h"
#include "stcp_users.h"

static int stcp_socket_to_carrier(int type, int protocol,
                                 enum stcp_carrier_kind *kind)
{
	if (protocol != IPPROTO_STCP)
		return -EPROTONOSUPPORT;

	switch (type) {
	case SOCK_STREAM:
		*kind = STCP_CARRIER_TCP;
		return 0;
	case SOCK_DGRAM:
		*kind = STCP_CARRIER_UDP;
		return 0;
	default:
		return -ESOCKTNOSUPPORT;
	}
}

static int stcp_proto_hash(struct sock *sk)
{
	return 0;
}

static void stcp_proto_unhash(struct sock *sk)
{
	/* STCP does not use a kernel socket hash table yet. */
}

static void stcp_proto_destroy(struct sock *sk)
{
	/* Rust context is released by stcp_release(). */
}


#define STCP_RETRANSMIT_INTERVAL_MS 20

static atomic64_t stcp_lifetime_seq = ATOMIC64_INIT(0);

static void stcp_retransmit_workfn(struct work_struct *work)
{
	struct stcp_sock *ssk;
	void *rust_ctx;
	int active;
	bool requeued = false;
	int tick_rc;

	ssk = container_of(
		to_delayed_work(work),
		struct stcp_sock,
		retransmit_work
	);

	active = atomic_inc_return(&ssk->retransmit_callbacks);
	no_printk("stcp-lifetime: RETX-ENTER id=%llu ssk=%px sk=%px ctx=%px carrier=%px "
	       "started=%d teardown=%d active=%d pid=%d comm=%s\n",
	       READ_ONCE(ssk->lifetime_id), ssk, &ssk->sk,
	       READ_ONCE(ssk->rust_ctx), READ_ONCE(ssk->carrier),
	       READ_ONCE(ssk->retransmit_work_started),
	       READ_ONCE(ssk->teardown_started), active,
	       current->pid, current->comm);

	/* A queued callback may enter during cancellation; do not admit a tick. */
	spin_lock(&ssk->retransmit_lock);
	if (ssk->retransmit_stopped || READ_ONCE(ssk->teardown_started) ||
	    !ssk->retransmit_work_started) {
		spin_unlock(&ssk->retransmit_lock);
		goto out;
	}
	rust_ctx = READ_ONCE(ssk->rust_ctx);
	if (!rust_ctx)
		WRITE_ONCE(ssk->retransmit_work_started, false);
	spin_unlock(&ssk->retransmit_lock);
	if (!rust_ctx)
		goto out;

	tick_rc = stcp_rust_tick(rust_ctx);
	if (tick_rc < 0)
		pr_warn_ratelimited("STCP_RETX_TICK_ERROR rc=%d\n", tick_rc);

	spin_lock(&ssk->retransmit_lock);
	if (!ssk->retransmit_stopped &&
	    (tick_rc > 0 || tick_rc == -EAGAIN || tick_rc == -ENOMEM) &&
	    READ_ONCE(ssk->retransmit_work_started) &&
	    !READ_ONCE(ssk->teardown_started) &&
	    READ_ONCE(ssk->rust_ctx) == rust_ctx) {
		mod_delayed_work(
			system_dfl_wq,
			&ssk->retransmit_work,
			msecs_to_jiffies(STCP_RETRANSMIT_INTERVAL_MS)
		);
		requeued = true;
	} else {
		WRITE_ONCE(ssk->retransmit_work_started, false);
	}
	spin_unlock(&ssk->retransmit_lock);

out:
	active = atomic_dec_return(&ssk->retransmit_callbacks);
	no_printk("stcp-lifetime: RETX-EXIT id=%llu ssk=%px ctx=%px carrier=%px "
	       "started=%d teardown=%d active=%d requeued=%d pid=%d comm=%s\n",
	       READ_ONCE(ssk->lifetime_id), ssk,
	       READ_ONCE(ssk->rust_ctx), READ_ONCE(ssk->carrier),
	       READ_ONCE(ssk->retransmit_work_started),
	       READ_ONCE(ssk->teardown_started), active, requeued,
	       current->pid, current->comm);
}

void stcp_start_retransmit_work(struct stcp_sock *ssk)
{
	struct stcp_carrier *carrier;

	if (!ssk)
		return;

	spin_lock(&ssk->retransmit_lock);
	if (ssk->retransmit_stopped || READ_ONCE(ssk->teardown_started) ||
	    !READ_ONCE(ssk->rust_ctx))
		goto unlock;

	/*
	 * STCP retransmission is required only for the UDP carrier. TCP already
	 * provides reliable ordered delivery and carrier RX drives handshake/data
	 * parsing synchronously through queue_to_context().
	 *
	 * Previously every TCP socket queued this 20 ms delayed work forever.
	 * tick() correctly skipped reliability for TCP but returned true, causing
	 * the worker to requeue at 50 Hz until release(). Apart from needless CPU
	 * and printk/netconsole load, that created a teardown race where a pending
	 * TCP worker could enter after teardown_started was set.
	 */
	carrier = READ_ONCE(ssk->carrier);
	if (!carrier || !stcp_carrier_needs_reliability(carrier))
		goto unlock;

	/* Do not queue the same delayed work twice. */
	if (ssk->retransmit_work_started)
		goto unlock;
	WRITE_ONCE(ssk->retransmit_work_started, true);

	mod_delayed_work(
		system_dfl_wq,
		&ssk->retransmit_work,
		msecs_to_jiffies(STCP_RETRANSMIT_INTERVAL_MS)
	);
unlock:
	spin_unlock(&ssk->retransmit_lock);
}

void stcp_stop_retransmit_work(struct stcp_sock *ssk)
{
	if (!ssk)
		return;

	/*
	 * Clear the run flag first.  A callback already executing on another CPU
	 * will then return without requeueing itself.  Always cancel synchronously:
	 * the flag may already be false while delayed_work is still pending.
	 */
	no_printk("stcp-lifetime: RETX-STOP-ENTER id=%llu ssk=%px active=%d pending=%d teardown=%d\n",
	       READ_ONCE(ssk->lifetime_id), ssk,
	       atomic_read(&ssk->retransmit_callbacks),
	       delayed_work_pending(&ssk->retransmit_work),
	       READ_ONCE(ssk->teardown_started));
	spin_lock(&ssk->retransmit_lock);
	ssk->retransmit_stopped = true;
	WRITE_ONCE(ssk->retransmit_work_started, false);
	spin_unlock(&ssk->retransmit_lock);
	cancel_delayed_work_sync(&ssk->retransmit_work);
	no_printk("stcp-lifetime: RETX-STOP-EXIT id=%llu ssk=%px active=%d pending=%d teardown=%d\n",
	       READ_ONCE(ssk->lifetime_id), ssk,
	       atomic_read(&ssk->retransmit_callbacks),
	       delayed_work_pending(&ssk->retransmit_work),
	       READ_ONCE(ssk->teardown_started));
	WARN_ON_ONCE(atomic_read(&ssk->retransmit_callbacks) != 0);
}

struct proto stcp_proto = {
	.name     = "STCP",
	.owner    = THIS_MODULE,
	.obj_size = sizeof(struct stcp_sock),
	.hash     = stcp_proto_hash,
	.unhash   = stcp_proto_unhash,
	.destroy  = stcp_proto_destroy,
};

static int stcp_create(
	struct net *net,
	struct socket *sock,
	int protocol,
	int kern
)
{
	enum stcp_carrier_kind carrier_kind;
	struct stcp_sock *ssk;
	struct sock *sk;
	void *rust_ctx = NULL;
	int ret;

	if (!sock)
		return -EINVAL;

	/* AUD19-02: carriers and Rust registries currently belong to init_net.
	 * Reject other namespaces before allocating any socket/session state.
	 * Full netns support requires per-net registries and admission budgets.
	 */
	if (!net_eq(net, &init_net))
		return -EAFNOSUPPORT;

	ret = stcp_socket_to_carrier(sock->type, protocol, &carrier_kind);
	if (ret)
		return ret;

	pr_info("stcp: create type=%d protocol=%d carrier=%s\n",
		sock->type, protocol,
		carrier_kind == STCP_CARRIER_UDP ? "udp" : "tcp");

	sk = sk_alloc(
		net,
		PF_STCP,
		GFP_KERNEL,
		&stcp_proto,
		kern
	);
	if (!sk)
		return -ENOMEM;

	sock_init_data(sock, sk);
	/* Public socket protocol is independent of the Rust carrier ID. */
	sk->sk_protocol = protocol;
	sock->ops = &stcp_proto_ops;
	sock->state = SS_UNCONNECTED;

	ssk = stcp_sk(sk);
	ssk->rust_ctx = NULL;
	ssk->carrier = NULL;
	init_waitqueue_head(&ssk->accept_wq);
	init_waitqueue_head(&ssk->recv_wq);
	INIT_DELAYED_WORK(&ssk->retransmit_work, stcp_retransmit_workfn);
	ssk->retransmit_work_started = false;
	ssk->lifetime_id = (u64)atomic64_inc_return(&stcp_lifetime_seq);
	spin_lock_init(&ssk->retransmit_lock);
	ssk->retransmit_stopped = false;
	ssk->teardown_started = false;
	atomic_set(&ssk->retransmit_callbacks, 0);
	atomic_set(&ssk->recv_callbacks, 0);
	init_waitqueue_head(&ssk->recv_drain_wq);
	no_printk("stcp-lifetime: SOCK-CREATE id=%llu ssk=%px sk=%px sock=%px pid=%d comm=%s\n",
	       ssk->lifetime_id, ssk, sk, sock, current->pid, current->comm);
	mutex_init(&ssk->connect_lock);
	ssk->connect_address = 0;
	ssk->connect_port = 0;
	ssk->connect_deadline = 0;
	ssk->connect_error = 0;
	mutex_init(&ssk->tx_lock);
	mutex_init(&ssk->rx_lock);
	ssk->tx_buffer = NULL;
	ssk->tx_buffer_size = 0;
	ssk->rx_buffer = NULL;
	ssk->rx_buffer_size = 0;
	ssk->hndl_enabled = false;
	atomic64_set(&ssk->legacy_tx_bytes, 0);
	atomic64_set(&ssk->legacy_rx_bytes, 0);
	atomic64_set(&ssk->hndl_tx_bytes, 0);
	atomic64_set(&ssk->hndl_rx_bytes, 0);
	atomic64_set(&ssk->hndl_tx_calls, 0);
	atomic64_set(&ssk->hndl_rx_calls, 0);
	atomic64_set(&ssk->legacy_handshake_calls, 0);
	atomic64_set(&ssk->hndl_handshake_calls, 0);
	ssk->chunk_size = STCP_CHUNK_LEGACY;
	ssk->chunk_auto_percent = STCP_CHUNK_AUTO_PERCENT_DEFAULT;
	ssk->chunk_auto_min = STCP_CHUNK_MIN;
	ssk->chunk_auto_max = STCP_CHUNK_LEGACY;
	ssk->compression_enabled = false;
	ssk->compression_threshold = STCP_COMPRESSION_DEFAULT_THRESHOLD;
	ssk->compression_level_is_default = true;
	ssk->compression_level = stcp_compression_get_default_compression_level();

	ret = stcp_rust_create(
		carrier_kind == STCP_CARRIER_UDP ? STCP_PROTO_UDP : STCP_PROTO_TCP,
		&rust_ctx
	);
	if (ret)
		goto error_release_sock;

	ssk->rust_ctx = rust_ctx;

	ret = stcp_rust_set_compression_level(
		ssk->rust_ctx, ssk->compression_level);
	if (ret)
		goto error_release_rust;

	ssk->carrier = stcp_carrier_create(
		carrier_kind,
		ssk->rust_ctx,
		ssk
	);

	if (IS_ERR(ssk->carrier)) {
		ret = PTR_ERR(ssk->carrier);
		ssk->carrier = NULL;
		goto error_release_rust;
	}

	stcp_rust_set_owner(
		ssk->rust_ctx,
		ssk
	);

	stcp_rust_set_carrier(
		ssk->rust_ctx,
		ssk->carrier
	);

	stcp_user_register(ssk);
	return 0;

error_release_rust:
	stcp_rust_release(ssk->rust_ctx);
	ssk->rust_ctx = NULL;

error_release_sock:
	sock_orphan(sk);
	sock->sk = NULL;
	sk_free(sk);

	return ret;
}

static struct net_proto_family stcp_family_ops = {
	.family = PF_STCP,
	.create = stcp_create,
	.owner  = THIS_MODULE,
};

struct sock *stcp_alloc_child_sock(
	struct net *net,
	struct socket *newsock
)
{
	struct sock *newsk;
	struct stcp_sock *ssk;

	if (!newsock)
		return ERR_PTR(-EINVAL);

	newsk = sk_alloc(net, PF_STCP, GFP_KERNEL, &stcp_proto, 0);
	if (!newsk)
		return ERR_PTR(-ENOMEM);

	sock_init_data(newsock, newsk);
	newsock->ops = &stcp_proto_ops;
	newsock->state = SS_UNCONNECTED;

	ssk = stcp_sk(newsk);
	ssk->rust_ctx = NULL;
	ssk->carrier = NULL;
	no_printk("stcp-debug: child-alloc newsock=%px newsk=%px ssk=%px "
	       "sk_security=%px sock_state=%d sk_state=%u pid=%d comm=%s\n",
	       newsock, newsk, ssk,
#ifdef CONFIG_SECURITY
	       READ_ONCE(newsk->sk_security),
#else
	       NULL,
#endif
	       READ_ONCE(newsock->state), READ_ONCE(newsk->sk_state),
	       current->pid, current->comm);
	init_waitqueue_head(&ssk->accept_wq);
	init_waitqueue_head(&ssk->recv_wq);
	INIT_DELAYED_WORK(&ssk->retransmit_work, stcp_retransmit_workfn);
	ssk->retransmit_work_started = false;
	ssk->lifetime_id = (u64)atomic64_inc_return(&stcp_lifetime_seq);
	spin_lock_init(&ssk->retransmit_lock);
	ssk->retransmit_stopped = false;
	ssk->teardown_started = false;
	atomic_set(&ssk->retransmit_callbacks, 0);
	atomic_set(&ssk->recv_callbacks, 0);
	init_waitqueue_head(&ssk->recv_drain_wq);
	no_printk("stcp-lifetime: CHILD-CREATE id=%llu ssk=%px sk=%px sock=%px pid=%d comm=%s\n",
	       ssk->lifetime_id, ssk, newsk, newsock, current->pid, current->comm);
	mutex_init(&ssk->connect_lock);
	ssk->connect_address = 0;
	ssk->connect_port = 0;
	ssk->connect_deadline = 0;
	ssk->connect_error = 0;
	mutex_init(&ssk->tx_lock);
	mutex_init(&ssk->rx_lock);
	ssk->tx_buffer = NULL;
	ssk->tx_buffer_size = 0;
	ssk->rx_buffer = NULL;
	ssk->rx_buffer_size = 0;
	ssk->hndl_enabled = false;
	atomic64_set(&ssk->legacy_tx_bytes, 0);
	atomic64_set(&ssk->legacy_rx_bytes, 0);
	atomic64_set(&ssk->hndl_tx_bytes, 0);
	atomic64_set(&ssk->hndl_rx_bytes, 0);
	atomic64_set(&ssk->hndl_tx_calls, 0);
	atomic64_set(&ssk->hndl_rx_calls, 0);
	atomic64_set(&ssk->legacy_handshake_calls, 0);
	atomic64_set(&ssk->hndl_handshake_calls, 0);
	ssk->chunk_size = STCP_CHUNK_LEGACY;
	ssk->chunk_auto_percent = STCP_CHUNK_AUTO_PERCENT_DEFAULT;
	ssk->chunk_auto_min = STCP_CHUNK_MIN;
	ssk->chunk_auto_max = STCP_CHUNK_LEGACY;
	ssk->compression_enabled = false;
	ssk->compression_threshold = STCP_COMPRESSION_DEFAULT_THRESHOLD;
	ssk->compression_level_is_default = true;
	ssk->compression_level = stcp_compression_get_default_compression_level();

	return newsk;
}

int stcp_proto_register(void)
{
	int ret;

	ret = proto_register(&stcp_proto, 1);
	if (ret)
		return ret;

	ret = sock_register(&stcp_family_ops);
	if (ret) {
		proto_unregister(&stcp_proto);
		return ret;
	}

	return 0;
}

void stcp_proto_unregister(void)
{
	sock_unregister(PF_STCP);
	proto_unregister(&stcp_proto);
}


/*
 * Keep your existing proto registration/unregistration and child allocation.
 *
 * In child allocation initialize:
 *
 *     child->carrier = NULL;
 */
