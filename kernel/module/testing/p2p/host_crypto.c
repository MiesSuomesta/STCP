/* Host test backend: real OpenSSL X25519/AES-GCM; not the kernel/PSA backend. */
#include <openssl/evp.h>
#include <openssl/hmac.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

/* H2A F07: host-only RNG fault injection. */
static _Thread_local unsigned int h2a_rng_fail_at;
static _Thread_local unsigned int h2a_rng_calls;
static _Thread_local unsigned int h2a_rng_hits;

void stcp_test_rng_arm(unsigned int fail_at)
{
    h2a_rng_fail_at = fail_at;
    h2a_rng_calls = 0;
    h2a_rng_hits = 0;
}

unsigned int stcp_test_rng_calls(void)
{
    return h2a_rng_calls;
}

unsigned int stcp_test_rng_hits(void)
{
    return h2a_rng_hits;
}

void stcp_test_rng_reset(void)
{
    h2a_rng_fail_at = 0;
    h2a_rng_calls = 0;
    h2a_rng_hits = 0;
}

int stcp_kernel_x25519_keypair(unsigned char *secret, unsigned char *pub)
{
    if (h2a_rng_fail_at != 0) {
        ++h2a_rng_calls;

        if (h2a_rng_calls == h2a_rng_fail_at) {
            ++h2a_rng_hits;

            /* Simulate a backend that partially writes
             * outputs before reporting RNG failure. */
            memset(secret, 0xA7, 17);
            memset(pub, 0x5C, 11);

            return -11;
        }
    }

    EVP_PKEY_CTX *ctx = EVP_PKEY_CTX_new_id(EVP_PKEY_X25519, NULL);
    EVP_PKEY *key = NULL;
    size_t n = 32;
    int ok = ctx && EVP_PKEY_keygen_init(ctx) > 0 && EVP_PKEY_keygen(ctx, &key) > 0 &&
             EVP_PKEY_get_raw_private_key(key, secret, &n) > 0;
    n = 32;
    ok = ok && EVP_PKEY_get_raw_public_key(key, pub, &n) > 0;
    EVP_PKEY_free(key);
    EVP_PKEY_CTX_free(ctx);
    return ok ? 0 : -74;
}

/* H2A F07: host-only X25519 DH fault injection. */
static _Thread_local unsigned int h2a_dh_fail_at;
static _Thread_local unsigned int h2a_dh_calls;
static _Thread_local unsigned int h2a_dh_hits;

void stcp_test_dh_arm(unsigned int fail_at)
{
    h2a_dh_fail_at = fail_at;
    h2a_dh_calls = 0;
    h2a_dh_hits = 0;
}

unsigned int stcp_test_dh_calls(void)
{
    return h2a_dh_calls;
}

unsigned int stcp_test_dh_hits(void)
{
    return h2a_dh_hits;
}

void stcp_test_dh_reset(void)
{
    h2a_dh_fail_at = 0;
    h2a_dh_calls = 0;
    h2a_dh_hits = 0;
}

int stcp_kernel_x25519_shared(unsigned char *out, const unsigned char *secret,
                              const unsigned char *peer)
{
    if (h2a_dh_fail_at != 0) {
        ++h2a_dh_calls;

        if (h2a_dh_calls == h2a_dh_fail_at) {
            ++h2a_dh_hits;

            /* Simulate partially written shared secret. */
            memset(out, 0xD7, 23);

            return -129;
        }
    }

    EVP_PKEY *local = EVP_PKEY_new_raw_private_key(EVP_PKEY_X25519, NULL, secret, 32);
    EVP_PKEY *remote = EVP_PKEY_new_raw_public_key(EVP_PKEY_X25519, NULL, peer, 32);
    EVP_PKEY_CTX *ctx = local ? EVP_PKEY_CTX_new(local, NULL) : NULL;
    size_t n = 32;
    int ok = ctx && remote && EVP_PKEY_derive_init(ctx) > 0 &&
             EVP_PKEY_derive_set_peer(ctx, remote) > 0 && EVP_PKEY_derive(ctx, out, &n) > 0;
    EVP_PKEY_CTX_free(ctx);
    EVP_PKEY_free(local);
    EVP_PKEY_free(remote);
    return ok ? 0 : -74;
}

int stcp_kernel_derive_session_keys(const unsigned char *shared,
    const unsigned char *client, const unsigned char *server,
    unsigned char *c2s, unsigned char *s2c)
{
    static const char domain[] = "STCPv4-AES256-GCM-HKDF-SHA256";
    static const char clabel[] = "STCPv4 AES256-GCM client to server key\1";
    static const char slabel[] = "STCPv4 AES256-GCM server to client key\1";
    unsigned char input[sizeof(domain) - 1 + 64], salt[32], prk[32];
    unsigned int n;
    memcpy(input, domain, sizeof(domain)-1);
    memcpy(input+sizeof(domain)-1, client, 32);
    memcpy(input+sizeof(domain)-1+32, server, 32);
    int ok = EVP_Digest(input, sizeof(input), salt, &n, EVP_sha256(), NULL) > 0 &&
             HMAC(EVP_sha256(), salt, 32, shared, 32, prk, &n) &&
             HMAC(EVP_sha256(), prk, 32, (const unsigned char *)clabel, sizeof(clabel)-1, c2s, &n) &&
             HMAC(EVP_sha256(), prk, 32, (const unsigned char *)slabel, sizeof(slabel)-1, s2c, &n);
    OPENSSL_cleanse(prk, sizeof(prk));
    return ok ? 0 : -74;
}

