use alloc::boxed::Box;

use core::{
    ffi::{c_int, c_void},
    ptr,
    slice,
};

use crate::{
    error::StcpError,
    state::StcpContext,
    session,
};

const EINVAL: c_int = -22;

#[repr(C)]
pub struct StcpCompressionStats {
    pub tx_attempts: u64,
    pub tx_compressed_frames: u64,
    pub tx_fallback_frames: u64,
    pub tx_input_bytes: u64,
    pub tx_wire_bytes: u64,
    pub tx_errors: u64,
    pub rx_compressed_frames: u64,
    pub rx_wire_bytes: u64,
    pub rx_output_bytes: u64,
    pub rx_errors: u64,
}

#[repr(C)]
pub struct StcpAutoStats {
    pub off: u64,
    pub levels: [u64; 5],
}

#[repr(C)]
pub struct StcpReliabilityStats {
    pub srtt_ms: u32,
    pub rttvar_ms: u32,
    pub rto_ms: u32,
    pub sent_frames: u64,
    pub acknowledged_frames: u64,
    pub retransmitted_frames: u64,
    pub duplicate_frames: u64,
    pub reordered_frames: u64,
    pub timeout_failures: u64,
    pub rtt_samples: u64,
}


#[inline]
fn with_ctx<R>(
    raw: *mut c_void,
    operation: impl FnOnce(&StcpContext) -> R,
) -> Result<R, c_int> {
    let ctx_ptr = raw.cast::<StcpContext>();

    if ctx_ptr.is_null() {
        return Err(EINVAL);
    }

    let ctx = unsafe { &*ctx_ptr };
    Ok(operation(ctx))
}

