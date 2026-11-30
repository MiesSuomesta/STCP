#include <linux/init.h>
#include <linux/kernel.h>
#include <linux/module.h>
#include <linux/atomic.h>

#include "stcp.h"
#include "stcp_proto.h"
#include "stcp_rust_ffi.h"
#include "stcp_test.h"
#include "stcp_users.h"

extern size_t stcp_rust_wire_header_len(void);


static bool drop_first_data;
static bool duplicate_first_data;
static bool reorder_first_pair;
static unsigned int drop_percent;
static unsigned int delay_first_data_ms;

static unsigned int compression_default_compression_level = STCP_COMPRESSION_DEFAULT_LEVEL;

static int stcp_param_set_default_compression_level(const char *val, const struct kernel_param *kp)
{
	unsigned int level;
	int ret;

	ret = kstrtouint(val, 0, &level);
	if (ret)
		return ret;
	if (level < STCP_COMPRESSION_LEVEL_VERY_FAST ||
	    level > STCP_COMPRESSION_LEVEL_VERY_HIGH)
		return -EINVAL;

	WRITE_ONCE(*(unsigned int *)kp->arg, level);
	return 0;
}

static const struct kernel_param_ops stcp_default_compression_level_ops = {
	.set = stcp_param_set_default_compression_level,
	.get = param_get_uint,
};

module_param_cb(default_compression_level, &stcp_default_compression_level_ops, &compression_default_compression_level, 0644);
MODULE_PARM_DESC(default_compression_level,
	"Compression level used by default sockets (1..5, default 3)");

u32 stcp_compression_get_default_compression_level(void)
{
	return (u32)READ_ONCE(compression_default_compression_level);
}

/* Experimental Linux UDP window; change only between connections. */
static unsigned int stcp_send_window = 8;

static int stcp_param_set_send_window(const char *val, const struct kernel_param *kp)
{
	unsigned int window;
	int ret = kstrtouint(val, 0, &window);

	if (ret)
		return ret;
	if (window < 8 || window > 128)
		return -EINVAL;
	WRITE_ONCE(*(unsigned int *)kp->arg, window);
	return 0;
}

static const struct kernel_param_ops stcp_send_window_ops = {
	.set = stcp_param_set_send_window,
	.get = param_get_uint,
};

module_param_cb(send_window, &stcp_send_window_ops, &stcp_send_window, 0644);
MODULE_PARM_DESC(send_window,
	"UDP send/reorder window in frames (8..128, default 8); change between connections");

unsigned int stcp_get_send_window(void);
unsigned int stcp_get_send_window(void)
{
	return READ_ONCE(stcp_send_window);
}

static atomic_t drop_budget = ATOMIC_INIT(0);
static atomic_t duplicate_budget = ATOMIC_INIT(0);
static atomic_t reorder_budget = ATOMIC_INIT(0);
static atomic_t drop_sequence = ATOMIC_INIT(0);
static atomic_t delay_budget = ATOMIC_INIT(0);

module_param(drop_first_data, bool, 0644);
MODULE_PARM_DESC(drop_first_data,
	"Drop the first UDP DATA frame to test retransmission");

module_param(duplicate_first_data, bool, 0644);
MODULE_PARM_DESC(duplicate_first_data,
	"Duplicate the first UDP DATA frame to test duplicate suppression");

module_param(reorder_first_pair, bool, 0644);
MODULE_PARM_DESC(reorder_first_pair,
	"Send the first two UDP DATA frames in reverse order");

module_param(drop_percent, uint, 0644);
MODULE_PARM_DESC(drop_percent,
	"Deterministically drop approximately N percent of UDP DATA frames");

module_param(delay_first_data_ms, uint, 0644);
MODULE_PARM_DESC(delay_first_data_ms,
	"Delay the first UDP DATA frame by N milliseconds");

bool stcp_test_active(void)
{
	return READ_ONCE(drop_first_data) ||
	       READ_ONCE(duplicate_first_data) ||
	       READ_ONCE(reorder_first_pair) ||
	       READ_ONCE(drop_percent) != 0 ||
	       READ_ONCE(delay_first_data_ms) != 0;
}

bool stcp_test_should_drop_data(void)
{
	return atomic_cmpxchg(&drop_budget, 1, 0) == 1;
}

bool stcp_test_should_duplicate_data(void)
{
	return atomic_cmpxchg(&duplicate_budget, 1, 0) == 1;
}

bool stcp_test_should_reorder_data(void)
{
	return atomic_cmpxchg(&reorder_budget, 1, 0) == 1;
}

bool stcp_test_should_drop_percent(void)
{
	unsigned int percent = READ_ONCE(drop_percent);
	unsigned int sequence;

	if (!percent)
		return false;

	if (percent > 100)
		percent = 100;

	sequence = (unsigned int)atomic_inc_return(&drop_sequence);

	/*
	 * A coprime multiplier spreads drops across the stream while keeping
	 * the test fully deterministic and reproducible.
	 */
	return ((sequence * 37u) % 100u) < percent;
}

u32 stcp_test_take_delay_ms(void)
{
	if (atomic_cmpxchg(&delay_budget, 1, 0) != 1)
		return 0;

	return READ_ONCE(delay_first_data_ms);
}

static int __init stcp_module_init(void)
{
	int ret;

	atomic_set(&drop_budget, drop_first_data ? 1 : 0);
	atomic_set(&duplicate_budget, duplicate_first_data ? 1 : 0);
	atomic_set(&reorder_budget, reorder_first_pair ? 1 : 0);
	atomic_set(&drop_sequence, 0);
	atomic_set(&delay_budget, delay_first_data_ms ? 1 : 0);

	ret = stcp_rust_init();
	if (ret)
		return ret;

	ret = stcp_rust_crypto_selftest();
	if (ret) {
		pr_err("stcp: crypto selftest failed: %d\n", ret);
		stcp_rust_exit();
		return ret;
	}

	/* STCP Rust-coren alustuksen jälkeen */
	pr_info("STCP wire header: %u bytes",
	        (unsigned int)stcp_rust_wire_header_len());

	pr_info("stcp: directional crypto selftest passed\n");

	/* P2P core selftest includes the complete Noise XX initiator/responder
	 * exchange and validates the resulting directional transport keys. */
	ret = stcp_p2p_core_selftest();
	if (ret) {
		pr_err("stcp: P2P shared-core selftest failed: %d\n", ret);
		stcp_rust_exit();
		return ret;
	}

	pr_info("stcp: P2P shared core ABI=%u Noise XX initiator/responder selftest passed\n",
		stcp_p2p_core_abi_version());

	ret = stcp_users_init();
	if (ret) {
		stcp_rust_exit();
		return ret;
	}

	ret = stcp_proto_register();
	if (ret) {
		stcp_users_exit();
		stcp_rust_exit();
		return ret;
	}

	pr_info("stcp: loopback BSD transport loaded\n");
	return 0;
}

static void __exit stcp_module_exit(void)
{
	stcp_proto_unregister();
	stcp_users_exit();
	stcp_rust_exit();
	pr_info("stcp: loopback BSD transport unloaded\n");
}

module_init(stcp_module_init);
module_exit(stcp_module_exit);

MODULE_LICENSE("GPL");
MODULE_AUTHOR("STCP");
MODULE_DESCRIPTION("Rust-backed STCP BSD socket loopback implementation");
