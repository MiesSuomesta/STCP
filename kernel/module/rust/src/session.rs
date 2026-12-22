use alloc::{
    boxed::Box,
    collections::VecDeque,
    vec::Vec,
};

use core::{
    ptr,
    sync::atomic::{AtomicU32, AtomicU64, Ordering},
};

use crate::{
    crypto::{
        AES_GCM_TAG_LEN,
        NONCE_LEN,
        PUBLIC_KEY_WIRE_LEN,
    },
    carrier::{
        debug_event,
        incoming_queue,
        wake_accept,
        wake_recv,
    },
    byte_queue::{ByteQueue, RX_WIRE_BUDGET, RX_APP_BUDGET, RX_REORDER_BUDGET, RX_CHUNK_LIMIT, RX_FRAME_DATA_LIMIT},
    compression::{
        self, CompressionLevel, CompressionMode, FLAG_COMPRESSED, FLAG_COMPRESSION_CAPABLE,
    },
    error::StcpError,
    frame::{
        encode_frame,
        Header,
        PacketType,
        STCP_FRAME_PAYLOAD_LEN,
        STCP_STREAM_FRAME_PAYLOAD_LEN,
        STCP_UDP_FRAME_PAYLOAD_LEN,
        STCP_HEADER_LEN,
    },
    spinlock::SpinLock,
    state::{
        Address,
        Connection,
        EndpointConnection,
        Side,
        SocketState,
        BufferedFrame,
        PendingFrame,
        StcpContext,
    },
};

#[derive(Clone, Copy)]
struct ListenerEntry {
    address: Address,
    ctx: usize,
}

static LISTENERS: SpinLock<Vec<ListenerEntry>> =
    SpinLock::new(Vec::new());

static NEXT_CONNECTION_ID: AtomicU32 = AtomicU32::new(1);

// Module-wide, monotonic parser diagnostics. Relaxed ordering is sufficient.

// Module-wide UDP reliability diagnostics; no wire or timer changes.
static TX_WINDOW_FULL: AtomicU64 = AtomicU64::new(0);
static ACK_TX_COUNT: AtomicU64 = AtomicU64::new(0);
static ACK_RX_COUNT: AtomicU64 = AtomicU64::new(0);
static ACK_RTT_SAMPLES: AtomicU64 = AtomicU64::new(0);
static ACK_RTT_SUM_NS: AtomicU64 = AtomicU64::new(0);
static ACK_RTT_MAX_NS: AtomicU64 = AtomicU64::new(0);
static RETX_FRAMES: AtomicU64 = AtomicU64::new(0);
static RETX_TIMEOUT_COUNT: AtomicU64 = AtomicU64::new(0);
static TX_WAKEUP_COUNT: AtomicU64 = AtomicU64::new(0);
static TX_RESUME_SAMPLES: AtomicU64 = AtomicU64::new(0);
static TX_RESUME_SUM_NS: AtomicU64 = AtomicU64::new(0);
static TX_RESUME_MAX_NS: AtomicU64 = AtomicU64::new(0);
unsafe extern "C" { fn stcp_diag_now_ns() -> u64; }
#[inline]
fn diag_now_ns() -> u64 { unsafe { stcp_diag_now_ns() } }
#[inline]
fn diag_inc(counter: &AtomicU64) { counter.fetch_add(1, Ordering::Relaxed); }
#[inline]
fn diag_sample(count: &AtomicU64, sum: &AtomicU64, max: &AtomicU64, ns: u64) {
    diag_inc(count);
    sum.fetch_add(ns, Ordering::Relaxed);
    max.fetch_max(ns, Ordering::Relaxed);
}
#[unsafe(no_mangle)]
pub extern "C" fn stcp_diag_snapshot(out: *mut u64) {
    if out.is_null() { return; }
    let values = [
        TX_WINDOW_FULL.load(Ordering::Relaxed),
        ACK_TX_COUNT.load(Ordering::Relaxed),
        ACK_RX_COUNT.load(Ordering::Relaxed),
        ACK_RTT_SAMPLES.load(Ordering::Relaxed),
        ACK_RTT_SUM_NS.load(Ordering::Relaxed),
        ACK_RTT_MAX_NS.load(Ordering::Relaxed),
        RETX_FRAMES.load(Ordering::Relaxed),
        RETX_TIMEOUT_COUNT.load(Ordering::Relaxed),
        TX_WAKEUP_COUNT.load(Ordering::Relaxed),
        TX_RESUME_SAMPLES.load(Ordering::Relaxed),
        TX_RESUME_SUM_NS.load(Ordering::Relaxed),
        TX_RESUME_MAX_NS.load(Ordering::Relaxed),
    ];
    unsafe { core::ptr::copy_nonoverlapping(values.as_ptr(), out, values.len()); }
}

static RX_PARSER_EMPTY: AtomicU64 = AtomicU64::new(0);
static RX_PARSER_FRAMES: AtomicU64 = AtomicU64::new(0);
static RX_PARSER_LIMIT_HITS: AtomicU64 = AtomicU64::new(0);
// Ready-state parser passes skipped because the incoming wire queue was empty.
static RX_PARSER_EMPTY_FASTPATH: AtomicU64 = AtomicU64::new(0);

// Separate getter preserves the existing StcpParserPerf C ABI layout.
#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_parser_empty_fastpath_count() -> u64 {
    RX_PARSER_EMPTY_FASTPATH.load(Ordering::Relaxed)
}

#[repr(C)]
pub struct StcpParserPerf {
    rx_parser_empty: u64,
    rx_parser_frames: u64,
    rx_parser_limit_hits: u64,
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_parser_perf_snapshot(out: *mut StcpParserPerf) {
    if out.is_null() { return; }
    let snapshot = StcpParserPerf {
        rx_parser_empty: RX_PARSER_EMPTY.load(Ordering::Relaxed),
        rx_parser_frames: RX_PARSER_FRAMES.load(Ordering::Relaxed),
        rx_parser_limit_hits: RX_PARSER_LIMIT_HITS.load(Ordering::Relaxed),
    };
    unsafe { core::ptr::write(out, snapshot); }
}


unsafe extern "C" {
    fn stcp_carrier_destroy(carrier: *mut core::ffi::c_void);
}



struct ParserGuard<'a> { ctx: &'a StcpContext }
impl Drop for ParserGuard<'_> { fn drop(&mut self) { self.ctx.parser_busy.store(false, Ordering::Release); } }
fn try_parser_guard(ctx: &StcpContext) -> Option<ParserGuard<'_>> {
    ctx.parser_busy.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).ok().map(|_| ParserGuard { ctx })
}
struct WireFrame { header: Header, payload: Vec<u8> }
fn extract_next_wire_frame(ctx: &StcpContext, queue: &SpinLock<ByteQueue>) -> Result<Option<WireFrame>, StcpError> {
    check_rx_deadline(ctx)?;
    debug_event(350, ctx, 0, 0);
    let mut retries = 0usize;
    loop {
        retries = retries.saturating_add(1);
        if retries > 1024 {
            crate::carrier::debug_event(208, ctx, retries, queue.lock().len());
            return Err(StcpError::Protocol);
        }
        let header = {
            let mut wire = queue.lock();
            if wire.len() < STCP_HEADER_LEN {
                let partial = wire.len(); drop(wire);
                observe_partial_frame(ctx, partial);
                return Ok(None);
            }
            let header = match peek_header(&wire) {
                Ok(header) => header,
                Err(StcpError::Again) => return Ok(None),
                Err(StcpError::Protocol) => { wire.discard(1); continue; }
                Err(error) => return Err(error),
            };
            if matches!(header.packet_type, PacketType::DataChunk | PacketType::DataChunkEnd) &&
               header.payload_len > frame_payload_len(ctx).min(RX_FRAME_DATA_LIMIT) + NONCE_LEN + AES_GCM_TAG_LEN + 10 {
                return Err(StcpError::Kernel(-105));
            }
            let frame_len = STCP_HEADER_LEN.checked_add(header.payload_len).ok_or(StcpError::Protocol)?;
            if wire.len() < frame_len {
                let partial = wire.len(); drop(wire); observe_partial_frame(ctx, partial); return Ok(None);
            }
            header
        };
        crate::carrier::debug_event(203, ctx, header.packet_type as usize, header.payload_len);
        if pause_for_tcp_frame(ctx, &header) { return Ok(None); }
        if matches!(header.packet_type, PacketType::DataChunk | PacketType::DataChunkEnd) {
            let mut inner = ctx.inner.lock();
            if header.sequence == inner.expected_rx_sequence &&
               inner.rx_app_data.owned_capacity_room(RX_APP_BUDGET, RX_CHUNK_LIMIT) != 0 {
                inner.rx_app_data.reserve_owned_slot()?;
            }
        }
        let payload = {
            let mut wire = queue.lock();
            let current = peek_header(&wire)?;
            if current.packet_type != header.packet_type || current.payload_len != header.payload_len || current.sequence != header.sequence || current.acknowledgment != header.acknowledgment || current.connection_id != header.connection_id {
                continue;
            }
                match wire.take_after_prefix(STCP_HEADER_LEN, header.payload_len) {
                    Ok(payload) => payload,
                    Err(error) => {
                        if matches!(error, StcpError::NoMem) {
                            /* NOMEM-9002: complete wire frame existed but
                             * extracting its payload into an owned Vec failed.
                             * arg0=payload_len, arg1=packet type. */
                            crate::carrier::debug_event(
                                9002,
                                ctx,
                                header.payload_len,
                                header.packet_type as usize,
                            );
                        }
                        return Err(error);
                    }
                }
        };
        clear_partial_frame(ctx);
        return Ok(Some(WireFrame { header, payload }));
    }
}

//
// !!! KEEP IN SYNC WITH ZEPHYR MODULE !!!
//
const STCP_SEND_WINDOW: usize = 8;

unsafe extern "C" {
    fn stcp_get_send_window() -> u32;
}

#[inline]
fn udp_send_window() -> usize {
    (unsafe { stcp_get_send_window() } as usize).clamp(8, 128)
}
const STCP_ACK_EVERY_FRAMES: u8 = 4;

const STCP_MAX_RETRANSMIT_PER_TICK: usize = 4;
const STCP_MIN_RTO_MS: u32 = 20;
unsafe extern "C" {
    fn stcp_get_retransmit_initial_rto_ms() -> u32;
    fn stcp_get_retransmit_min_rto_ms() -> u32;
    fn stcp_get_retransmit_pacing_ms() -> u32;
    fn stcp_get_retransmit_batch_limit() -> u32;
    fn stcp_get_retransmit_max_rto_ms() -> u32;
    fn stcp_get_retransmit_max_retries() -> u32;
}

fn max_rto_ms() -> u32 {
    unsafe { stcp_get_retransmit_max_rto_ms() }.clamp(STCP_MIN_RTO_MS, 600_000)
}

fn initial_rto_ms() -> u32 {
    clamp_rto(unsafe { stcp_get_retransmit_initial_rto_ms() })
}

fn max_retries() -> u8 {
    unsafe { stcp_get_retransmit_max_retries() }.clamp(1, 64) as u8
}

fn clamp_rto(ms: u32) -> u32 {
    let max = max_rto_ms();
    let min = unsafe { stcp_get_retransmit_min_rto_ms() }.clamp(STCP_MIN_RTO_MS, max);
    ms.clamp(min, max)
}

