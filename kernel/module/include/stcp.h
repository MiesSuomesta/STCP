#pragma once

#include <linux/types.h>

#define AF_STCP 45
#define PF_STCP AF_STCP

#define IPPROTO_STCP       253
/* Internal Rust carrier identifiers; not public socket protocols. */
#define STCP_PROTO_DEFAULT 0
#define STCP_PROTO_TCP     253
#define STCP_PROTO_UDP     254

#define SOL_STCP 45
#define STCP_SO_COMPRESSION            1
#define STCP_SO_COMPRESSION_THRESHOLD  2
#define STCP_SO_COMPRESSION_STATS      3
#define STCP_SO_COMPRESSION_LEVEL      4
#define STCP_SO_AUTO_STATS             5
#define STCP_SO_AUTO_SAMPLES           6
#define STCP_AUTO_SAMPLES_DEFAULT      4U
#define STCP_AUTO_SAMPLES_MAX          32U
#define STCP_SO_AUTO_SLOT_BYTES        7
#define STCP_SO_CHUNK_SIZE             8
#define STCP_SO_CHUNK_AUTO_PERCENT     9
#define STCP_SO_CHUNK_AUTO_MIN         10
#define STCP_SO_CHUNK_AUTO_MAX         11
/* Development routing only: NOT post-quantum protection. */
#define STCP_SO_HNDL                   12
#define STCP_SO_HNDL_STATS             13
struct stcp_hndl_stats {
    u64 legacy_tx_bytes, legacy_rx_bytes;
    u64 hndl_tx_bytes, hndl_rx_bytes;
    u64 hndl_tx_calls, hndl_rx_calls;
    u64 legacy_handshake_calls, hndl_handshake_calls;
};
#define STCP_CHUNK_AUTO_PERCENT_DEFAULT 5U
#define STCP_CHUNK_AUTO               0
#define STCP_CHUNK_MIN                128
#define STCP_CHUNK_LEGACY             (2 * 1024 * 1024)
#define STCP_AUTO_SLOT_BYTES_DEFAULT   32U
#define STCP_AUTO_SLOT_BYTES_MAX       256U

struct stcp_auto_stats {
    u64 off;
    u64 levels[5];
};
#define STCP_COMPRESSION_DEFAULT_THRESHOLD 1024U
#define STCP_COMPRESSION_DEFAULT_LEVEL 3U

#define STCP_COMPRESSION_LEVEL_VERY_FAST 1
#define STCP_COMPRESSION_LEVEL_FAST      2
#define STCP_COMPRESSION_LEVEL_DEFAULT   3
#define STCP_COMPRESSION_LEVEL_HIGH      4
#define STCP_COMPRESSION_LEVEL_VERY_HIGH 5

/* Runtime policy used by sockets that keep the compression level on default. */
u32 stcp_compression_get_default_compression_level(void);

struct stcp_compression_stats {
    unsigned long long tx_attempts;
    unsigned long long tx_compressed_frames;
    unsigned long long tx_fallback_frames;
    unsigned long long tx_input_bytes;
    unsigned long long tx_wire_bytes;
    unsigned long long tx_errors;
    unsigned long long rx_compressed_frames;
    unsigned long long rx_wire_bytes;
    unsigned long long rx_output_bytes;
    unsigned long long rx_errors;
};