static void iv_bytes(uint64_t nonce, unsigned char iv[12])
{
    memset(iv, 0, 4);
    for (int i = 0; i < 8; ++i) iv[4+i] = (unsigned char)(nonce >> (56-8*i));
}

int stcp_kernel_aes256_gcm_encrypt(const unsigned char *key, uint64_t nonce,
    const unsigned char *aad, size_t aad_len, const unsigned char *plain, size_t length,
    unsigned char *out, size_t capacity)
{
    if (capacity < length + 16) return -12;
    EVP_CIPHER_CTX *ctx = EVP_CIPHER_CTX_new();
    unsigned char iv[12]; iv_bytes(nonce, iv);
    int n = 0, written = 0;
    int ok = ctx && EVP_EncryptInit_ex(ctx, EVP_aes_256_gcm(), NULL, key, iv) > 0 &&
             EVP_EncryptUpdate(ctx, NULL, &n, aad, (int)aad_len) > 0 &&
             EVP_EncryptUpdate(ctx, out, &n, plain, (int)length) > 0;
    written = n;
    ok = ok && EVP_EncryptFinal_ex(ctx, out+written, &n) > 0 &&
         EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_GCM_GET_TAG, 16, out+length) > 0;
    EVP_CIPHER_CTX_free(ctx);
    return ok ? 0 : -74;
}

int stcp_kernel_aes256_gcm_decrypt(const unsigned char *key, uint64_t nonce,
    const unsigned char *aad, size_t aad_len, const unsigned char *cipher, size_t length,
    unsigned char *out, size_t capacity)
{
    if (length < 16 || capacity < length-16) return -74;
    EVP_CIPHER_CTX *ctx = EVP_CIPHER_CTX_new();
    unsigned char iv[12]; iv_bytes(nonce, iv);
    int n = 0, written = 0;
    int ok = ctx && EVP_DecryptInit_ex(ctx, EVP_aes_256_gcm(), NULL, key, iv) > 0 &&
             EVP_DecryptUpdate(ctx, NULL, &n, aad, (int)aad_len) > 0 &&
             EVP_DecryptUpdate(ctx, out, &n, cipher, (int)length-16) > 0;
    written = n;
    ok = ok && EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_GCM_SET_TAG, 16, (void *)(cipher+length-16)) > 0 &&
         EVP_DecryptFinal_ex(ctx, out+written, &n) > 0;
    EVP_CIPHER_CTX_free(ctx);
    return ok ? 0 : -74;
}

int stcp_kernel_aes256_gcm_decrypt_in_place(const unsigned char *key, uint64_t nonce,
    const unsigned char *aad, size_t aad_len, unsigned char *cipher, size_t length)
{
    return stcp_kernel_aes256_gcm_decrypt(key, nonce, aad, aad_len,
                                         cipher, length, cipher, length-16);
}

/* Host-only Noise ChaChaPoly backend. Never linked into stcp.ko. */

/* H2A F07: host-only AEAD fault injection. */
static _Thread_local unsigned int aead_direction;
static _Thread_local unsigned int aead_fail_at;
static _Thread_local unsigned int aead_calls;
static _Thread_local unsigned int aead_hits;

static void aead_watch_reset(void);

void stcp_test_aead_arm(unsigned int direction,
                        unsigned int fail_at)
{
    aead_watch_reset();
    aead_direction = direction;
    aead_fail_at = fail_at;
    aead_calls = 0;
    aead_hits = 0;
}

unsigned int stcp_test_aead_calls(void)
{
    return aead_calls;
}

unsigned int stcp_test_aead_hits(void)
{
    return aead_hits;
}

void stcp_test_aead_reset(void)
{
    aead_watch_reset();
    aead_direction = 0;
    aead_fail_at = 0;
    aead_calls = 0;
    aead_hits = 0;
}


/* H2A F07: inspect AEAD output before Rust deallocation. */
static _Thread_local unsigned char *aead_watch_ptr;
static _Thread_local size_t aead_watch_len;
static _Thread_local unsigned int aead_watch_checked;
static _Thread_local unsigned int aead_watch_dirty;
static _Thread_local unsigned int aead_watch_empty;
static _Thread_local unsigned int aead_watch_invalid;

static void aead_watch_reset(void)
{
    aead_watch_ptr = NULL;
    aead_watch_len = 0;
    aead_watch_checked = 0;
    aead_watch_dirty = 0;
    aead_watch_empty = 0;
    aead_watch_invalid = 0;
}