fn update_rtt_estimator(inner: &mut crate::state::ContextInner, sample_ms: u32) {
    let sample_ms = sample_ms.max(1);

    match inner.srtt_ms {
        None => {
            inner.srtt_ms = Some(sample_ms);
            inner.rttvar_ms = (sample_ms / 2).max(1);
        }
        Some(srtt) => {
            let error = srtt.abs_diff(sample_ms);
            inner.rttvar_ms = ((3 * inner.rttvar_ms) + error) / 4;
            inner.srtt_ms = Some(((7 * srtt) + sample_ms) / 8);
        }
    }

    let srtt = inner.srtt_ms.unwrap_or(sample_ms);
    inner.rto_ms = clamp_rto(
        srtt.saturating_add(4u32.saturating_mul(inner.rttvar_ms)),
    );
    inner.stats.rtt_samples = inner.stats.rtt_samples.saturating_add(1);
}

fn reset_reliability(inner: &mut crate::state::ContextInner) {
    inner.srtt_ms = None;
    inner.rttvar_ms = 0;
    inner.rto_ms = initial_rto_ms();
    inner.last_ack_sent = None;
    inner.rx_frames_since_ack = 0;
    inner.last_retransmit_batch_ms = None;
    inner.stats = crate::state::ReliabilityStats::new();
}

fn connection_id(ctx: &StcpContext) -> u64 {
    ctx.inner.lock().connection_id as u64
}

pub fn set_owner(ctx: &StcpContext, owner: usize) {
    let mut inner = ctx.inner.lock();
    inner.owner = owner;

    if let Some(endpoint) = &inner.connection {
        endpoint.shared.set_owner(endpoint.side, owner);
    }
}

fn send_frame(
    ctx: &StcpContext,
    shared: &crate::state::SharedConnection,
    side: Side,
    frame: &[u8],
    flags: i32,
) -> Result<(), StcpError> {
    crate::carrier::debug_event(304, ctx, frame.len(), flags as usize);
    let (carrier_ptr, connection_id) = {
        let inner = ctx.inner.lock();
        (inner.carrier, inner.connection_id)
    };
    crate::carrier::debug_event(305, ctx, carrier_ptr, connection_id as usize);

    if frame.len() < STCP_HEADER_LEN {
        return Err(StcpError::Protocol);
    }

    /* Frames are encoded with the final connection id. Avoid a full-frame copy. */
    let _ = connection_id;
    crate::carrier::debug_event(306, ctx, carrier_ptr, frame.len());
    let result = crate::carrier::transmit(
        shared,
        side,
        carrier_ptr,
        frame,
        flags,
    );
    crate::carrier::debug_event(307, ctx, result.is_ok() as usize, frame.len());
    result
}

pub fn bind(
    ctx: &StcpContext,
    addr: u32,
    port: u16,
) -> Result<(), StcpError> {
    let mut inner = ctx.inner.lock();

    if inner.state != SocketState::New {
        return Err(StcpError::InvalidState);
    }

    inner.local = Some(Address { addr, port });
    inner.state = SocketState::Bound;

    Ok(())
}

pub fn listen(
    ctx: &StcpContext,
    backlog: i32,
) -> Result<(), StcpError> {
    let address = {
        let inner = ctx.inner.lock();

        if inner.state != SocketState::Bound {
            return Err(StcpError::InvalidState);
        }

        inner.local.ok_or(StcpError::InvalidState)?
    };

    let ctx_ptr = ptr::from_ref(ctx) as usize;
    let mut listeners = LISTENERS.lock();

    if listeners.iter().any(|entry| entry.address == address) {
        return Err(StcpError::AddressInUse);
    }

    // Do not publish Listening until registration can complete without allocation.
    listeners.try_reserve(1).map_err(|_| StcpError::NoMem)?;
    let mut inner = ctx.inner.lock();
    if inner.state != SocketState::Bound {
        return Err(StcpError::InvalidState);
    }
    inner.backlog = backlog.max(1) as usize;
    inner.state = SocketState::Listening;
    listeners.push(ListenerEntry {
        address,
        ctx: ctx_ptr,
    });
    drop(inner);
    crate::carrier::debug_event(230, ctx, address.port as usize, listeners.len());

    Ok(())
}

pub fn connect(
    ctx: &StcpContext,
    addr: u32,
    port: u16,
) -> Result<(), StcpError> {
    debug_event(320, ctx, 0, 0);
    {
        let inner = ctx.inner.lock();

        if inner.state != SocketState::New &&
           inner.state != SocketState::Bound
        {
            return Err(StcpError::InvalidState);
        }
    }

    let target = Address { addr, port };
    let shared = crate::state::SharedConnection::try_new(Connection::new())?;

    /*
     * UDP is connectionless at the carrier layer. The client must not create
     * or enqueue a server child through the in-kernel listener registry.
     *
     * The client sends the first PublicKey datagram with a fresh connection
     * ID. The UDP listener creates the server child only when that datagram is
     * received, because only then are the real peer address and port known.
     */

    // STCP_TCP_CARRIER_SINGLE_ACCEPT_PATH
    // A real TCP connection must use the child attached to its accepted carrier.
    // Do not also enqueue a registry child: kernel_accept() can finish before
    // Rust connect() publishes that child, leaving two independent accept queues.
    // Keep the registry path only for carrierless in-memory connections.
    let carrier_backed_tcp = ctx.transport == crate::state::Transport::Tcp && ctx.inner.lock().carrier != 0;
    if ctx.transport == crate::state::Transport::Udp || carrier_backed_tcp {
        let mut inner = ctx.inner.lock();

        inner.peer = Some(target);

        if inner.connection_id == 0 {
            inner.connection_id =
                NEXT_CONNECTION_ID.fetch_add(1, Ordering::Relaxed) as u64;

            if inner.connection_id == 0 {
                inner.connection_id =
                    NEXT_CONNECTION_ID.fetch_add(1, Ordering::Relaxed) as u64;
            }
        }

        inner.state = SocketState::Handshake;
        inner.connection = Some(EndpointConnection {
            shared: shared.clone(),
            side: Side::A,
        });

        inner.tx_nonce = 0;
        inner.expected_rx_nonce = 0;
        inner.tx_sequence = 0;
        inner.expected_rx_sequence = 0;
        inner.highest_acked_sequence = None;
        reset_reliability(&mut inner);
        inner.pending_frames.clear();
        inner.diag_window_blocked = false;
        inner.diag_ack_release_ns = None;
        inner.out_of_order_frames.clear();
        inner.last_rx_sequence = None;

        shared.set_owner(Side::A, inner.owner);
        return Ok(());
    }

    /*
     * Prefer the existing in-kernel paired fast path when the destination
     * listener is local.  A remote Linux/Raspberry peer is not present in
     * this process-local registry, so absence here must not be reported as
     * ECONNREFUSED after the TCP carrier has already connected successfully.
     */
    let listener_ptr = {
        let listeners = LISTENERS.lock();

        listeners
            .iter()
            .find(|entry| {
                entry.address.port == target.port &&
                (entry.address.addr == target.addr || entry.address.addr == 0)
            })
            .map(|entry| entry.ctx)
    };

    crate::carrier::debug_event(231, ctx, target.port as usize, listener_ptr.unwrap_or(0));

    if listener_ptr.is_none() {
        let mut inner = ctx.inner.lock();

        inner.peer = Some(target);

        if inner.connection_id == 0 {
            inner.connection_id =
                NEXT_CONNECTION_ID.fetch_add(1, Ordering::Relaxed) as u64;

            if inner.connection_id == 0 {
                inner.connection_id =
                    NEXT_CONNECTION_ID.fetch_add(1, Ordering::Relaxed) as u64;
            }
        }

        inner.state = SocketState::Handshake;
        inner.connection = Some(EndpointConnection {
            shared: shared.clone(),
            side: Side::A,
        });

        inner.tx_nonce = 0;
        inner.expected_rx_nonce = 0;
        inner.tx_sequence = 0;
        inner.expected_rx_sequence = 0;
        inner.highest_acked_sequence = None;
        reset_reliability(&mut inner);
        inner.pending_frames.clear();
        inner.diag_window_blocked = false;
        inner.diag_ack_release_ns = None;
        inner.out_of_order_frames.clear();
        inner.last_rx_sequence = None;

        shared.set_owner(Side::A, inner.owner);
        return Ok(());
    }

    let listener_ptr = listener_ptr.unwrap();

    let client_local = {
        let inner = ctx.inner.lock();
        inner.local.unwrap_or(Address { addr: 0, port: 0 })
    };

    let child_ctx = StcpContext::connected_child(
        ctx.transport,
        target,
        client_local,
        shared.clone(),
    )?;

    let child = crate::state::try_box_context(child_ctx)?;

    // Construction may allocate or yield. Revalidate the registry before
    // borrowing its raw pointer, and keep it locked through publication/wake.
    // release() unregisters before freeing the listener or its C owner.
    let listeners = LISTENERS.lock();
    if !listeners.iter().any(|entry| entry.ctx == listener_ptr && (entry.address.port == target.port && (entry.address.addr == target.addr || entry.address.addr == 0))) {
        return Err(StcpError::ConnectionRefused);
    }
    let listener = unsafe { &*(listener_ptr as *const StcpContext) };


    let listener_owner = {
        let mut inner = listener.inner.lock();

        if inner.state != SocketState::Listening {
            return Err(StcpError::ConnectionRefused);
        }

        if inner.accept_queue.len() >= inner.backlog {
            return Err(StcpError::Again);
        }

        // Every failure precedes client state and queue publication.
        inner.accept_queue.try_reserve(1).map_err(|_| StcpError::NoMem)?;

        {
            let mut inner = ctx.inner.lock();
            if inner.state != SocketState::New && inner.state != SocketState::Bound {
                return Err(StcpError::InvalidState);
            }

            inner.peer = Some(target);
            inner.state = SocketState::Handshake;
            inner.connection = Some(EndpointConnection {
                shared: shared.clone(),
                side: Side::A,
            });

            inner.tx_nonce = 0;
            inner.expected_rx_nonce = 0;
            inner.tx_sequence = 0;
            inner.expected_rx_sequence = 0;
            inner.highest_acked_sequence = None;
            reset_reliability(&mut inner);
            inner.pending_frames.clear();
        inner.diag_window_blocked = false;
        inner.diag_ack_release_ns = None;
            inner.out_of_order_frames.clear();
            inner.last_rx_sequence = None;
            shared.set_owner(Side::A, inner.owner);
        }

        inner.accept_queue.push_back(child);
        inner.owner
    };

    wake_accept(listener_owner);
    drop(listeners);
    Ok(())
}

pub fn start_handshake(ctx: &StcpContext) -> Result<(), StcpError> {
    crate::carrier::debug_event(300, ctx, 0, 0);
    {
        let inner = ctx.inner.lock();
        crate::carrier::debug_event(301, ctx, inner.carrier, inner.state as usize);

        if inner.state != SocketState::Handshake {
            return Err(StcpError::InvalidState);
        }

        if inner.carrier == 0 {
            return Err(StcpError::Kernel(-107));
        }
    }

    {
        let mut inner = ctx.inner.lock();
        inner.handshake_started();
    }
    let result = send_public_key(ctx);
    crate::carrier::debug_event(309, ctx, result.is_ok() as usize, 0);

    /*
     * UDP server children can receive the peer PublicKey (and even the
     * peer HandshakeDone) before userspace reaches accept() and calls
     * start_handshake(). queue_to_context() normally advances the parser,
     * but a concurrent parser guard can legitimately defer that pass.
     *
     * After emitting our PublicKey, immediately retry handshake progress so
     * any already queued peer handshake frame is consumed before the kernel
     * accept path goes to sleep waiting for Ready.
     *
     * This is safe for the TCP/253 path as well: with no queued handshake
     * frame progress_handshake() is a no-op, and no wire behavior changes.
     */
    result?;
    progress_handshake(ctx)
}

