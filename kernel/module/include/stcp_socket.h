#ifndef STCP_SOCKET_H
#define STCP_SOCKET_H

#include <linux/wait.h>
#include <linux/atomic.h>
#include <linux/mutex.h>
#include <linux/spinlock.h>
#include <linux/workqueue.h>
#include <linux/list.h>
#include <linux/types.h>
#include <net/sock.h>

struct stcp_sock {
	struct sock sk;
	void *rust_ctx;
	struct stcp_carrier *carrier;

	wait_queue_head_t accept_wq;
	wait_queue_head_t recv_wq;

	struct delayed_work retransmit_work;
	bool retransmit_work_started;
	spinlock_t retransmit_lock;
	bool retransmit_stopped;

	/* Crash/lifetime instrumentation.  The teardown flag also gates retransmit admission. */
	u64 lifetime_id;
	bool teardown_started;
	atomic_t retransmit_callbacks;

	/* Userspace recvmsg() lifetime guard. release() marks teardown, wakes
	 * blocked receivers and waits for this count to drain before freeing
	 * Rust/carrier/sk state. */
	atomic_t recv_callbacks;
	wait_queue_head_t recv_drain_wq;

	/* Interrupted connect state. */
	struct mutex connect_lock;
	u32 connect_address;
	u16 connect_port;
	unsigned long connect_deadline;
	int connect_error;
	struct mutex tx_lock;
	struct mutex rx_lock;
	u8 *tx_buffer;
	size_t tx_buffer_size;
	u8 *rx_buffer;
	size_t rx_buffer_size;

	/* Active-users registry used by the graceful unload helper. */
	struct list_head user_node;
	pid_t owner_tgid;
	bool user_registered;

	/* Per-socket optional payload compression policy. */
	bool compression_enabled;
	u32 compression_threshold;
	/* default sockets follow /sys/module/stcp/parameters/default_compression_level. */
	bool compression_level_is_default;
	u32 compression_level;
	bool hndl_enabled;
	atomic64_t legacy_tx_bytes, legacy_rx_bytes;
	atomic64_t hndl_tx_bytes, hndl_rx_bytes;
	atomic64_t hndl_tx_calls, hndl_rx_calls;
	atomic64_t legacy_handshake_calls, hndl_handshake_calls;
	u32 chunk_size;
	u32 chunk_auto_percent;
	u32 chunk_auto_min;
	u32 chunk_auto_max;
};

static inline struct stcp_sock *stcp_sk(struct sock *sk)
{
	return container_of(sk, struct stcp_sock, sk);
}

#endif
