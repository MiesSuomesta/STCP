#ifndef STCP_SECURE_ZERO_H_
#define STCP_SECURE_ZERO_H_

#include <stddef.h>

/*
 * H2A F05: explicit byte-wise cleanup of secret material.
 * Volatile stores must remain observable under optimization.
 * This does not guarantee removal of compiler-generated copies.
 */
static inline void stcp_secure_zero(void *ptr, size_t len)
{
    volatile unsigned char *p =
        (volatile unsigned char *)ptr;

    while (len != 0U) {
        *p++ = 0U;
        --len;
    }
}

#endif /* STCP_SECURE_ZERO_H_ */