pub fn progress_handshake(ctx: &StcpContext) -> Result<(), StcpError> {
    check_rx_deadline(ctx)?;
    let state = ctx.inner.lock().state;

    if state == SocketState::Handshake {
        finish_handshake_result(ctx, process_handshake_frames(ctx))?;
    }

    Ok(())
}


/// Test-only deterministic RX injection seam for HB-01/HB-02.
///
/// Caller must provide a live Handshake context with an attached carrier and
/// fully encoded STCP frames, including a valid authenticated DATA frame.
/// This function does NOT generate keys or bypass authentication. The entire
/// batch is queued before the real production handshake parser is invoked.
/// Return: (Ready, remaining queued wire bytes). The test must then drive the
/// normal established RX path and compare the delivered plaintext exactly.
/// Do not enable the `stcp_hb_test` feature in release builds.
#[cfg(feature = "stcp_hb_test")]
pub fn hb_test_inject_handshake_batch(
    ctx: &StcpContext,
    encoded_wire_batch: &[u8],
) -> Result<(bool, usize), StcpError> {
    if ctx.inner.lock().state != SocketState::Handshake {
        return Err(StcpError::InvalidState);
    }
    let (shared, side) = connection_for_handshake(ctx)?;
    let queue = incoming_queue(&shared, side);
    {
        let mut wire = queue.lock();
        // Never overwrite an existing partial frame or unrelated input.
        if !wire.is_empty() {
            return Err(StcpError::InvalidState);
        }
        wire.push_slice_bounded(encoded_wire_batch, RX_WIRE_BUDGET, RX_CHUNK_LIMIT)?;
    }
    // Invoke the actual production parser and crypto state machine.
    progress_handshake(ctx)?;
    let ready = ctx.inner.lock().state == SocketState::Ready;
    let remaining = queue.lock().len();
    Ok((ready, remaining))
}


/// Test-only HB-01/HB-02 assertion using the production RX path.
///
/// Preconditions: `ctx` is an initialized Handshake endpoint; `wire_batch`
/// contains a real peer PublicKey, HandshakeDone, and authenticated DATA
/// produced with that peer's negotiated session keys. The caller owns
/// session creation and fixture generation; this function never bypasses
/// cryptographic verification or fabricates a Ready state.
///
/// Returns the queued DATA byte count and delivered plaintext length.
#[cfg(feature = "stcp_hb_test")]
pub fn hb_test_assert_first_data(
    ctx: &StcpContext,
    wire_batch: &[u8],
    expected_plaintext: &[u8],
) -> Result<(usize, usize), StcpError> {
    if expected_plaintext.is_empty() {
        return Err(StcpError::InvalidState);
    }
    let (ready, queued_bytes) = hb_test_inject_handshake_batch(ctx, wire_batch)?;
    if !ready || queued_bytes == 0 {
        return Err(StcpError::Protocol);
    }
    let mut output = Vec::new();
    output.try_reserve_exact(expected_plaintext.len() + 1)
        .map_err(|_| StcpError::NoMem)?;
    output.resize(expected_plaintext.len() + 1, 0);
    let delivered = recv(ctx, &mut output)?;
    if delivered != expected_plaintext.len() ||
        &output[..delivered] != expected_plaintext {
        return Err(StcpError::Protocol);
    }
    // A second receive must not redeliver the first application message.
    // Other independent incoming application frames are outside this fixture.
    match recv(ctx, &mut output) {
        Err(StcpError::Again) => Ok((queued_bytes, delivered)),
        _ => Err(StcpError::Protocol),
    }
}

fn send_public_key(ctx: &StcpContext) -> Result<(), StcpError> {
    crate::carrier::debug_event(302, ctx, 0, 0);
    let (shared, side, public_key) = {
        let inner = ctx.inner.lock();

        if inner.state != SocketState::Handshake {
            return Err(StcpError::InvalidState);
        }

        let endpoint = inner
            .connection
            .as_ref()
            .ok_or(StcpError::InvalidState)?;

        (
            endpoint.shared.clone(),
            endpoint.side,
            inner.crypto.public_key(),
        )
    };

    let mut public_header = Header::with_numbers(
        PacketType::PublicKey,
        public_key.len(),
        0,
        0,
        connection_id(ctx),
    )?;
    public_header.flags |= FLAG_COMPRESSION_CAPABLE;
    let encoded_header = public_header.encode();
    let mut frame = Vec::new();
    frame.try_reserve_exact(STCP_HEADER_LEN + public_key.len())
        .map_err(|_| StcpError::NoMem)?;
    frame.extend_from_slice(&encoded_header);
    frame.extend_from_slice(&public_key);
    crate::carrier::debug_event(303, ctx, frame.len(), connection_id(ctx) as usize);

    send_frame(ctx, &shared, side, &frame, 0)?;
    crate::carrier::debug_event(308, ctx, frame.len(), 0);
    Ok(())
}

fn process_handshake_frames(ctx: &StcpContext) -> Result<(), StcpError> {
    let Some(guard) = try_parser_guard(ctx) else {
        ctx.parser_pending.store(true, Ordering::Release);
        crate::carrier::debug_event(209, ctx, 1, 0);
        return Ok(());
    };
    let result = finish_handshake_result(ctx, process_handshake_frames_locked(ctx));
    drop(guard);
    if result.is_ok() { drain_deferred_parser(ctx); }
    result
}

fn process_handshake_frames_locked(ctx: &StcpContext) -> Result<(), StcpError> {
    let (shared,side)=connection_for_handshake(ctx)?; let queue=incoming_queue(&shared,side);
    let mut received_key:Option<[u8;PUBLIC_KEY_WIRE_LEN]>=None; let mut received_done=false;
    let udp = ctx.transport == crate::state::Transport::Udp;
    loop {
        // STCP_HANDSHAKE_DONE_BEFORE_KEY
        // RX can derive keys and send Done before accept emits our PublicKey.
        // Done is a boundary only once the peer key is also available. Honor
        // Done from an earlier parser pass as well, and leave DATA untouched.
        let have_handshake_inputs = {
            let inner = ctx.inner.lock();
            (received_done || inner.peer_handshake_done) &&
                (received_key.is_some() || inner.crypto.ready())
        };
        if have_handshake_inputs {
            break;
        }
 let Some(frame)=extract_next_wire_frame(ctx,queue)? else { break; }; match frame.header.packet_type {
        PacketType::PublicKey => {
            if frame.payload.len()!=PUBLIC_KEY_WIRE_LEN ||
                frame.header.flags & !(FLAG_COMPRESSION_CAPABLE) != 0 {
                crate::carrier::debug_event(9113, ctx, 1, frame.payload.len());
                return Err(StcpError::Protocol);
            }
            let mut key = [0u8; PUBLIC_KEY_WIRE_LEN];
            key.copy_from_slice(&frame.payload);
            let capable = frame.header.flags & FLAG_COMPRESSION_CAPABLE != 0;
            {
                let mut inner = ctx.inner.lock();
                if let Some(previous) = received_key.or(inner.handshake_peer_key) {
                    if udp && previous == key && inner.peer_compression_capable == capable {
                        crate::carrier::debug_event(9114, ctx, 1, 0);
                        continue;
                    }
                    crate::carrier::debug_event(9113, ctx, 2, 0);
                    return Err(StcpError::Protocol);
                }
                if inner.crypto.ready() { return Err(StcpError::Protocol); }
                inner.peer_compression_capable = capable;
            }
            crate::crypto::crypto_diag_stage_set(20);
            received_key = Some(key);
        }
        PacketType::HandshakeDone => {
            if !frame.payload.is_empty() || frame.header.flags != 0 {
                crate::carrier::debug_event(9113, ctx, 3, frame.payload.len());
                return Err(StcpError::Protocol);
            }
            if received_done || ctx.inner.lock().peer_handshake_done {
                if udp {
                    crate::carrier::debug_event(9114, ctx, 2, 0);
                    continue;
                }
                return Err(StcpError::Protocol);
            }
            received_done = true;

            /* Done may precede PublicKey. The loop-level boundary check
             * handles either order without consuming application DATA. */
            crate::carrier::debug_event(253, ctx, queue.lock().len(), 0);
            // The next loop checks both Done and key before stopping.
        }
        PacketType::DataChunk | PacketType::DataChunkEnd if udp => {
            // Do not deliver or ACK early data; reliable UDP can retransmit it.
            crate::carrier::debug_event(9115, ctx, frame.header.packet_type as usize, frame.payload.len());
        }
        _ => { crate::carrier::debug_event(9113,ctx,frame.header.packet_type as usize,frame.payload.len()); return Err(StcpError::Protocol); }
    }}
    if let Some(key)=received_key {
        /*
         * Do not hold ctx.inner's busy-spin lock across X25519/KDF.
         *
         * On Zephyr the connect waiter concurrently calls
         * stcp_rust_is_connected(), which takes the same SpinLock.  If RX
         * keeps the lock while doing the relatively long software X25519,
         * the waiter can busy-spin on the same CPU and starve the RX thread
         * that owns the lock.  Snapshot the crypto context and role under
         * the lock, perform crypto without the lock, then publish the
         * derived context under a short lock.
         */
        let (role, mut crypto) = {
            let mut inner = ctx.inner.lock();
            if !inner.handshake_begin_derivation() {
                return Err(StcpError::InvalidState);
            }
            let role = inner.role;
            let crypto = inner.crypto.take_handshake_crypto()?;
            (role, crypto)
        };

        // A cryptographic failure is fatal; never retry this handshake.
        if crypto.derive_session_keys(&key, role).is_err() {
            return Err(StcpError::Protocol);
        }

        let install_result = {
            let mut inner = ctx.inner.lock();

            // Publish only to a valid handshake context.
            match inner.handshake_install_crypto(crypto) {
                Ok(()) => {
                    inner.handshake_peer_key = Some(key);
                    Ok(())
                }
                Err(rejected) => Err(rejected),
            }
        };

        // The socket spinlock has been released.
        if let Err(rejected) = install_result {
            drop(rejected);
            return Err(StcpError::Protocol);
        }

        let done=encode_frame(PacketType::HandshakeDone,connection_id(ctx),&[])?;
        send_frame(ctx,&shared,side,&done,0)?;
    }
    {
        let mut inner = ctx.inner.lock();

        if received_done {
            inner.handshake_note_peer_done();
            crate::carrier::debug_event(251, ctx, 1, 0);
        }

        /*
         * The local crypto context becoming ready only means that we have
         * received and processed the peer public key.  It does NOT mean that
         * the peer has finished installing its keys and accepted our
         * HandshakeDone frame yet.
         *
         * Marking the socket Ready at that earlier point created an
         * intermittent first-DATA race: connect() returned success and the
         * client sent application bytes while the accepted child was still in
         * Handshake.  The first frame could then be consumed as a handshake
         * frame or left unprocessed until both userspace peers timed out.
         */
        if inner.crypto.ready() && inner.peer_handshake_done {
            if inner.handshake_try_ready() {
                crate::carrier::debug_event(252, ctx, 1, 0);
            }
        } else {
            crate::carrier::debug_event(
                250,
                ctx,
                inner.crypto.ready() as usize,
                inner.peer_handshake_done as usize,
            );
        }
    }
    Ok(())
}

