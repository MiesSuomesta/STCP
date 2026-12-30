#include <string.h>
#include <zephyr/kernel.h>
#include <stcp/stcp_internal.h>
static struct stcp_ctx pool[CONFIG_STCP_MAX_SOCKETS];
static K_MUTEX_DEFINE(pool_lock);
static unsigned int ctx_active, ctx_peak;
struct stcp_ctx *stcp_ctx_alloc(void)
{
    struct stcp_ctx *ret = NULL;
    k_mutex_lock(&pool_lock, K_FOREVER);
    for (size_t i = 0; i < ARRAY_SIZE(pool); ++i) {
        if (!pool[i].used) {
            memset(&pool[i], 0, sizeof(pool[i]));
            pool[i].used = true;
            pool[i].fd = -1;
            pool[i].carrier_fd = -1;
            pool[i].state = STCP_CREATED;
            k_mutex_init(&pool[i].lock);
            k_mutex_init(&pool[i].tx_lock);
            k_mutex_init(&pool[i].rx_lock);
#ifdef CONFIG_STCP_RUST_CORE
            k_sem_init(&pool[i].rust_event, 0, 1);
#endif
            ret = &pool[i];
            ++ctx_active;
            if (ctx_active > ctx_peak) ctx_peak = ctx_active;
            printk("STCP_DIAG ctx-alloc slot=%zu ctx=%p active=%u peak=%u max=%u\n", i, ret, ctx_active, ctx_peak, (unsigned int)ARRAY_SIZE(pool));
            break;
        }
    }
    if (!ret) printk("STCP_DIAG ctx-exhausted active=%u max=%u\n", ctx_active, (unsigned int)ARRAY_SIZE(pool));
    k_mutex_unlock(&pool_lock);
    return ret;
}
void stcp_ctx_free(struct stcp_ctx *ctx)
{
    if (!ctx) return;
    k_mutex_lock(&pool_lock, K_FOREVER);
    printk("STCP_DIAG ctx-free ctx=%p active-before=%u\n", ctx, ctx_active);
    if (ctx->used && ctx_active) --ctx_active;
    memset(ctx, 0, sizeof(*ctx));
    ctx->fd = -1;
    ctx->carrier_fd = -1;
    k_mutex_unlock(&pool_lock);
}
