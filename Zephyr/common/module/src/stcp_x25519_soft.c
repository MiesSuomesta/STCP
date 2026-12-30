/*
 * Compact RFC 7748 X25519 implementation for Zephyr targets whose PSA
 * backend does not expose Montgomery/X25519 operations.
 *
 * The field arithmetic is derived from the public-domain TweetNaCl
 * Curve25519 implementation. It operates in constant-time with respect to
 * the secret scalar.
 * The implementation uses a per-operation Zephyr heap workspace.
 */
#include <zephyr/kernel.h>
#include <zephyr/logging/log.h>
#include <stcp/stcp_debug.h>
#include <zephyr/sys/util.h>
#include <zephyr/sys/printk.h>
#include <errno.h>
#include <stdint.h>
#include <string.h>

#include <stcp/stcp_x25519_soft.h>
#include <stcp/stcp_secure_zero.h>

LOG_MODULE_REGISTER(stcp_x25519_soft, CONFIG_STCP_LOG_LEVEL);

static void x25519_log_stack(const char *stage)
{
#if defined(CONFIG_THREAD_STACK_INFO)
    size_t unused = 0;
    int rc = k_thread_stack_space_get(k_current_get(), &unused);
    if (rc == 0) {
        LOG_ERR("X25519 stage=%s stack_unused=%zu thread=%s", stage, unused,
                k_thread_name_get(k_current_get()));
    } else {
        LOG_ERR("X25519 stage=%s stack measurement failed rc=%d", stage, rc);
    }
#else
    ARG_UNUSED(stage);
#endif
}

typedef int64_t gf[16];

struct stcp_x25519_workspace {
    uint8_t z[32];
    gf x;
    gf a;
    gf b;
    gf c;
    gf d;
    gf e;
    gf f;
    int64_t mul_scratch[31];
};

static const gf gf_121665 = {0xdb41, 1};

static void car25519(gf o)
{
    int i;
    int64_t c;

    for (i = 0; i < 16; ++i) {
        o[i] += (int64_t)1 << 16;
        c = o[i] >> 16;
        o[(i + 1) * (i < 15)] += c - 1 + 37 * (c - 1) * (i == 15);
        o[i] -= c * INT64_C(65536);
    }
}

static void sel25519(gf p, gf q, int b)
{
    int i;
    int64_t t;
    const int64_t mask = -(int64_t)b;

    for (i = 0; i < 16; ++i) {
        t = mask & (p[i] ^ q[i]);
        p[i] ^= t;
        q[i] ^= t;
    }
}

static void pack25519(uint8_t out[32], const gf n)
{
    int i, j;
    gf m, t;

    for (i = 0; i < 16; ++i) {
        t[i] = n[i];
    }
    car25519(t);
    car25519(t);
    car25519(t);

    for (j = 0; j < 2; ++j) {
        m[0] = t[0] - 0xffed;
        for (i = 1; i < 15; ++i) {
            m[i] = t[i] - 0xffff - ((m[i - 1] >> 16) & 1);
            m[i - 1] &= 0xffff;
        }
        m[15] = t[15] - 0x7fff - ((m[14] >> 16) & 1);
        {
            const int b = (int)((m[15] >> 16) & 1);
            m[14] &= 0xffff;
            sel25519(t, m, 1 - b);
        }
    }

    for (i = 0; i < 16; ++i) {
        out[2 * i] = (uint8_t)(t[i] & 0xff);
        out[2 * i + 1] = (uint8_t)(t[i] >> 8);
    }

    /* H2A F05: clear field-element temporaries. */
    stcp_secure_zero(m, sizeof(m));
    stcp_secure_zero(t, sizeof(t));
}

static void unpack25519(gf out, const uint8_t in[32])
{
    int i;

    for (i = 0; i < 16; ++i) {
        out[i] = (int64_t)in[2 * i] + ((int64_t)in[2 * i + 1] << 8);
    }
    out[15] &= 0x7fff;
}

static void add(gf out, const gf a, const gf b)
{
    int i;
    for (i = 0; i < 16; ++i) {
        out[i] = a[i] + b[i];
    }
}

static void sub(gf out, const gf a, const gf b)
{
    int i;
    for (i = 0; i < 16; ++i) {
        out[i] = a[i] - b[i];
    }
}

static void mul(gf out, const gf a, const gf b,
                int64_t t[31])
{
    int i, j;

    memset(t, 0, 31 * sizeof(*t));

    for (i = 0; i < 16; ++i) {
        for (j = 0; j < 16; ++j) {
            t[i + j] += a[i] * b[j];
        }
    }
    for (i = 0; i < 15; ++i) {
        t[i] += 38 * t[i + 16];
    }
    for (i = 0; i < 16; ++i) {
        out[i] = t[i];
    }
    car25519(out);
    car25519(out);
}