static void aead_watch_register(unsigned char *ptr,
                                size_t len)
{
    if (!len) {
        ++aead_watch_empty;
        return;
    }

    if (!ptr || aead_watch_ptr) {
        ++aead_watch_invalid;
        return;
    }

    aead_watch_ptr = ptr;
    aead_watch_len = len;
}

void stcp_test_aead_before_free(unsigned char *ptr,
                               size_t size)
{
    size_t i;
    unsigned int dirty = 0;
    volatile const unsigned char *bytes;

    if (!aead_watch_ptr || ptr != aead_watch_ptr)
        return;

    if (size < aead_watch_len) {
        ++aead_watch_invalid;
    } else {
        bytes = ptr;

        for (i = 0; i < aead_watch_len; ++i)
            dirty |= bytes[i];

        ++aead_watch_checked;

        if (dirty)
            ++aead_watch_dirty;
    }

    aead_watch_ptr = NULL;
    aead_watch_len = 0;
}

unsigned int stcp_test_aead_wipe_checked(void)
{
    return aead_watch_checked;
}

unsigned int stcp_test_aead_wipe_dirty(void)
{
    return aead_watch_dirty;
}

unsigned int stcp_test_aead_wipe_empty(void)
{
    return aead_watch_empty;
}

unsigned int stcp_test_aead_wipe_invalid(void)
{
    return aead_watch_invalid;
}

unsigned int stcp_test_aead_wipe_pending(void)
{
    return aead_watch_ptr != NULL;
}

static int aead_should_fail(unsigned int direction,
                            unsigned char *out,
                            size_t cap)
{
    if (aead_direction != direction || !aead_fail_at)
        return 0;

    if (++aead_calls != aead_fail_at)
        return 0;

    ++aead_hits;

    if (cap)
        memset(out, 0xD9, cap);

    aead_watch_register(out, cap);

    return 1;
}

int stcp_p2p_noise_chacha_encrypt(const unsigned char *key, uint64_t nonce,
 const unsigned char *aad, size_t aad_len, const unsigned char *plain,
 size_t plain_len, unsigned char *out, size_t cap)
{
 if(aead_should_fail(1,out,cap))return -74;
 unsigned char iv[12]={0};int n=0,total=0,ok;EVP_CIPHER_CTX *ctx;
 if(cap<plain_len+16 || plain_len>INT32_MAX || aad_len>INT32_MAX)return -22;
 for(int i=0;i<8;i++)iv[4+i]=(unsigned char)(nonce>>(8*i));
 ctx=EVP_CIPHER_CTX_new();
 ok=ctx && EVP_EncryptInit_ex(ctx,EVP_chacha20_poly1305(),NULL,key,iv)>0;
 if(ok && aad_len)ok=EVP_EncryptUpdate(ctx,NULL,&n,aad,(int)aad_len)>0;
 if(ok && plain_len){ok=EVP_EncryptUpdate(ctx,out,&n,plain,(int)plain_len)>0;total=n;}
 if(ok)ok=EVP_EncryptFinal_ex(ctx,out+total,&n)>0;
 if(ok)ok=EVP_CIPHER_CTX_ctrl(ctx,EVP_CTRL_AEAD_GET_TAG,16,out+plain_len)>0;
 EVP_CIPHER_CTX_free(ctx);return ok?0:-74;
}
int stcp_p2p_noise_chacha_decrypt(const unsigned char *key, uint64_t nonce,
 const unsigned char *aad, size_t aad_len, const unsigned char *cipher,
 size_t cipher_len, unsigned char *out, size_t cap)
{
 if(aead_should_fail(2,out,cap))return -74;
 unsigned char iv[12]={0};int n=0,total=0,ok;EVP_CIPHER_CTX *ctx;
 if(cipher_len<16 || cap<cipher_len-16 || cipher_len>INT32_MAX || aad_len>INT32_MAX)return -22;
 size_t len=cipher_len-16;
 for(int i=0;i<8;i++)iv[4+i]=(unsigned char)(nonce>>(8*i));
 ctx=EVP_CIPHER_CTX_new();
 ok=ctx && EVP_DecryptInit_ex(ctx,EVP_chacha20_poly1305(),NULL,key,iv)>0;
 if(ok && aad_len)ok=EVP_DecryptUpdate(ctx,NULL,&n,aad,(int)aad_len)>0;
 if(ok && len){ok=EVP_DecryptUpdate(ctx,out,&n,cipher,(int)len)>0;total=n;}
 if(ok)ok=EVP_CIPHER_CTX_ctrl(ctx,EVP_CTRL_AEAD_SET_TAG,16,(void *)(cipher+len))>0;
 if(ok)ok=EVP_DecryptFinal_ex(ctx,out+total,&n)>0;
 EVP_CIPHER_CTX_free(ctx);return ok?0:-74;
}