#[inline]
fn with_ctx_result(
    raw: *mut c_void,
    operation: impl FnOnce(&StcpContext) -> Result<(), StcpError>,
) -> c_int {
    match with_ctx(raw, operation) {
        Ok(Ok(())) => 0,
        Ok(Err(error)) => error.errno(),
        Err(errno) => errno,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_init() -> c_int {
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_exit() {}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_create(
    protocol: u8,
    socket_type: c_int,
    out_ctx: *mut *mut c_void,
) -> c_int {
    if out_ctx.is_null() {
        return EINVAL;
    }

    unsafe {
        ptr::write(out_ctx, ptr::null_mut());
    }

    if protocol != 253 { return EINVAL; }
    let transport = match socket_type {
        1 => crate::state::Transport::Tcp,
        2 => crate::state::Transport::Udp,
        _ => return EINVAL,
    };
    let ctx = match StcpContext::new(transport) {
        Ok(ctx) => ctx,
        Err(error) => return error.errno(),
    };

    let ctx = match crate::state::try_box_context(ctx) {
        Ok(ctx) => ctx,
        Err(error) => return error.errno(),
    };
    let raw = Box::into_raw(ctx).cast();

    unsafe {
        ptr::write(out_ctx, raw);
    }

    0
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_quiesce_rx(raw: *mut c_void) {
    let _ = with_ctx(raw, |ctx| {
        crate::carrier::unregister_context(ctx);
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn stcp_rust_release(
    raw: *mut c_void,
) {
    if raw.is_null() {
        return;
    }

    let ctx = unsafe { &*raw.cast::<StcpContext>() };
    session::release(ctx);

    unsafe {
        drop(Box::from_raw(
            raw.cast::<StcpContext>(),
        ));
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_set_owner(
    raw: *mut c_void,
    owner: *mut c_void,
) {
    let _ = with_ctx(raw, |ctx| {
        session::set_owner(ctx, owner as usize);
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_set_carrier(
    raw: *mut c_void,
    carrier: *mut c_void,
) {
    let _ = with_ctx(raw, |ctx| {
        crate::carrier::set_carrier(
            ctx,
            carrier as usize,
        );
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_get_carrier(
    raw: *mut c_void,
) -> *mut c_void {
    match with_ctx(raw, |ctx| ctx.inner.lock().carrier) {
        Ok(carrier) => carrier as *mut c_void,
        Err(_) => core::ptr::null_mut(),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_bind(
    raw: *mut c_void,
    addr: u32,
    port: u16,
) -> c_int {
    with_ctx_result(raw, |ctx| {
        session::bind(ctx, addr, port)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_listen(
    raw: *mut c_void,
    backlog: c_int,
) -> c_int {
    with_ctx_result(raw, |ctx| {
        session::listen(ctx, backlog)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_connect(
    raw: *mut c_void,
    addr: u32,
    port: u16,
    _flags: c_int,
) -> c_int {
    with_ctx_result(raw, |ctx| {
        session::connect(ctx, addr, port)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_start_handshake(
    raw: *mut c_void,
) -> c_int {
    with_ctx_result(raw, session::start_handshake)
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_accept(
    raw: *mut c_void,
    out_ctx: *mut *mut c_void,
    _flags: c_int,
) -> c_int {
    if out_ctx.is_null() {
        return EINVAL;
    }

    match with_ctx(raw, session::accept) {
        Ok(Ok(child)) => {
            let child_ptr = Box::into_raw(child).cast();

            unsafe {
                ptr::write(out_ctx, child_ptr);
            }

            0
        }
        Ok(Err(error)) => error.errno(),
        Err(errno) => errno,
    }
}


#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_create_external_tcp_child(
    listener_raw: *mut c_void,
    local_addr: u32,
    local_port: u16,
    peer_addr: u32,
    peer_port: u16,
    out_ctx: *mut *mut c_void,
) -> c_int {
    if out_ctx.is_null() {
        return EINVAL;
    }

    match with_ctx(listener_raw, |listener| {
        session::create_external_tcp_child(
            listener,
            local_addr,
            local_port,
            peer_addr,
            peer_port,
        )
    }) {
        Ok(Ok(child)) => {
            unsafe { ptr::write(out_ctx, Box::into_raw(child).cast()); }
            0
        }
        Ok(Err(error)) => error.errno(),
        Err(errno) => errno,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_connection_id(raw: *mut c_void) -> u64 {
    match with_ctx(raw, session::connection_id_value) {
        Ok(id) => id,
        Err(_) => 0,
    }
}


#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_set_compression(
    raw: *mut c_void,
    enabled: c_int,
) -> c_int {
    match with_ctx(raw, |ctx| session::set_compression(ctx, enabled != 0)) {
        Ok(()) => 0,
        Err(errno) => errno,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_set_compression_threshold(
    raw: *mut c_void,
    threshold: u32,
) -> c_int {
    match with_ctx(raw, |ctx| session::set_compression_threshold(ctx, threshold as usize)) {
        Ok(()) => 0,
        Err(errno) => errno,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_set_compression_level(
    raw: *mut c_void,
    level: u32,
) -> c_int {
    match with_ctx(raw, |ctx| session::set_compression_level(ctx, level)) {
        Ok(Ok(())) => 0,
        Ok(Err(error)) => error.errno(),
        Err(errno) => errno,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_send(
    raw: *mut c_void,
    buffer: *const u8,
    len: usize,
    _flags: c_int,
) -> isize {
    if buffer.is_null() && len != 0 {
        return EINVAL as isize;
    }

    let data = if len == 0 {
        &[]
    } else {
        unsafe {
            slice::from_raw_parts(buffer, len)
        }
    };

    match with_ctx(raw, |ctx| session::send(ctx, data)) {
        Ok(Ok(bytes_sent)) => bytes_sent as isize,
        Ok(Err(error)) => error.errno() as isize,
        Err(errno) => errno as isize,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_recv(
    raw: *mut c_void,
    buffer: *mut u8,
    len: usize,
    _flags: c_int,
) -> isize {
    if buffer.is_null() && len != 0 {
        return EINVAL as isize;
    }

    let output = if len == 0 {
        &mut []
    } else {
        unsafe { slice::from_raw_parts_mut(buffer, len) }
    };

    match with_ctx(raw, |ctx| {
        crate::carrier::debug_event(100, ctx, len, 0);
        let result = session::recv(ctx, output);
        let code = match &result {
            Ok(n) => *n,
            Err(e) => (-e.errno()) as usize,
        };
        crate::carrier::debug_event(199, ctx, code, result.is_ok() as usize);
        result
    }) {
        Ok(Ok(bytes_received)) => bytes_received as isize,
        Ok(Err(error)) => error.errno() as isize,
        Err(errno) => errno as isize,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_has_accept(
    raw: *mut c_void,
) -> c_int {
    match with_ctx(raw, session::has_accept) {
        Ok(true) => 1,
        Ok(false) => 0,
        Err(errno) => errno,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_has_data(
    raw: *mut c_void,
) -> c_int {
    match with_ctx(raw, session::has_data) {
        Ok(true) => 1,
        Ok(false) => 0,
        Err(errno) => errno,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_peer_public_key_ready(raw: *mut c_void) -> c_int {
    match with_ctx(raw, session::peer_public_key_ready_snapshot) {
        Ok(true) => 1,
        Ok(false) => 0,
        Err(errno) => errno,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_rx_terminal_error(raw: *mut c_void) -> c_int {
    match with_ctx(raw, |ctx| ctx.inner.lock().rx_terminal_errno) {
        Ok(errno) | Err(errno) => errno,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_is_connected(
    raw: *mut c_void,
) -> c_int {
    match with_ctx(raw, session::is_connected) {
        Ok(true) => 1,
        Ok(false) => 0,
        Err(errno) => errno,
    }
}


#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_can_send(
    raw: *mut c_void,
    len: usize,
) -> c_int {
    match with_ctx(raw, |ctx| session::send_ready(ctx, len)) {
        Ok(Ok(true)) => 1,
        Ok(Ok(false)) => 0,
        Ok(Err(error)) => error.errno(),
        Err(errno) => errno,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_tick(
    raw: *mut c_void,
) -> c_int {
    match with_ctx(raw, session::tick) {
        Ok(Ok(true)) => 1,
        Ok(Ok(false)) => 0,
        Ok(Err(error)) => error.errno(),
        Err(errno) => errno,
    }
}


#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_get_reliability_stats(
    raw: *mut c_void,
    out_stats: *mut StcpReliabilityStats,
) -> c_int {
    if out_stats.is_null() {
        return EINVAL;
    }

    match with_ctx(raw, session::reliability_snapshot) {
        Ok((srtt_ms, rttvar_ms, rto_ms, stats)) => {
            unsafe {
                ptr::write(
                    out_stats,
                    StcpReliabilityStats {
                        srtt_ms,
                        rttvar_ms,
                        rto_ms,
                        sent_frames: stats.sent_frames,
                        acknowledged_frames: stats.acknowledged_frames,
                        retransmitted_frames: stats.retransmitted_frames,
                        duplicate_frames: stats.duplicate_frames,
                        reordered_frames: stats.reordered_frames,
                        timeout_failures: stats.timeout_failures,
                        rtt_samples: stats.rtt_samples,
                    },
                );
            }
            0
        }
        Err(errno) => errno,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_set_auto_samples(raw: *mut c_void, samples: u32) -> c_int {
    with_ctx_result(raw, |ctx| session::set_auto_samples(ctx, samples))
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_get_auto_samples(raw: *mut c_void, out: *mut u32) -> c_int {
    if out.is_null() { return EINVAL; }
    match with_ctx(raw, session::auto_samples_snapshot) {
        Ok(samples) => { unsafe { ptr::write(out, samples); } 0 }
        Err(errno) => errno,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_set_auto_slot_bytes(raw: *mut c_void, bytes: u32) -> c_int {
    with_ctx_result(raw, |ctx| session::set_auto_slot_bytes(ctx, bytes))
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_get_auto_slot_bytes(raw: *mut c_void, out: *mut u32) -> c_int {
    if out.is_null() { return EINVAL; }
    match with_ctx(raw, session::auto_slot_bytes_snapshot) {
        Ok(bytes) => { unsafe { ptr::write(out, bytes); } 0 }
        Err(errno) => errno,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_get_auto_stats(raw: *mut c_void, out: *mut StcpAutoStats) -> c_int {
    if out.is_null() { return EINVAL; }
    match with_ctx(raw, session::auto_snapshot) {
        Ok(stats) => {
            unsafe { ptr::write(out, StcpAutoStats { off: stats.off, levels: stats.levels }); }
            0
        }
        Err(errno) => errno,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_get_compression_stats(
    raw: *mut c_void,
    out_stats: *mut StcpCompressionStats,
) -> c_int {
    if out_stats.is_null() {
        return EINVAL;
    }

    match with_ctx(raw, session::compression_snapshot) {
        Ok(stats) => {
            unsafe {
                ptr::write(
                    out_stats,
                    StcpCompressionStats {
                        tx_attempts: stats.tx_attempts,
                        tx_compressed_frames: stats.tx_compressed_frames,
                        tx_fallback_frames: stats.tx_fallback_frames,
                        tx_input_bytes: stats.tx_input_bytes,
                        tx_wire_bytes: stats.tx_wire_bytes,
                        tx_errors: stats.tx_errors,
                        rx_compressed_frames: stats.rx_compressed_frames,
                        rx_wire_bytes: stats.rx_wire_bytes,
                        rx_output_bytes: stats.rx_output_bytes,
                        rx_errors: stats.rx_errors,
                    },
                );
            }
            0
        }
        Err(errno) => errno,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_shutdown(
    raw: *mut c_void,
    how: c_int,
) -> c_int {
    with_ctx_result(raw, |ctx| session::shutdown(ctx, how))
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_crypto_selftest() -> c_int {
    match crate::crypto::selftest() { Ok(()) => 0, Err(e) => e.errno() }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_wire_header_len() -> usize {
    crate::frame::STCP_HEADER_LEN
}


#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_rx_allowance(raw: *mut c_void, maximum: usize) -> isize {
    match with_ctx(raw, |ctx| session::rx_allowance(ctx, maximum)) {
        Ok(Ok(n)) => n.min(isize::MAX as usize) as isize,
        Ok(Err(error)) => error.errno() as isize,
        Err(error) => error as isize,
    }
}
