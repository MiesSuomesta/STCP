#include <stcp/stcp_psa_guard.h>

#include <errno.h>
#include <zephyr/kernel.h>
#include <zephyr/sys/atomic.h>
#include <psa/crypto.h>

K_MUTEX_DEFINE(stcp_psa_mutex);

static atomic_t stcp_psa_faulted;
static bool stcp_psa_initialized;

bool stcp_psa_is_faulted(void)
{
    return atomic_get(&stcp_psa_faulted) != 0;
}

void stcp_psa_mark_fault(void)
{
    atomic_set(&stcp_psa_faulted, 1);
}

int stcp_psa_enter(void)
{
    int rc;

    if (k_is_in_isr())
        return -EWOULDBLOCK;

    if (stcp_psa_is_faulted())
        return -EIO;

    rc = k_mutex_lock(&stcp_psa_mutex, K_FOREVER);
    if (rc != 0)
        return rc;

    /*
     * Mandatory second check after acquiring the mutex.
     * The previous transaction may have faulted.
     */
    if (stcp_psa_is_faulted()) {
        k_mutex_unlock(&stcp_psa_mutex);
        return -EIO;
    }

    if (!stcp_psa_initialized) {
        psa_status_t status = psa_crypto_init();

        if (status != PSA_SUCCESS) {
            stcp_psa_mark_fault();
            k_mutex_unlock(&stcp_psa_mutex);
            return -EIO;
        }

        stcp_psa_initialized = true;
    }

    return 0;
}

void stcp_psa_leave(void)
{
    k_mutex_unlock(&stcp_psa_mutex);
}