pub fn create_external_tcp_child(
    listener: &StcpContext,
    local_addr: u32,
    local_port: u16,
    peer_addr: u32,
    peer_port: u16,
) -> Result<Box<StcpContext>, StcpError> {
    debug_event(333, listener, 0, 0);
    let (backlog, queued) = {
        let inner = listener.inner.lock();
        if inner.state != SocketState::Listening || listener.transport == crate::state::Transport::Udp {
            return Err(StcpError::InvalidState);
        }
        (inner.backlog, inner.accept_queue.len())
    };

    if queued >= backlog {
        return Err(StcpError::Again);
    }

    let shared = crate::state::SharedConnection::try_new(Connection::new())?;
    let child = StcpContext::connected_child(
        listener.transport,
        Address { addr: local_addr, port: local_port },
        Address { addr: peer_addr, port: peer_port },
        shared,
    )?;

    Ok(crate::state::try_box_context(child)?)
}

pub fn connection_id_value(ctx: &StcpContext) -> u64 {
    ctx.inner.lock().connection_id as u64
}

pub fn accept(
    ctx: &StcpContext,
) -> Result<Box<StcpContext>, StcpError> {
    debug_event(332, ctx, 0, 0);
    let mut inner = ctx.inner.lock();

    if inner.state != SocketState::Listening {
        return Err(StcpError::InvalidState);
    }

    inner
        .accept_queue
        .pop_front()
        .ok_or(StcpError::Again)
}

pub fn set_compression(ctx: &StcpContext, enabled: bool) {
    let mut inner = ctx.inner.lock();
    inner.compression.mode = if enabled {
        CompressionMode::Auto
    } else {
        CompressionMode::Off
    };
}

pub fn set_compression_threshold(ctx: &StcpContext, threshold: usize) {
    ctx.inner.lock().compression.threshold = threshold;
}

pub fn set_compression_level(ctx: &StcpContext, level: u32) -> Result<(), StcpError> {
    let level = CompressionLevel::from_u32(level).ok_or(StcpError::InvalidState)?;
    ctx.inner.lock().compression.level = level;
    Ok(())
}

pub fn set_auto_samples(ctx: &StcpContext, samples: u32) -> Result<(), StcpError> {
    if !(1..=32).contains(&samples) { return Err(StcpError::InvalidState); }
    ctx.inner.lock().auto_samples = samples;
    Ok(())
}

pub fn set_auto_slot_bytes(ctx: &StcpContext, bytes: u32) -> Result<(), StcpError> {
    if !(1..=256).contains(&bytes) { return Err(StcpError::InvalidState); }
    ctx.inner.lock().auto_slot_bytes = bytes;
    Ok(())
}

pub fn auto_slot_bytes_snapshot(ctx: &StcpContext) -> u32 {
    ctx.inner.lock().auto_slot_bytes
}

pub fn auto_samples_snapshot(ctx: &StcpContext) -> u32 {
    ctx.inner.lock().auto_samples
}

pub fn auto_snapshot(ctx: &StcpContext) -> crate::state::AutoStats {
    ctx.inner.lock().auto_stats
}

#[inline]
fn frame_payload_len(ctx: &StcpContext) -> usize {
    if ctx.transport == crate::state::Transport::Udp {
        STCP_UDP_FRAME_PAYLOAD_LEN
    } else {
        STCP_STREAM_FRAME_PAYLOAD_LEN
    }
}

// A terminal socket must not be mistaken for temporary TX backpressure.
// Snapshot under the state lock; never advance parsing while holding it.
fn terminal_send_error(ctx: &StcpContext) -> Option<StcpError> {
    let inner = ctx.inner.lock();
    if inner.rx_terminal_errno != 0 {
        Some(StcpError::Kernel(inner.rx_terminal_errno))
    } else if matches!(inner.state, SocketState::Closed | SocketState::Error) || inner.peer_eof {
        Some(StcpError::Closed)
    } else {
        None
    }
}

// C readiness: positive = sendable, zero = retry, negative = terminal errno.
// Check again after can_send(), which may process authenticated controls.
pub fn send_ready(ctx: &StcpContext, data_len: usize) -> Result<bool, StcpError> {
    if let Some(error) = terminal_send_error(ctx) { return Err(error); }
    let ready = can_send(ctx, data_len);
    if let Some(error) = terminal_send_error(ctx) { return Err(error); }
    Ok(ready)
}

pub fn can_send(ctx: &StcpContext, data_len: usize) -> bool {
    if progress_handshake(ctx).is_err() {
        return false;
    }

    /* TCP already provides reliable ordered delivery and has no STCP ACK
     * window to drain. Avoid running the RX parser on every TX readiness
     * query; recv() owns parsing on the stream fast path. */
    let carrier_ptr = ctx.inner.lock().carrier;
    let reliable = crate::carrier::reliability_required(carrier_ptr);
    if reliable && process_control_frames(ctx).is_err() {
        return false;
    }

    let frame_count = if data_len == 0 {
        0
    } else {
        data_len.div_ceil(frame_payload_len(ctx))
    };

    let inner = ctx.inner.lock();
    inner.state == SocketState::Ready &&
        inner.pending_frames.len() + frame_count <= if reliable { udp_send_window() } else { STCP_SEND_WINDOW }
}

pub fn send(
    ctx: &StcpContext,
    data: &[u8],
) -> Result<usize, StcpError> {
    debug_event(330, ctx, 0, 0);
    progress_handshake(ctx)?;

    if let Some(error) = terminal_send_error(ctx) { return Err(error); }
    if !is_ready(ctx) {
        return Err(StcpError::Again);
    }

    let carrier_ptr = ctx.inner.lock().carrier;
    let reliable = crate::carrier::reliability_required(carrier_ptr);

    if reliable {
        process_control_frames(ctx)?;
    }

    if let Some(error) = terminal_send_error(ctx) { return Err(error); }
    let (shared, side) = ready_connection(ctx)?;

    if shared.peer_closed(side) {
        return Err(StcpError::Closed);
    }

    let frame_count = if data.is_empty() {
        0
    } else {
        data.len().div_ceil(frame_payload_len(ctx))
    };

    if reliable {
        let mut inner = ctx.inner.lock();
        if inner.pending_frames.len() + frame_count > udp_send_window() {
            diag_inc(&TX_WINDOW_FULL);
            inner.diag_window_blocked = true;
            return Err(StcpError::Again);
        }
    }

    if reliable {
        let mut inner = ctx.inner.lock();
        if let Some(start) = inner.diag_ack_release_ns.take() {
            diag_sample(&TX_RESUME_SAMPLES, &TX_RESUME_SUM_NS, &TX_RESUME_MAX_NS,
                diag_now_ns().saturating_sub(start));
        }
        inner.diag_window_blocked = false;
    }
    let payload_limit = frame_payload_len(ctx);
    let mut position = 0usize;

    while position < data.len() {
        let end = (position + payload_limit).min(data.len());
        let packet_type = if end == data.len() {
            PacketType::DataChunkEnd
        } else {
            PacketType::DataChunk
        };
        let plaintext = &data[position..end];

        /*
         * Snapshot immutable crypto/state under the short socket lock. The C
         * tx_lock serializes sends for this socket, so allocation and AES-GCM
         * can run without holding the Rust spinlock for several milliseconds.
         */
        let (sequence, nonce, acknowledgment, connection_id, crypto) = {
            let inner = ctx.inner.lock();
            if inner.state != SocketState::Ready {
                return Err(StcpError::InvalidState);
            }
            (
                inner.tx_sequence,
                inner.tx_nonce,
                inner.last_rx_sequence.unwrap_or(0),
                inner.connection_id,
                inner.crypto.data_snapshot()?,
            )
        };

        let (compression_config, peer_compression_capable) = {
            let inner = ctx.inner.lock();
            (inner.compression, inner.peer_compression_capable)
        };
        let mut compressed_storage = Vec::new();
        let mut length_prefix = [0u8; 10];
        let mut wire_plaintext = plaintext;
        let mut compressed = false;

        if peer_compression_capable && compression_config.mode == CompressionMode::Auto {
            // A frame below the compression threshold is an AUTO OFF decision.
            // Do not probe or compress it, but expose the decision in socket stats.
            let selected = if compression_config.should_try(plaintext.len()) {
                let (sample_count, slot_bytes) = {
                    let inner = ctx.inner.lock();
                    (inner.auto_samples, inner.auto_slot_bytes)
                };
                compression::auto_sample_level(plaintext, sample_count, slot_bytes)
            } else {
                None
            };
            {
                let mut inner = ctx.inner.lock();
                match selected {
                    Some(level) => {
                        let index = level as usize - 1;
                        inner.auto_stats.levels[index] = inner.auto_stats.levels[index].saturating_add(1);
                    }
                    None => inner.auto_stats.off = inner.auto_stats.off.saturating_add(1),
                }
            }
            if let Some(selected_level) = selected {
            let mut stats = ctx.inner.lock();
            stats.compression_stats.tx_attempts += 1;
            stats.compression_stats.tx_input_bytes += plaintext.len() as u64;
            drop(stats);

            let prefix_len = compression::encode_uvarint(plaintext.len(), &mut length_prefix);
            match compression::compress_block_with_prefix(
                plaintext, selected_level, &length_prefix[..prefix_len],
            ) {
                Ok(candidate) => {
                    if candidate.len() < plaintext.len() {
                        compressed_storage = candidate;
                        wire_plaintext = &compressed_storage;
                        compressed = true;
                    }
                }
                Err(_) => {
                    let mut stats = ctx.inner.lock();
                    stats.compression_stats.tx_errors += 1;
                }
            }

            let mut stats = ctx.inner.lock();
            if compressed {
                stats.compression_stats.tx_compressed_frames += 1;
                stats.compression_stats.tx_wire_bytes += wire_plaintext.len() as u64;
            } else {
                stats.compression_stats.tx_fallback_frames += 1;
                stats.compression_stats.tx_wire_bytes += plaintext.len() as u64;
            }
            } // selected AUTO compression level
        }
        let encrypted_len = wire_plaintext
            .len()
            .checked_add(AES_GCM_TAG_LEN)
            .ok_or(StcpError::Protocol)?;
        let payload_len = NONCE_LEN
            .checked_add(encrypted_len)
            .ok_or(StcpError::Protocol)?;
        let mut header_value = Header::with_numbers(
            packet_type,
            payload_len,
            sequence,
            acknowledgment,
            connection_id,
        )?;
        if compressed {
            header_value.flags |= FLAG_COMPRESSED;
        }
        let header = header_value.encode();
        let frame_len = STCP_HEADER_LEN
            .checked_add(NONCE_LEN)
            .and_then(|value| value.checked_add(encrypted_len))
            .ok_or(StcpError::Protocol)?;
        /*
         * TCP fast path reuses one frame allocation per socket. UDP shares the
         * encrypted bytes because reliability may retain them for retry.
         */
        let mut frame = if reliable {
            Vec::new()
        } else {
            core::mem::take(&mut ctx.inner.lock().tx_frame_scratch)
        };
        frame.clear();
        if frame.capacity() < frame_len {
            // try_reserve_exact takes additional length, not missing capacity.
            // frame.clear() made len zero: reserve the complete wire length.
            frame.try_reserve_exact(frame_len)
                .map_err(|_| StcpError::NoMem)?;
        }
        frame.resize(frame_len, 0);
        frame[..STCP_HEADER_LEN].copy_from_slice(&header);
        frame[STCP_HEADER_LEN..STCP_HEADER_LEN + NONCE_LEN]
            .copy_from_slice(&nonce.to_be_bytes());
        let next_nonce = nonce.checked_add(1).ok_or(StcpError::Crypto)?;
        let next_sequence = sequence.checked_add(1).ok_or(StcpError::Protocol)?;

        // After attempting AEAD, the old nonce must never be used for a new
        // frame. If the frame cannot be committed, invalidate the session.
        let fail_after_crypto = |error: StcpError| {
            fail_rx_error(ctx, error.errno());
            error
        };
        let encrypt_frame = |frame: &mut Vec<u8>| -> Result<(), StcpError> {
            let encrypted_written = crypto
                .encrypt_into(
                    nonce,
                    &header,
                    wire_plaintext,
                    &mut frame[STCP_HEADER_LEN + NONCE_LEN..],
                )
                .map_err(fail_after_crypto)?;
            frame.truncate(STCP_HEADER_LEN + NONCE_LEN + encrypted_written);
            Ok(())
        };

        if reliable {
            // Reserve both allocations before consuming the DATA nonce. The
            // per-socket TX lock serializes producers of pending DATA frames.
            let mut frame = crate::state::SharedFrame::try_new(frame)?;
            ctx.inner.lock().pending_frames.try_reserve(1)
                .map_err(|_| StcpError::NoMem)?;
            encrypt_frame(frame.get_mut().ok_or(StcpError::InvalidState)?)?;
            {
                let mut inner = ctx.inner.lock();
                if inner.state != SocketState::Ready ||
                   inner.tx_sequence != sequence ||
                   inner.tx_nonce != nonce
                {
                    drop(inner);
                    return Err(fail_after_crypto(StcpError::Protocol));
                }
                if inner.pending_frames.len() == inner.pending_frames.capacity() {
                    drop(inner);
                    return Err(fail_after_crypto(StcpError::Protocol));
                }
                inner.tx_nonce = next_nonce;
                inner.tx_sequence = next_sequence;
                let rto_ms = clamp_rto(inner.rto_ms);
                inner.pending_frames.push_back(PendingFrame {
                    sequence,
                    bytes: frame.clone(),
                    last_sent_ms: crate::rx_policy::now_ms(),
                    diag_sent_ns: diag_now_ns(),
                    rto_ms,
                    retries: 0,
                    retransmitted: false,
                });
                inner.stats.sent_frames = inner.stats.sent_frames.saturating_add(1);
            }
            debug_event(337, ctx, 0, 0);
            send_frame(ctx, &shared, side, &frame, 0)?;
        } else {
            encrypt_frame(&mut frame)?;
            {
                let mut inner = ctx.inner.lock();
                if inner.state != SocketState::Ready ||
                   inner.tx_sequence != sequence ||
                   inner.tx_nonce != nonce
                {
                    inner.tx_frame_scratch = frame;
                    drop(inner);
                    return Err(fail_after_crypto(StcpError::Protocol));
                }
                inner.tx_nonce = next_nonce;
                inner.tx_sequence = next_sequence;
            }
            let send_result = send_frame(ctx, &shared, side, &frame, 0);
            ctx.inner.lock().tx_frame_scratch = frame;
            send_result?;
        }
        position = end;
    }

    Ok(data.len())
}

