#include <linux/errno.h>
#include <linux/list.h>
#include <linux/mutex.h>
#include <linux/proc_fs.h>
#include <linux/sched.h>
#include <linux/seq_file.h>

#include "stcp_socket.h"
#include "stcp_carrier.h"
#include "stcp_users.h"

static LIST_HEAD(stcp_users);
static DEFINE_MUTEX(stcp_users_lock);
static struct proc_dir_entry *stcp_proc_dir;

static int stcp_users_show(struct seq_file *m, void *unused)
{
	struct stcp_sock *ssk;

	(void)unused;
	seq_puts(m, "pid\tsocket\n");

	mutex_lock(&stcp_users_lock);
	list_for_each_entry(ssk, &stcp_users, user_node)
		seq_printf(m, "%d\t%px\n", ssk->owner_tgid, &ssk->sk);
	mutex_unlock(&stcp_users_lock);

	return 0;
}

#ifdef STCP_HAVE_PROC_SHOW
static const struct proc_ops stcp_users_proc_ops = {
    .proc_show = stcp_users_show,
};
#else
static int stcp_users_open(struct inode *inode, struct file *file)
{
	return single_open(file, stcp_users_show, NULL);
}

static const struct proc_ops stcp_users_proc_ops = {
	.proc_open = stcp_users_open,
	.proc_read = seq_read,
	.proc_lseek = seq_lseek,
	.proc_release = single_release,
};
#endif


struct stcp_parser_perf {
    u64 rx_parser_empty;
    u64 rx_parser_frames;
    u64 rx_parser_limit_hits;
};

extern void stcp_rust_parser_perf_snapshot(struct stcp_parser_perf *out);
extern u64 stcp_rust_parser_empty_fastpath_count(void);

extern void stcp_diag_snapshot(u64 *out);
extern void stcp_diag_wait_snapshot(u64 *out);

static int stcp_perf_show(struct seq_file *m, void *unused)
{
    struct stcp_rx_perf p;
    struct stcp_parser_perf parser;
    u64 diag[12], wait[3];

    (void)unused;
    stcp_rx_perf_snapshot(&p);
    stcp_rust_parser_perf_snapshot(&parser);
    stcp_diag_snapshot(diag);
    stcp_diag_wait_snapshot(wait);
    seq_printf(m, "rx_calls %llu\n", (unsigned long long)p.rx_calls);
    seq_printf(m, "rx_bytes %llu\n", (unsigned long long)p.rx_bytes);
    seq_printf(m, "rx_allowance_calls %llu\n", (unsigned long long)p.rx_allowance_calls);
    seq_printf(m, "rx_allowance_zero %llu\n", (unsigned long long)p.rx_allowance_zero);
    seq_printf(m, "rx_allowance_ns %llu\n", (unsigned long long)p.rx_allowance_ns);
    seq_printf(m, "rx_wait_ns %llu\n", (unsigned long long)p.rx_wait_ns);
    seq_printf(m, "rx_callback_calls %llu\n", (unsigned long long)p.rx_callback_calls);
    seq_printf(m, "rx_callback_ns %llu\n", (unsigned long long)p.rx_callback_ns);
    seq_printf(m, "rx_callback_max_ns %llu\n", (unsigned long long)p.rx_callback_max_ns);
    seq_printf(m, "rx_parser_empty %llu\n", (unsigned long long)parser.rx_parser_empty);
    seq_printf(m, "rx_parser_frames %llu\n", (unsigned long long)parser.rx_parser_frames);
    seq_printf(m, "rx_parser_limit_hits %llu\n", (unsigned long long)parser.rx_parser_limit_hits);
    seq_printf(m, "rx_parser_empty_fastpath %llu\n", (unsigned long long)stcp_rust_parser_empty_fastpath_count());
    seq_printf(m, "tx_window_full %llu\n", (unsigned long long)diag[0]);
    seq_printf(m, "ack_tx_count %llu\n", (unsigned long long)diag[1]);
    seq_printf(m, "ack_rx_count %llu\n", (unsigned long long)diag[2]);
    seq_printf(m, "ack_rtt_samples %llu\n", (unsigned long long)diag[3]);
    seq_printf(m, "ack_rtt_sum_ns %llu\n", (unsigned long long)diag[4]);
    seq_printf(m, "ack_rtt_max_ns %llu\n", (unsigned long long)diag[5]);
    seq_printf(m, "retx_frames %llu\n", (unsigned long long)diag[6]);
    seq_printf(m, "retx_timeout_count %llu\n", (unsigned long long)diag[7]);
    seq_printf(m, "tx_wakeup_count %llu\n", (unsigned long long)diag[8]);
    seq_printf(m, "tx_resume_samples %llu\n", (unsigned long long)diag[9]);
    seq_printf(m, "tx_resume_sum_ns %llu\n", (unsigned long long)diag[10]);
    seq_printf(m, "tx_resume_max_ns %llu\n", (unsigned long long)diag[11]);
    seq_printf(m, "tx_blocking_wait_count %llu\n", (unsigned long long)wait[0]);
    seq_printf(m, "tx_blocking_wait_ns %llu\n", (unsigned long long)wait[1]);
    seq_printf(m, "tx_blocking_wait_max_ns %llu\n", (unsigned long long)wait[2]);
    return 0;
}

#ifdef STCP_HAVE_PROC_SHOW
static const struct proc_ops stcp_perf_proc_ops = {
    .proc_show = stcp_perf_show,
};
#else
static int stcp_perf_open(struct inode *inode, struct file *file)
{
    return single_open(file, stcp_perf_show, NULL);
}

static const struct proc_ops stcp_perf_proc_ops = {
    .proc_open = stcp_perf_open,
    .proc_read = seq_read,
    .proc_lseek = seq_lseek,
    .proc_release = single_release,
};
#endif

int stcp_users_init(void)
{
	stcp_proc_dir = proc_mkdir("stcp", NULL);
	if (!stcp_proc_dir)
		return -ENOMEM;

	if (!proc_create("users", 0444, stcp_proc_dir, &stcp_users_proc_ops)) {
		proc_remove(stcp_proc_dir);
		stcp_proc_dir = NULL;
		return -ENOMEM;
	}

    if (!proc_create("perf", 0444, stcp_proc_dir, &stcp_perf_proc_ops)) {
        proc_remove(stcp_proc_dir);
        stcp_proc_dir = NULL;
        return -ENOMEM;
    }

	return 0;
}

void stcp_users_exit(void)
{
	proc_remove(stcp_proc_dir);
	stcp_proc_dir = NULL;
}

void stcp_user_register(struct stcp_sock *ssk)
{
	if (!ssk)
		return;

	INIT_LIST_HEAD(&ssk->user_node);
	ssk->owner_tgid = task_tgid_nr(current);
	ssk->user_registered = false;

	mutex_lock(&stcp_users_lock);
	if (!ssk->user_registered) {
		list_add_tail(&ssk->user_node, &stcp_users);
		ssk->user_registered = true;
	}
	mutex_unlock(&stcp_users_lock);
}

void stcp_user_unregister(struct stcp_sock *ssk)
{
	if (!ssk)
		return;

	mutex_lock(&stcp_users_lock);
	if (ssk->user_registered) {
		list_del_init(&ssk->user_node);
		ssk->user_registered = false;
	}
	mutex_unlock(&stcp_users_lock);
}