static void square(gf out, const gf a,
                   int64_t scratch[31])
{
    mul(out, a, a, scratch);
}

static void inv25519(gf out, const gf in,
                     int64_t scratch[31])
{
    int i;
    gf c;

    for (i = 0; i < 16; ++i) {
        c[i] = in[i];
    }
    for (i = 253; i >= 0; --i) {
        square(c, c, scratch);
        if (i != 2 && i != 4) {
            mul(c, c, in, scratch);
        }
    }
    for (i = 0; i < 16; ++i) {
        out[i] = c[i];
    }

    /* H2A F05: clear inversion temporary. */
    stcp_secure_zero(c, sizeof(c));
}

int stcp_x25519_soft(uint8_t out[32], const uint8_t scalar[32],
                     const uint8_t point[32])
{
    struct stcp_x25519_workspace *ws;
    int i;
    int rc = 0;

    if (out == NULL || scalar == NULL || point == NULL) {
        return -EINVAL;
    }

    STCP_CRYPTO_PRINTK("X25-1\n");
    ws = k_malloc(sizeof(*ws));
    if (ws == NULL) {
        STCP_CRYPTO_PRINTK("X25-A\n");
        return -ENOMEM;
    }
    STCP_CRYPTO_PRINTK("X25-2\n");

    memcpy(ws->z, scalar, sizeof(ws->z));
    ws->z[31] = (uint8_t)((ws->z[31] & 127U) | 64U);
    ws->z[0] &= 248U;
    unpack25519(ws->x, point);

    for (i = 0; i < 16; ++i) {
        ws->b[i] = ws->x[i];
        ws->d[i] = ws->a[i] = ws->c[i] = 0;
    }
    ws->a[0] = ws->d[0] = 1;

    STCP_CRYPTO_PRINTK("X25-3\n");
    for (i = 254; i >= 0; --i) {
        const int r = (ws->z[i >> 3] >> (i & 7)) & 1;
        sel25519(ws->a, ws->b, r);
        sel25519(ws->c, ws->d, r);
        add(ws->e, ws->a, ws->c);
        sub(ws->a, ws->a, ws->c);
        add(ws->c, ws->b, ws->d);
        sub(ws->b, ws->b, ws->d);
        square(ws->d, ws->e, ws->mul_scratch);
        square(ws->f, ws->a, ws->mul_scratch);
        mul(ws->a, ws->c, ws->a, ws->mul_scratch);
        mul(ws->c, ws->b, ws->e, ws->mul_scratch);
        add(ws->e, ws->a, ws->c);
        sub(ws->a, ws->a, ws->c);
        square(ws->b, ws->a, ws->mul_scratch);
        sub(ws->c, ws->d, ws->f);
        mul(ws->a, ws->c, gf_121665, ws->mul_scratch);
        add(ws->a, ws->a, ws->d);
        mul(ws->c, ws->c, ws->a, ws->mul_scratch);
        mul(ws->a, ws->d, ws->f, ws->mul_scratch);
        mul(ws->d, ws->b, ws->x, ws->mul_scratch);
        square(ws->b, ws->e, ws->mul_scratch);
        sel25519(ws->a, ws->b, r);
        sel25519(ws->c, ws->d, r);
    }

    STCP_CRYPTO_PRINTK("X25-4\n");
    inv25519(ws->c, ws->c, ws->mul_scratch);
    STCP_CRYPTO_PRINTK("X25-5\n");
    mul(ws->a, ws->a, ws->c, ws->mul_scratch);
    STCP_CRYPTO_PRINTK("X25-6\n");
    pack25519(out, ws->a);
    STCP_CRYPTO_PRINTK("X25-7\n");

    stcp_secure_zero(ws, sizeof(*ws));
    k_free(ws);
    STCP_CRYPTO_PRINTK("X25-8\n");
    return rc;
}

int stcp_x25519_soft_public(uint8_t public_key[32], const uint8_t secret[32])
{
    uint8_t basepoint[32] = {9};
    return stcp_x25519_soft(public_key, secret, basepoint);
}

bool stcp_x25519_soft_is_all_zero(const uint8_t value[32])
{
    uint8_t acc = 0;
    int i;

    for (i = 0; i < 32; ++i) {
        acc |= value[i];
    }
    return acc == 0;
}