pub fn recv(
    ctx: &StcpContext,
    output: &mut [u8],
) -> Result<usize, StcpError> {
    debug_event(331, ctx, 0, 0);
    crate::carrier::debug_event(101, ctx, output.len(), 0);
    progress_handshake(ctx)?;
    crate::carrier::debug_event(102, ctx, 0, 0);

    if output.is_empty() {
        return Ok(0);
    }

    /*
     * accept() may return before the asynchronous carrier handshake has
     * reached Ready.  For a blocking SOCK_STREAM recv this is not an
     * invalid socket state: report Again so the C wrapper can sleep on
     * recv_wq and retry after the carrier wakes it.
     */
    {
        let inner = ctx.inner.lock();

        if inner.state == SocketState::Handshake {
            return Err(StcpError::Again);
        }

        if inner.state != SocketState::Ready &&
           inner.state != SocketState::Closed
        {
            return Err(if inner.rx_terminal_errno != 0 { StcpError::Kernel(inner.rx_terminal_errno) } else { StcpError::InvalidState });
        }
    }

    crate::carrier::debug_event(110, ctx, 0, 0);
    fill_application_buffer(ctx)?;
    crate::carrier::debug_event(111, ctx, 0, 0);

    let mut inner = ctx.inner.lock();
    crate::carrier::debug_event(112, ctx, inner.rx_app_data.len(), inner.rx_message_ready as usize);

    if inner.rx_message_ready && !inner.rx_app_data.is_empty() {
        let count = inner.rx_app_data.read_into(output);

        if inner.rx_app_data.retained_bytes() <= RX_APP_BUDGET / 2 { inner.rx_paused = false; }
        if inner.rx_app_data.is_empty() {
            inner.rx_message_ready = false;
        }

        return Ok(count);
    }

    if inner.peer_eof {
        return Ok(0);
    }

    Err(StcpError::Again)
}

fn fill_application_buffer(ctx: &StcpContext) -> Result<(), StcpError> {
    {
        let inner = ctx.inner.lock();
        if inner.state != SocketState::Ready && inner.state != SocketState::Closed {
            return Err(StcpError::InvalidState);
        }
        if inner.peer_eof {
            return Ok(());
        }
    }

    let Some(guard) = try_parser_guard(ctx) else {
        ctx.parser_pending.store(true, Ordering::Release);
        crate::carrier::debug_event(209, ctx, 2, 0);
        return Ok(());
    };
    let result = finish_rx_result(ctx, fill_application_buffer_locked(ctx));
    drop(guard);
    if result.is_ok() { drain_deferred_parser(ctx); }
    result
}

fn fill_application_buffer_locked(ctx: &StcpContext) -> Result<(), StcpError> {

    let (shared, side) = connection_for_data(ctx)?;
    let queue = incoming_queue(&shared, side);
    let mut became_readable = false;
    let mut peer_eof = false;

    crate::carrier::debug_event(120, ctx, 0, 0);

    /*
     * Process frames directly instead of collecting them into temporary
     * Vec batches. The old path unconditionally reserved space for eight
     * BufferedFrame values before it even knew the packet type. Under
     * Zephyr heap pressure that meant a zero-payload 40-byte Close/Ack/Pong
     * frame could fail with -ENOMEM.
     *
     * Direct processing also releases each extracted frame before parsing
     * the next one, sharply reducing peak heap use during sustained TCP RX.
     */
    const MAX_RX_FRAMES_PER_PASS: usize = 16;
    let mut extracted = 0usize;

    while extracted < MAX_RX_FRAMES_PER_PASS {
        let Some(frame) = extract_next_wire_frame(ctx, queue)? else {
            break;
        };

        extracted += 1;
        let header = frame.header;
        crate::carrier::debug_event(
            210,
            ctx,
            header.packet_type as usize,
            frame.payload.len(),
        );

        if crate::control::is_control(header.packet_type) &&
           !authenticate_control(ctx, &header, &frame.payload) {
            // Invalid, plaintext, stale and replayed controls have no effects.
            continue;
        }

        match header.packet_type {
            PacketType::DataChunk | PacketType::DataChunkEnd => {
                // Authenticate before ACKs, duplicate/reorder accounting or retention.
                let Some(buffered) = authenticate_data_frame(ctx, frame) else {
                    // Unauthenticated DATA has no reliability or queue effects.
                    continue;
                };

                let expected = current_expected_sequence(ctx);

                if buffered.header.sequence < expected {
                    {
                        let mut inner = ctx.inner.lock();

                        if (inner.state != SocketState::Ready &&
                            inner.state != SocketState::Closed) ||
                           inner.peer_eof ||
                           !inner.crypto.ready() ||
                           buffered.header.connection_id != inner.connection_id {
                            continue;
                        }

                        inner.stats.duplicate_frames =
                            inner.stats.duplicate_frames.saturating_add(1);
                    }
                    queue_ack(ctx, buffered.header.sequence, true)?;
                    continue;
                }

                if buffered.header.sequence > expected {
                    buffer_out_of_order_frame(ctx, buffered)?;
                    continue;
                }

                became_readable |= process_in_order_frame(ctx, buffered)?;

                while let Some(buffered) = take_next_buffered_frame(ctx) {
                    became_readable |= process_in_order_frame(ctx, buffered)?;
                }
            }

            PacketType::Ack => {
                update_acknowledgment(ctx, header.acknowledgment)?;
            }
            PacketType::Ping => {
                queue_pong(ctx, header.sequence)?;
            }
            PacketType::Pong => {}
            PacketType::Reset => {
                return protocol_error(ctx);
            }
            PacketType::Close => {
                peer_eof = true;
                break;
            }

            PacketType::PublicKey | PacketType::HandshakeDone => {
                // Handshake retransmissions cannot mutate an established session.
                continue;
            }
        }
    }

    RX_PARSER_FRAMES.fetch_add(extracted as u64, Ordering::Relaxed);
    if extracted == 0 {
        RX_PARSER_EMPTY.fetch_add(1, Ordering::Relaxed);
    }
    if extracted == MAX_RX_FRAMES_PER_PASS {
        RX_PARSER_LIMIT_HITS.fetch_add(1, Ordering::Relaxed);
    }

    let mut should_wake = became_readable;

    if peer_eof {
        let mut inner = ctx.inner.lock();

        if peer_eof && !inner.peer_eof {
            inner.peer_eof = true;
            should_wake = true;
        }
    }

    if should_wake {
        let owner = ctx.inner.lock().owner;
        wake_recv(owner);
    }

    crate::carrier::debug_event(299, ctx, extracted, 0);
    Ok(())
}

/// Only authenticated DATA can reach reliability state or the reorder queue.
/// Decrypt once in the owned wire allocation; retain the nonce prefix as an offset.
fn authenticate_data_frame(ctx: &StcpContext, mut frame: WireFrame) -> Option<BufferedFrame> {
    if frame.payload.len() < NONCE_LEN + AES_GCM_TAG_LEN ||
       frame.header.flags & !FLAG_COMPRESSED != 0 {
        return None;
    }
    let crypto = {
        let inner = ctx.inner.lock();
        if (inner.state != SocketState::Ready &&
            inner.state != SocketState::Closed) ||
           inner.peer_eof ||
           !inner.crypto.ready() ||
           frame.header.connection_id != inner.connection_id {
            return None;
        }
        inner.crypto.data_snapshot().ok()?
    };
    let nonce = u64::from_be_bytes(frame.payload[..NONCE_LEN].try_into().ok()?);
    let plaintext_len = crypto.decrypt_in_place(
        nonce, &frame.header.encode(), &mut frame.payload[NONCE_LEN..],
    ).ok()?;
    // Release the operation's prepared-key reference outside
    // the session lock, then revalidate the receive lifecycle.
    drop(crypto);
    {
        let inner = ctx.inner.lock();
        if (inner.state != SocketState::Ready &&
            inner.state != SocketState::Closed) ||
           inner.peer_eof ||
           !inner.crypto.ready() ||
           frame.header.connection_id != inner.connection_id {
            return None;
        }
    }

    frame.payload.truncate(NONCE_LEN + plaintext_len);
    Some(BufferedFrame { header: frame.header, nonce, payload: frame.payload })
}

fn buffer_out_of_order_frame(
    ctx: &StcpContext,
    frame: BufferedFrame,
) -> Result<(), StcpError> {
    let mut inner = ctx.inner.lock();

    if (inner.state != SocketState::Ready &&
        inner.state != SocketState::Closed) ||
       inner.peer_eof ||
       !inner.crypto.ready() ||
       frame.header.connection_id != inner.connection_id {
        return Ok(());
    }

    inner.stats.reordered_frames =
        inner.stats.reordered_frames.saturating_add(1);

    if inner
        .out_of_order_frames
        .iter()
        .any(|buffered| {
            buffered.header.sequence == frame.header.sequence
        })
    {
        return Ok(());
    }

    /*
     * Never retain more frames than the receive side can reasonably
     * accept from the current send window.
     */
    let retained = inner.out_of_order_frames.iter().fold(0usize, |n, f| n.saturating_add(f.payload.capacity()));
    if frame.payload.capacity() > RX_REORDER_BUDGET.saturating_sub(retained) {
        return Err(StcpError::Kernel(-105));
    }
    if inner.out_of_order_frames.len() >= udp_send_window() {
        drop(inner);
        return protocol_error(ctx);
    }

    if inner.out_of_order_frames.try_reserve(1).is_err() {
        /* NOMEM-9003: out-of-order frame metadata/storage allocation.
         * arg0=current buffered count, arg1=frame sequence low bits. */
        crate::carrier::debug_event(
            9003,
            ctx,
            inner.out_of_order_frames.len(),
            frame.header.sequence as usize,
        );
        return Err(StcpError::NoMem);
    }

    inner.out_of_order_frames.push(frame);
    Ok(())
}

fn take_next_buffered_frame(
    ctx: &StcpContext,
) -> Option<BufferedFrame> {
    let mut inner = ctx.inner.lock();

    if (inner.state != SocketState::Ready &&
        inner.state != SocketState::Closed) ||
       inner.peer_eof ||
       !inner.crypto.ready() {
        return None;
    }

    let expected = inner.expected_rx_sequence;

    let position = inner
        .out_of_order_frames
        .iter()
        .position(|frame| {
            frame.header.sequence == expected
        })?;

    Some(inner.out_of_order_frames.swap_remove(position))
}

fn process_in_order_frame(ctx: &StcpContext, frame: BufferedFrame) -> Result<bool, StcpError> {
    match process_in_order_frame_impl(ctx, frame) {
        // This frame was already detached. Never advertise it as unconsumed
        // carrier input: failure here is terminal rather than a replay request.
        Err(StcpError::NoMem) => { fail_rx_budget(ctx); Err(StcpError::Kernel(-105)) },
        result => result,
    }
}

fn process_in_order_frame_impl(
    ctx: &StcpContext,
    frame: BufferedFrame,
) -> Result<bool, StcpError> {
    let packet_type = frame.header.packet_type;
    let sequence = frame.header.sequence;

    // Parser serialization gives a single RX committer. BufferedFrame owns
    // plaintext authenticated by authenticate_data_frame, including after reorder.
    {
        let inner = ctx.inner.lock();

        if (inner.state != SocketState::Ready &&
            inner.state != SocketState::Closed) ||
           inner.peer_eof ||
           !inner.crypto.ready() ||
           frame.header.connection_id != inner.connection_id {
            return Ok(false);
        }

        if frame.header.sequence != inner.expected_rx_sequence ||
           frame.nonce != inner.expected_rx_nonce {
            return Err(StcpError::Protocol);
        }
    }
    let plaintext_len = frame.payload.len() - NONCE_LEN;
    let compressed = frame.header.flags & FLAG_COMPRESSED != 0;

    if !compressed && plaintext_len > frame_payload_len(ctx).min(RX_FRAME_DATA_LIMIT) {
        return Err(StcpError::Kernel(-105));
    }

    let decompressed = if compressed {
        let plaintext = &frame.payload[NONCE_LEN..];
        let wire_len = plaintext.len();
        let (original_len, prefix_len) = match compression::decode_uvarint(plaintext) {
            Ok(value) => value,
            Err(error) => {
                ctx.inner.lock().compression_stats.rx_errors += 1;
                return Err(error);
            }
        };
        if original_len > frame_payload_len(ctx).min(RX_FRAME_DATA_LIMIT) { return Err(StcpError::Kernel(-105)); }
        if prefix_len >= plaintext.len() {
            ctx.inner.lock().compression_stats.rx_errors += 1;
            return Err(StcpError::Protocol);
        }
        match compression::decompress_block(&plaintext[prefix_len..], original_len) {
            Ok(data) => {
                let mut stats = ctx.inner.lock();
                stats.compression_stats.rx_compressed_frames += 1;
                stats.compression_stats.rx_wire_bytes += wire_len as u64;
                stats.compression_stats.rx_output_bytes += original_len as u64;
                Some(data)
            }
            Err(error) => {
                ctx.inner.lock().compression_stats.rx_errors += 1;
                return Err(error);
            }
        }
    } else {
        None
    };

    let became_readable = {
        let mut inner = ctx.inner.lock();

        if (inner.state != SocketState::Ready &&
            inner.state != SocketState::Closed) ||
           inner.peer_eof ||
           !inner.crypto.ready() ||
           frame.header.connection_id != inner.connection_id {
            return Ok(false);
        }

        if frame.header.sequence != inner.expected_rx_sequence ||
           frame.nonce != inner.expected_rx_nonce
        {
            drop(inner);
            return protocol_error(ctx);
        }

        let publish_capacity = decompressed.as_ref().map(|v| v.capacity()).unwrap_or(frame.payload.capacity());
        if ctx.transport == crate::state::Transport::Udp && inner.rx_message_ready &&
           publish_capacity > inner.rx_app_data.owned_capacity_room(RX_APP_BUDGET, RX_CHUNK_LIMIT) {
            return Err(StcpError::Again);
        }
        let next_rx_nonce = inner.expected_rx_nonce.checked_add(1).ok_or(StcpError::Crypto)?;
        let next_rx_sequence = inner.expected_rx_sequence.checked_add(1).ok_or(StcpError::Protocol)?;
        let was_readable = inner.rx_message_ready;
        let publish_result = if let Some(data) = decompressed {
            inner.rx_app_data.push_vec_from_bounded(data, 0, RX_APP_BUDGET, RX_CHUNK_LIMIT)
        } else {
            inner.rx_app_data.push_vec_from_bounded(frame.payload, NONCE_LEN, RX_APP_BUDGET, RX_CHUNK_LIMIT)
        };
        if let Err(error) = publish_result {
            if matches!(error, StcpError::NoMem) {
                /* NOMEM-9004: decrypted plaintext could not be published
                 * to the application ByteQueue. arg0=sequence, arg1=current
                 * application queue length. */
                crate::carrier::debug_event(
                    9004,
                    ctx,
                    sequence as usize,
                    inner.rx_app_data.len(),
                );
            }
            return Err(error);
        }

        inner.expected_rx_nonce = next_rx_nonce;
        inner.expected_rx_sequence = next_rx_sequence;
        inner.last_rx_sequence = Some(sequence);

        /*
         * SOCK_STREAM is a byte stream: expose decrypted bytes as soon as
         * each STCP frame is complete.  Waiting for DataChunkEnd caused a
         * 1 MiB userspace send() to be buffered entirely inside the embedded
         * receiver before recv() could drain it, which exhausted the Zephyr
         * heap and surfaced as carrier_receive() == -ENOMEM.
         *
         * UDP is the datagram/message transport and must preserve
         * its message boundary semantics.
         */
        if ctx.transport == crate::state::Transport::Udp {
            if packet_type == PacketType::DataChunkEnd {
                inner.rx_message_ready = true;
            }
        } else {
            inner.rx_message_ready = !inner.rx_app_data.is_empty();
        }

        !was_readable && inner.rx_message_ready
    };

    queue_ack(
        ctx,
        sequence,
        packet_type == PacketType::DataChunkEnd,
    )?;

    Ok(became_readable)
}

fn authenticated_control_frame(
    ctx: &StcpContext,
    packet_type: PacketType,
    sequence: u64,
    acknowledgment: u64,
) -> Result<Vec<u8>, StcpError> {
    let mut inner = ctx.inner.lock();
    let nonce = inner.tx_control_nonce;
    // Reserve the nonce before encryption; never reuse it after an error.
    inner.tx_control_nonce = nonce.checked_add(1).ok_or(StcpError::Crypto)?;
    crate::control::encode(&inner.crypto, packet_type, sequence, acknowledgment,
                           inner.connection_id, nonce)
}

fn authenticate_control(ctx: &StcpContext, header: &Header, payload: &[u8]) -> bool {
    let mut inner = ctx.inner.lock();
    let Some(nonce) = crate::control::verify(&inner.crypto, header, payload, inner.connection_id) else {
        return false;
    };
    // Verify and publish replay state under the same lock.
    inner.control_replay.accept(nonce)
}

fn current_expected_sequence(ctx: &StcpContext) -> u64 {
    ctx.inner.lock().expected_rx_sequence
}

fn update_acknowledgment(
    ctx: &StcpContext,
    acknowledgment: u64,
) -> Result<(), StcpError> {
    let mut inner = ctx.inner.lock();
    let pending_before = inner.pending_frames.len();

    if acknowledgment >= inner.tx_sequence && inner.tx_sequence != 0 {
        drop(inner);
        return protocol_error(ctx);
    }

    diag_inc(&ACK_RX_COUNT);
    if inner.highest_acked_sequence
        .map(|previous| acknowledgment > previous)
        .unwrap_or(true)
    {
        inner.highest_acked_sequence = Some(acknowledgment);
    }

    while inner.pending_frames
        .front()
        .map(|frame| frame.sequence <= acknowledgment)
        .unwrap_or(false)
    {
        if let Some(frame) = inner.pending_frames.pop_front() {
            /*
             * Karn's algorithm: never derive an RTT sample from a frame
             * that has been retransmitted because the ACK is ambiguous.
             */
            if !frame.retransmitted {
                diag_sample(&ACK_RTT_SAMPLES, &ACK_RTT_SUM_NS, &ACK_RTT_MAX_NS,
                    diag_now_ns().saturating_sub(frame.diag_sent_ns));
                let sample_ms = crate::rx_policy::now_ms()
                    .saturating_sub(frame.last_sent_ms)
                    .clamp(1, u32::MAX as u64) as u32;
                update_rtt_estimator(&mut inner, sample_ms);
            }

            inner.stats.acknowledged_frames =
                inner.stats.acknowledged_frames.saturating_add(1);
        }
    }

    // ACK_SEND_WAKE_FIX: publish available capacity before waking send().
    let released = inner.pending_frames.len() < pending_before;
    let owner = inner.owner;
    if released && owner != 0 {
        diag_inc(&TX_WAKEUP_COUNT);
        if inner.diag_window_blocked && inner.diag_ack_release_ns.is_none() {
            inner.diag_ack_release_ns = Some(diag_now_ns());
        }
    }
    drop(inner);
    if released {
        wake_recv(owner);
    }
    Ok(())
}

fn queue_ack(
    ctx: &StcpContext,
    sequence: u64,
    force: bool,
) -> Result<(), StcpError> {
    let carrier_ptr = ctx.inner.lock().carrier;
    if !crate::carrier::reliability_required(carrier_ptr) {
        return Ok(());
    }

    let mut sequence = sequence;
    let should_send = {
        let mut inner = ctx.inner.lock();

        if (inner.state != SocketState::Ready &&
            inner.state != SocketState::Closed) ||
           !inner.crypto.ready() {
            return Ok(());
        }

        // DUPLICATE_ACK_RECOVERY_FIX: retransmit the latest cumulative ACK.
        if let Some(acknowledged) = inner.last_ack_sent {
            if acknowledged >= sequence {
                if !force { return Ok(()); }
                sequence = acknowledged;
            }
        }

        inner.rx_frames_since_ack =
            inner.rx_frames_since_ack.saturating_add(1);

        if force || inner.rx_frames_since_ack >= STCP_ACK_EVERY_FRAMES {
            inner.rx_frames_since_ack = 0;
            inner.last_ack_sent = Some(sequence);
            true
        } else {
            false
        }
    };

    if !should_send {
        return Ok(());
    }

    /* ACK is cumulative: one control frame releases every pending frame up
     * to `sequence`.  This cuts ACK traffic by roughly 8x for fragmented
     * UDP application messages while DataChunkEnd still flushes promptly. */
    let (shared, side) = connection_for_data(ctx)?;
    let frame = authenticated_control_frame(ctx, PacketType::Ack, 0, sequence)?;
    send_frame(ctx, &shared, side, &frame, 0)?;
    diag_inc(&ACK_TX_COUNT);
    Ok(())
}

fn queue_pong(
    ctx: &StcpContext,
    ping_sequence: u64,
) -> Result<(), StcpError> {
    let (shared, side) = connection_for_data(ctx)?;
    let frame = authenticated_control_frame(ctx, PacketType::Pong, ping_sequence, 0)?;
    send_frame(ctx, &shared, side, &frame, 0)?;
    Ok(())
}

fn process_control_frames(ctx: &StcpContext) -> Result<(), StcpError> {
    crate::carrier::debug_event(140, ctx, 0, 0);
    let result = fill_application_buffer(ctx);
    if matches!(result, Err(StcpError::NoMem)) {
        /* NOMEM-9091: fill_application_buffer propagated -ENOMEM after
         * the more specific instrumentation above had a chance to fire. */
        crate::carrier::debug_event(9091, ctx, 0, 0);
    }
    crate::carrier::debug_event(143, ctx, result.is_ok() as usize, 0);
    result
}

pub fn tick(ctx: &StcpContext) -> Result<bool, StcpError> {
    check_rx_deadline(ctx)?;
    debug_event(335, ctx, 0, 0);
    {
        let inner = ctx.inner.lock();

        if inner.state == SocketState::Closed ||
           inner.state == SocketState::Error
        {
            return Ok(false);
        }

        if inner.state != SocketState::Ready {
            return Ok(true);
        }
    }

    let carrier_ptr = {
        let inner = ctx.inner.lock();
        inner.carrier
    };

    if !crate::carrier::reliability_required(carrier_ptr) {
        /* TCP carrier RX already parses and publishes complete frames from
         * queue_to_context(). Avoid a redundant timer-driven parser pass. */
        return Ok(true);
    }

    process_control_frames(ctx)?;

    let (shared, side) = connection_for_data(ctx)?;
    // Bounded batch: collecting retransmissions must never allocate under the lock.
    let mut retransmit: [Option<crate::state::SharedFrame>; STCP_MAX_RETRANSMIT_PER_TICK] =
        core::array::from_fn(|_| None);
    let mut retransmit_len = 0usize;

    {
        let mut inner = ctx.inner.lock();
        let mut retransmitted_count = 0u64;
        let mut timed_out = false;
        let mut timed_out_sequence = 0u64;
        let mut timed_out_retries = 0u8;

        let now_ms = crate::rx_policy::now_ms();

        let pacing_ms = u64::from(unsafe { stcp_get_retransmit_pacing_ms() });
        let paced = pacing_ms != 0 && inner.last_retransmit_batch_ms
            .map(|last| now_ms.saturating_sub(last) < pacing_ms).unwrap_or(false);
        let batch_limit = if pacing_ms != 0 { 1 } else {
            (unsafe { stcp_get_retransmit_batch_limit() } as usize)
                .clamp(1, STCP_MAX_RETRANSMIT_PER_TICK)
        };

        for pending in &mut inner.pending_frames {
            let elapsed_ms = now_ms.saturating_sub(pending.last_sent_ms);

            if elapsed_ms < u64::from(pending.rto_ms) {
                continue;
            }

            if pending.retries >= max_retries() {
                timed_out_sequence = pending.sequence;
                timed_out_retries = pending.retries;
                timed_out = true;
                break;
            }

            /* Never retransmit the entire window in one timer callback. A
             * delayed cumulative ACK previously made hundreds of frames fire
             * together, congesting loopback UDP and delaying the ACK further. */
            if paced || retransmit_len >= batch_limit {
                continue;
            }

            diag_inc(&RETX_TIMEOUT_COUNT);
            pending.last_sent_ms = now_ms;
            pending.retries = pending.retries.saturating_add(1);
            pending.retransmitted = true;

            /*
             * Exponential backoff is per frame. Clamp at the global
             * maximum RTO so a dead peer eventually fails predictably.
             */
            pending.rto_ms = pending.rto_ms
                .saturating_mul(2)
                .min(max_rto_ms())
                .max(1);

            retransmitted_count = retransmitted_count.saturating_add(1);
            retransmit[retransmit_len] = Some(pending.bytes.clone());
            retransmit_len += 1;
        }

        if retransmit_len != 0 {
            inner.last_retransmit_batch_ms = Some(now_ms);
        }

        inner.stats.retransmitted_frames = inner
            .stats
            .retransmitted_frames
            .saturating_add(retransmitted_count);

        if timed_out {
            inner.stats.timeout_failures =
                inner.stats.timeout_failures.saturating_add(1);
            drop(inner);
            // Retries are exhausted: make the terminal timeout visible to
            // recv/poll and wake existing waiters, without allocating.
            crate::carrier::debug_event(9111, ctx, timed_out_sequence as usize, timed_out_retries as usize);
            fail_rx_error(ctx, -110);
            return Err(StcpError::Kernel(-110));
        }
    }

    for frame in retransmit.into_iter().flatten() {
        send_frame(ctx, &shared, side, &frame, 0)?;
        diag_inc(&RETX_FRAMES);
    }

    Ok(true)
}

pub fn compression_snapshot(
    ctx: &StcpContext,
) -> crate::state::CompressionStats {
    ctx.inner.lock().compression_stats
}

pub fn reliability_snapshot(
    ctx: &StcpContext,
) -> (u32, u32, u32, crate::state::ReliabilityStats) {
    let inner = ctx.inner.lock();
    (
        inner.srtt_ms.unwrap_or(0),
        inner.rttvar_ms,
        inner.rto_ms,
        inner.stats,
    )
}

fn clear_partial_frame(ctx: &StcpContext) {
    ctx.inner.lock().rx_partial.clear();
}

fn observe_partial_frame(ctx: &StcpContext, bytes: usize) {
    let mut inner = ctx.inner.lock();
    if inner.rx_paused { inner.rx_partial.clear(); }
    else { inner.rx_partial.observe(crate::rx_policy::now_ms(), bytes); }
}

pub(crate) fn note_rx_allocation_stall(ctx: &StcpContext) {
    let mut inner = ctx.inner.lock();
    if !inner.rx_paused { inner.rx_partial.allocation_stall(crate::rx_policy::now_ms()); }
}

fn check_rx_deadline(ctx: &StcpContext) -> Result<(), StcpError> {
    let expired = {
        let mut inner = ctx.inner.lock();
        if inner.rx_paused || !inner.rx_partial.active() { return Ok(()); }
        let now = crate::rx_policy::now_ms();
        // Observe queued bytes before testing the deadline. The existing
        // inner -> wire lock order is also used by carrier CID adoption.
        let bytes = inner.connection.as_ref().map(|e|
            incoming_queue(&e.shared, e.side).lock().len()).unwrap_or(0);
        inner.rx_partial.refresh(now, bytes);
        inner.rx_partial.expired(now, ctx.transport == crate::state::Transport::Tcp)
    };
    if let Some((reason, age_ms)) = expired {
        crate::carrier::debug_event(9112, ctx, reason, age_ms);
        fail_rx_error(ctx, -110);
        return Err(StcpError::Kernel(-110));
    }
    Ok(())
}

fn pause_for_tcp_frame(ctx: &StcpContext, header: &Header) -> bool {
    if ctx.transport != crate::state::Transport::Tcp || !matches!(header.packet_type, PacketType::DataChunk | PacketType::DataChunkEnd) { return false; }
    let mut inner = ctx.inner.lock();
    let retained = inner.rx_app_data.retained_bytes();
    if inner.rx_paused && retained > RX_APP_BUDGET / 2 { return true; }
    inner.rx_paused = false;
    let needed = if header.flags & FLAG_COMPRESSED != 0 {
        frame_payload_len(ctx).min(RX_FRAME_DATA_LIMIT)
    } else { header.payload_len };
    if inner.rx_message_ready && retained != 0 && needed > inner.rx_app_data.owned_capacity_room(RX_APP_BUDGET, RX_CHUNK_LIMIT) {
        inner.rx_paused = true; inner.rx_partial.clear(); return true;
    }
    false
}

/// Called before C consumes stream bytes. Zero pauses reads; negative is terminal.
pub(crate) fn rx_allowance(ctx: &StcpContext, maximum: usize) -> Result<usize, StcpError> {
    check_rx_deadline(ctx)?;
    // Also retry a retained complete frame after a reader freed capacity.
    match progress_receive(ctx) {
        Ok(_) | Err(StcpError::Again) => {},
        Err(StcpError::NoMem) => note_rx_allocation_stall(ctx),
        Err(error) => return Err(error),
    }
    let mut inner = ctx.inner.lock();
    if inner.state == SocketState::Error || inner.state == SocketState::Closed { return Err(if inner.rx_terminal_errno != 0 { StcpError::Kernel(inner.rx_terminal_errno) } else { StcpError::Closed }); }
    if ctx.transport != crate::state::Transport::Tcp { return Ok(maximum); }
    let used = inner.rx_app_data.retained_bytes();
    if inner.rx_paused && used > RX_APP_BUDGET / 2 { return Ok(0); }
    inner.rx_paused = false;
    let high = RX_APP_BUDGET.saturating_sub(frame_payload_len(ctx).min(RX_FRAME_DATA_LIMIT) + 64);
    if inner.rx_message_ready && (used > high || inner.rx_app_data.owned_capacity_room(RX_APP_BUDGET, RX_CHUNK_LIMIT) == 0) {
        inner.rx_paused = true; inner.rx_partial.clear(); return Ok(0);
    }
    let endpoint = inner.connection.as_ref().map(|e| (e.shared.clone(), e.side));
    drop(inner);
    let Some((shared, side)) = endpoint else { return Ok(maximum); };
    let room = incoming_queue(&shared,side).lock().bounded_append_room(RX_WIRE_BUDGET, RX_CHUNK_LIMIT);
    Ok(maximum.min(room))
}

pub(crate) fn fail_rx_budget(ctx: &StcpContext) { fail_rx_error(ctx, -105); }

fn fail_rx_error(ctx: &StcpContext, error: i32) {
    let mut first_error = false;
    let (owner, endpoint, detached_keys) = {
        let mut inner = ctx.inner.lock();
        inner.handshake_fail();
        let detached_keys = inner.crypto.detach_prepared();
        // Stop using this connection's secrets immediately. Any detached
        // crypto snapshots remain a separate ownership concern for audit.
        inner.crypto.invalidate();
        inner.pending_frames.clear();
        inner.diag_window_blocked = false;
        inner.diag_ack_release_ns = None;
        inner.out_of_order_frames.clear();
        if inner.rx_terminal_errno == 0 { inner.rx_terminal_errno = error; first_error = true; }
        inner.rx_paused = false;
        inner.rx_partial.clear();
        inner.rx_app_data.clear();
        inner.rx_message_ready = false;
        // Make the existing wait predicate observe this terminal state.
        inner.peer_eof = true;
        inner.out_of_order_frames.clear();
        (inner.owner, inner.connection.as_ref().map(|e| (e.shared.clone(), e.side)), detached_keys)
    };
    // Last Arc drop may free C memory: do it outside the socket spinlock.
    drop(detached_keys);
    if let Some((shared, side)) = endpoint {
        incoming_queue(&shared, side).lock().clear();
    }
    if first_error { crate::carrier::debug_event(9110, ctx, error as usize, 0); }
    ctx.parser_pending.store(false, Ordering::Release);
    wake_recv(owner);
}

fn finish_rx_result<T>(ctx: &StcpContext, result: Result<T, StcpError>) -> Result<T, StcpError> {
    if matches!(result, Err(StcpError::Kernel(-105))) { fail_rx_budget(ctx); }
    result
}

// A malformed handshake or failed key derivation is terminal. Transient
// transport conditions (EAGAIN/ENOMEM) are not protocol violations.
// Publish the terminal state while parser ownership is still held.
fn finish_handshake_result<T>(ctx: &StcpContext, result: Result<T, StcpError>) -> Result<T, StcpError> {
    match result {
        Err(StcpError::Protocol) | Err(StcpError::Crypto) => {
            let error = result.as_ref().err().copied().unwrap();
            let _ = error;
            fail_rx_error(ctx, StcpError::Protocol.errno());
        }
        _ => {}
    }
    finish_rx_result(ctx, result)
}

fn protocol_error<T>(ctx: &StcpContext) -> Result<T, StcpError> {
    // Publish the errno and readiness before waking blocked receivers.
    // State::Error alone does not satisfy the C recv wait predicate.
    crate::carrier::debug_event(9102, ctx, 0, 0);
    fail_rx_error(ctx, StcpError::Protocol.errno());
    Err(StcpError::Protocol)
}

fn peek_header(
    wire: &ByteQueue,
) -> Result<Header, StcpError> {
    let mut header_bytes = [0u8; STCP_HEADER_LEN];

    if wire.peek_prefix(&mut header_bytes) != STCP_HEADER_LEN {
        return Err(StcpError::Again);
    }

    Header::decode(&header_bytes)
}

fn remove_header(wire: &mut ByteQueue) -> Result<(), StcpError> {
    /*
     * This must never live inside debug_assert!: debug assertions are
     * compiled out in release builds, which previously left zero-length
     * control frames at the queue head forever.
     */
    if wire.discard(STCP_HEADER_LEN) != STCP_HEADER_LEN {
        return Err(StcpError::Protocol);
    }
    Ok(())
}

fn connection_for_handshake(
    ctx: &StcpContext,
) -> Result<(crate::state::SharedConnection, Side), StcpError> {
    let inner = ctx.inner.lock();

    if inner.state != SocketState::Handshake &&
       inner.state != SocketState::Ready
    {
        return Err(StcpError::InvalidState);
    }

    let endpoint = inner
        .connection
        .as_ref()
        .ok_or(StcpError::InvalidState)?;

    Ok((endpoint.shared.clone(), endpoint.side))
}

fn ready_connection(
    ctx: &StcpContext,
) -> Result<(crate::state::SharedConnection, Side), StcpError> {
    let inner = ctx.inner.lock();

    if inner.state != SocketState::Ready {
        return Err(StcpError::InvalidState);
    }

    let endpoint = inner
        .connection
        .as_ref()
        .ok_or(StcpError::InvalidState)?;

    Ok((endpoint.shared.clone(), endpoint.side))
}

fn connection_for_data(
    ctx: &StcpContext,
) -> Result<(crate::state::SharedConnection, Side), StcpError> {
    let inner = ctx.inner.lock();

    if inner.state != SocketState::Ready &&
       inner.state != SocketState::Closed
    {
        return Err(StcpError::InvalidState);
    }

    let endpoint = inner
        .connection
        .as_ref()
        .ok_or(StcpError::InvalidState)?;

    Ok((endpoint.shared.clone(), endpoint.side))
}

pub fn has_accept(ctx: &StcpContext) -> bool {
    let inner = ctx.inner.lock();
    !inner.accept_queue.is_empty()
}

pub fn has_data(ctx: &StcpContext) -> bool {
    /*
     * Keep poll()/wait_event() side-effect free. Carrier RX publishes complete
     * application data before waking recv_wq, so readiness only needs an
     * acquire-style state check here. Parsing inside a wait condition caused
     * lost-wakeup races and repeated parser work under churn.
     */
    let inner = ctx.inner.lock();
    inner.rx_message_ready || inner.peer_eof
}

/*
 * Called by the carrier immediately after appending bytes. It advances the
 * handshake and parses all currently complete frames before the C side wakes
 * recv_wq. This guarantees that a wake corresponds to data/EOF visible to
 * recv(), eliminating the producer-before-publication race.
 */
/* A missed parser acquisition must not discard an RX notification.  The
 * active parser drains the pending bit before releasing ownership, and a
 * final post-release check closes the release/notification race. */
fn drain_deferred_parser(ctx: &StcpContext) {
    if ctx.parser_pending.load(Ordering::Acquire) {
        let _ = progress_receive(ctx);
    }
}

pub(crate) fn progress_receive(ctx: &StcpContext) -> Result<bool, StcpError> {
    loop {
        ctx.parser_pending.store(true, Ordering::Release);
        let Some(guard) = try_parser_guard(ctx) else {
            return Ok({
                let inner = ctx.inner.lock();
                inner.rx_message_ready || inner.peer_eof
            });
        };

        let was_ready = is_ready_snapshot(ctx);
        let state_was_handshake = ctx.inner.lock().state == SocketState::Handshake;
        let mut result = Ok(());
        loop {
            ctx.parser_pending.store(false, Ordering::Release);
            let state = ctx.inner.lock().state;
            if state == SocketState::Handshake {
                result = process_handshake_frames_locked(ctx);
            }
            if result.is_ok() {
                let state = ctx.inner.lock().state;
                if state == SocketState::Ready {
                    // Parser ownership is held here. A concurrent carrier append
                    // marks parser_pending; the enclosing loop retries that event.
                    // Keep Handshake/Closed behavior unchanged.
                    let empty_wire = match connection_for_data(ctx) {
                        Ok((shared, side)) => incoming_queue(&shared, side).lock().is_empty(),
                        Err(_) => false, // Preserve original error handling.
                    };
                    if empty_wire {
                        RX_PARSER_EMPTY_FASTPATH.fetch_add(1, Ordering::Relaxed);
                    } else {
                        result = fill_application_buffer_locked(ctx);
                    }
                } else if state == SocketState::Closed {
                    result = fill_application_buffer_locked(ctx);
                }
            }
            if result.is_err() || !ctx.parser_pending.swap(false, Ordering::AcqRel) {
                break;
            }
        }
        if matches!(result, Err(StcpError::Protocol)) {
            let inner = ctx.inner.lock();
            crate::carrier::debug_event(9101, ctx, inner.state as usize, inner.expected_rx_sequence as usize);
        }
        // Publish terminal budget failure while parser ownership still
        // excludes a new committer, then release ownership for handoff.
        let result = if state_was_handshake {
            finish_handshake_result(ctx, result)
        } else {
            finish_rx_result(ctx, result)
        };
        drop(guard);

        /* Publish the state before waking the accept/connect waiter.  This also
         * covers a deferred parse completed by a different caller than RX. */
        if !was_ready && is_ready_snapshot(ctx) {
            wake_recv(ctx.inner.lock().owner);
        }
        // A pending notification cannot turn a failed parse into success, or
        // recursively retry the same failing frame without a new caller.
        result?;
        if ctx.parser_pending.load(Ordering::Acquire) {
            // Close the release/notification race with constant stack usage.
            continue;
        }
        let inner = ctx.inner.lock();
        return Ok(inner.rx_message_ready || inner.peer_eof);
    }
}

pub fn is_connected(ctx: &StcpContext) -> bool {
    let _ = progress_handshake(ctx);
    is_ready(ctx)
}

/* A TCP server can legitimately receive a legacy PublicKey with wire CID 0.
 * Crypto ready is independent of the later peer HandshakeDone/Ready transition.
 * Snapshot only: callers must not advance the parser while waiting for RX.
 */
pub(crate) fn peer_public_key_ready_snapshot(ctx: &StcpContext) -> bool {
    ctx.inner.lock().crypto.ready()
}

pub(crate) fn is_ready_snapshot(ctx: &StcpContext) -> bool {
    ctx.inner.lock().state == SocketState::Ready
}

fn is_ready(ctx: &StcpContext) -> bool {
    is_ready_snapshot(ctx)
}

pub fn shutdown(
    ctx: &StcpContext,
    _how: i32,
) -> Result<(), StcpError> {
    let connection = {
        let mut inner = ctx.inner.lock();

        if inner.state == SocketState::Closed {
            return Ok(());
        }

        // An allocated connection is not necessarily an authenticated session.
        // A terminal peer or incomplete handshake needs local teardown only.
        let notify_peer = inner.state == SocketState::Ready && !inner.peer_eof;
        inner.state = SocketState::Closed;

        inner.connection
            .as_ref()
            .map(|endpoint| {
                (endpoint.shared.clone(), endpoint.side, notify_peer)
            })
    };

    if let Some((shared, side, notify_peer)) = connection {
        let result = if notify_peer {
            let acknowledgment = ctx.inner.lock().last_rx_sequence.unwrap_or(0);
            authenticated_control_frame(ctx, PacketType::Close, 0, acknowledgment)
                .and_then(|close_frame| send_frame(ctx, &shared, side, &close_frame, 0))
        } else {
            Ok(())
        };

        shared.close(side);
        wake_recv(shared.peer_owner(side));
        return result;
    }

    Ok(())
}

fn unregister_listener(ctx: &StcpContext) {
    let ctx_ptr = ptr::from_ref(ctx) as usize;
    let mut listeners = LISTENERS.lock();
    let before = listeners.len();
    crate::carrier::debug_event(232, ctx, before, 0);
    listeners.retain(|entry| entry.ctx != ctx_ptr);
    crate::carrier::debug_event(233, ctx, before, listeners.len());
}

pub fn release(ctx: &StcpContext) {
    debug_event(334, ctx, 0, 0);
    crate::carrier::unregister_context(ctx);
    unregister_listener(ctx);

    /*
     * Final release is local teardown only. It must not call shutdown(),
     * send a Close frame, or touch a carrier that may already be detached.
     */
    let (connection, queued_children) = {
        let mut inner = ctx.inner.lock();

        let connection = inner.connection.take().map(|endpoint| {
            (endpoint.shared, endpoint.side)
        });

        inner.state = SocketState::Closed;
        inner.owner = 0;
        inner.carrier = 0;

        // Teardown must remain allocation-free under memory pressure.
        // Move the existing deque out; drop children after releasing the lock.
        let queued_children = core::mem::take(&mut inner.accept_queue);

        inner.pending_frames.clear();
        inner.diag_window_blocked = false;
        inner.diag_ack_release_ns = None;
        inner.out_of_order_frames.clear();
        inner.rx_app_data.clear();
        inner.rx_message_ready = false;
        inner.peer_eof = true;

        (connection, queued_children)
    };

    for child in queued_children {
        let carrier = {
            let mut child_inner = child.inner.lock();
            let carrier = child_inner.carrier;
            child_inner.carrier = 0;
            child_inner.owner = 0;
            child_inner.state = SocketState::Closed;
            carrier
        };

        if carrier != 0 {
            unsafe {
                stcp_carrier_destroy(
                    carrier as *mut core::ffi::c_void,
                )
            };
        }

        drop(child);
    }

    if let Some((shared, side)) = connection {
        shared.set_owner(side, 0);
        shared.close(side);
        wake_recv(shared.peer_owner(side));
    }
}
