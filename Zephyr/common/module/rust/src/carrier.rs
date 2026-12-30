use alloc::{
    boxed::Box,
    collections::VecDeque,
    vec::Vec,
};

use core::ffi::{c_int, c_void};

use crate::{
    byte_queue::{ByteQueue, RX_WIRE_BUDGET, RX_CHUNK_LIMIT},
    error::StcpError,
    frame::{Header, PacketType, STCP_HEADER_LEN},
    spinlock::SpinLock,
    state::{Address, Connection, Side, SocketState, StcpContext},
};

unsafe extern "C" {
    fn stcp_carrier_needs_reliability(carrier: *const c_void) -> bool;
    fn stcp_carrier_create_udp_child(
        listener: *mut c_void,
        child_rust_ctx: *mut c_void,
        peer_addr: u32,
        peer_port: u16,
    ) -> *mut c_void;
    fn stcp_carrier_destroy(carrier: *mut c_void);
    fn stcp_carrier_send(
        carrier: *mut c_void,
        data: *const u8,
        len: usize,
        flags: c_int,
    ) -> isize;
    fn stcp_kernel_wake_accept(owner: *mut c_void);
    fn stcp_kernel_wake_recv(owner: *mut c_void);
    fn stcp_kernel_debug_event(event: u32, ctx: usize, arg0: usize, arg1: usize);
}

#[derive(Clone, Copy)]
struct UdpSessionEntry {
    listener: usize,
    connection_id: u64,
    child: usize,
    peer_addr: u32,
    peer_port: u16,
}

static UDP_SESSIONS: SpinLock<Vec<UdpSessionEntry>> = SpinLock::new(Vec::new());


#[inline(always)]
pub(crate) fn debug_event(event: u32, ctx: &StcpContext, arg0: usize, arg1: usize) {
    unsafe {
        stcp_kernel_debug_event(event, ctx as *const StcpContext as usize, arg0, arg1);
    }
}

pub(crate) fn wake_accept(owner: usize) {
    if owner != 0 {
        unsafe { stcp_kernel_wake_accept(owner as *mut c_void) };
    }
}

pub(crate) fn wake_recv(owner: usize) {
    if owner != 0 {
        unsafe { stcp_kernel_wake_recv(owner as *mut c_void) };
    }
}

pub(crate) fn outgoing_queue(
    shared: &crate::state::SharedConnection,
    side: Side,
) -> &SpinLock<ByteQueue> {
    match side {
        Side::A => &shared.a_to_b,
        Side::B => &shared.b_to_a,
    }
}

pub(crate) fn incoming_queue(
    shared: &crate::state::SharedConnection,
    side: Side,
) -> &SpinLock<ByteQueue> {
    match side {
        Side::A => &shared.b_to_a,
        Side::B => &shared.a_to_b,
    }
}

pub(crate) fn reliability_required(carrier: usize) -> bool {
    if carrier == 0 {
        return true;
    }

    unsafe { stcp_carrier_needs_reliability(carrier as *const c_void) }
}

pub(crate) fn set_carrier(ctx: &StcpContext, carrier: usize) {
    let mut inner = ctx.inner.lock();
    inner.carrier = carrier;
}

pub(crate) fn transmit(
    shared: &crate::state::SharedConnection,
    side: Side,
    carrier: usize,
    bytes: &[u8],
    flags: c_int,
) -> Result<(), StcpError> {
    if carrier == 0 {
        outgoing_queue(shared, side)
            .lock()
            .push_slice_bounded(bytes, RX_WIRE_BUDGET, RX_CHUNK_LIMIT)?;
        wake_recv(shared.peer_owner(side));
        return Ok(());
    }

    // UDP datagrams must remain atomic; TCP streams can return short writes.
    let datagram = reliability_required(carrier);
    let mut offset = 0usize;
    while offset < bytes.len() {
        let remaining = &bytes[offset..];
        let ret = unsafe {
            stcp_carrier_send(
                carrier as *mut c_void,
                remaining.as_ptr(),
                remaining.len(),
                flags,
            )
        };
        if ret < 0 {
            return Err(StcpError::Kernel(ret as i32));
        }
        if ret == 0 || ret as usize > remaining.len() {
            return Err(StcpError::Kernel(-5));
        }
        if datagram && ret as usize != remaining.len() {
            return Err(StcpError::Kernel(-5));
        }
        offset += ret as usize;
    }
    Ok(())
}

/* Error-only snapshots: no allocations; do not log under a queue lock. */
fn rx_nomem_snapshot(ctx: &StcpContext, stage: usize, input: usize) {
    let (tx_count, tx_bytes, app_bytes, reorder_count, reorder_bytes, endpoint) = {
        let inner = ctx.inner.lock();
        (inner.pending_frames.len(),
         inner.pending_frames.iter().map(|f| f.bytes.len()).sum::<usize>(),
         inner.rx_app_data.len(), inner.out_of_order_frames.len(),
         inner.out_of_order_frames.iter().map(|f| f.payload.len()).sum::<usize>(),
         inner.connection.as_ref().map(|e| (e.shared.clone(), e.side)))
    };
    let wire_bytes = endpoint.map(|(shared, side)| incoming_queue(&shared, side).lock().len()).unwrap_or(0);
    debug_event(900, ctx, stage, input);
    debug_event(901, ctx, tx_count, tx_bytes);
    debug_event(902, ctx, wire_bytes, app_bytes);
    debug_event(903, ctx, reorder_count, reorder_bytes);
}

fn queue_to_context(ctx: &StcpContext, bytes: &[u8]) -> c_int {
    let (shared, side, owner) = {
        let inner = ctx.inner.lock();
        if inner.state == SocketState::Error || inner.state == SocketState::Closed { return if inner.rx_terminal_errno != 0 { inner.rx_terminal_errno } else { -107 }; }
        let Some(endpoint) = &inner.connection else {
            return -107;
        };
        (endpoint.shared.clone(), endpoint.side, inner.owner)
    };

    // RX_POOL_ADMISSION_FIX: dropping DATA here leaves sequence/nonce
    // unchanged and sends no ACK. UDP retransmits after recv drains space.
    // Small ACK/handshake/control packets always pass, releasing TX capacity.
    let admission_carrier = { ctx.inner.lock().carrier };
    if reliability_required(admission_carrier)
        && crate::session::is_ready_snapshot(ctx)
        && bytes.len() > 512
        && !crate::allocator::rx_pool_ready()
    { return 0; }
    let queued = { incoming_queue(&shared, side).lock().push_slice_bounded(bytes, RX_WIRE_BUDGET, RX_CHUNK_LIMIT) };
    if let Err(error) = queued {
        if error.errno() == -105 {
            // 950: carrier RX wire-queue admission failed.
            debug_event(950, ctx, bytes.len(), incoming_queue(&shared, side).lock().len());
            crate::session::rx_budget_snapshot(ctx, 1, bytes.len());
            crate::session::fail_rx_budget(ctx);
        }
        if error.errno() == -12 { rx_nomem_snapshot(ctx, 1, bytes.len()); }
        return error.errno();
    }

    /* Snapshot only. Do not call is_connected() here: it advances the
     * handshake and can perform the Ready transition before the baseline is
     * captured, losing the only connect wakeup. */
    let was_connected = crate::session::is_ready_snapshot(ctx);

    match crate::session::progress_receive(ctx) {
        Ok(readable) => {
            let became_connected =
                !was_connected && crate::session::is_ready_snapshot(ctx);

            /*
             * Wake after complete DATA/EOF publication and exactly once when
             * the handshake transitions to Ready. connect() sleeps on the same
             * wait queue, so suppressing the Ready wake leaves it blocked until
             * its timeout even though the Rust session is already connected.
             * Partial TCP frames still do not generate wakeups.
             */
            if readable || became_connected {
                wake_recv(owner);
            }
        }
        Err(StcpError::NoMem) => { crate::session::note_rx_allocation_stall(ctx); wake_recv(owner); return 0; }
        Err(error) => {
            if error.errno() == -105 { crate::session::rx_budget_snapshot(ctx, 2, bytes.len()); }
            if error.errno() == -12 { rx_nomem_snapshot(ctx, 2, bytes.len()); }
            /* Before accept() attaches the UDP child carrier, ENOTCONN is expected. */
            if error.errno() != -107 && error.errno() != -11 {
                return error.errno();
            }
        }
    }

    0
}

fn find_udp_child(
    listener: usize,
    connection_id: u64,
) -> Option<UdpSessionEntry> {
    UDP_SESSIONS
        .lock()
        .iter()
        .find(|entry| {
            entry.listener == listener && entry.connection_id == connection_id
        })
        .copied()
}

// Publish both ownership records under the same locks. Every fallible
// reservation and every listener recheck must finish before either push.
fn publish_udp_child(
    listener: &StcpContext,
    listener_ptr: usize,
    connection_id: u64,
    peer_addr: u32,
    peer_port: u16,
    expected_carrier: usize,
    child: Box<StcpContext>,
) -> Result<(usize, usize), (StcpError, Box<StcpContext>)> {
    let mut inner = listener.inner.lock();
    if inner.state != SocketState::Listening || inner.carrier != expected_carrier {
        return Err((StcpError::Closed, child));
    }
    if inner.accept_queue.len() >= inner.backlog {
        return Err((StcpError::Again, child));
    }
    let mut sessions = UDP_SESSIONS.lock();
    if sessions.iter().any(|entry| {
        entry.listener == listener_ptr && entry.connection_id == connection_id
    }) {
        return Err((StcpError::Again, child));
    }
    if sessions.try_reserve(1).is_err() || inner.accept_queue.try_reserve(1).is_err() {
        return Err((StcpError::NoMem, child));
    }
    let child_ptr = child.as_ref() as *const StcpContext as usize;
    let owner = inner.owner;
    // Both pushes are now allocation-free while both locks remain held.
    sessions.push(UdpSessionEntry {
        listener: listener_ptr, connection_id, child: child_ptr, peer_addr, peer_port,
    });
    inner.accept_queue.push_back(child);
    Ok((child_ptr, owner))
}

fn create_udp_child(
    listener: &StcpContext,
    listener_ptr: usize,
    connection_id: u64,
    peer_addr: u32,
    peer_port: u16,
) -> Result<usize, StcpError> {
    let (local, backlog, _owner, listener_carrier) = {
        let inner = listener.inner.lock();
        if inner.state != SocketState::Listening {
            return Err(StcpError::InvalidState);
        }
        (
            inner.local.ok_or(StcpError::InvalidState)?,
            inner.backlog,
            inner.owner,
            inner.carrier,
        )
    };

    {
        let inner = listener.inner.lock();
        if inner.accept_queue.len() >= backlog {
            return Err(StcpError::Again);
        }
    }

    let shared = crate::state::SharedConnection::try_new(Connection::new())?;
    let peer = Address {
        addr: peer_addr,
        port: peer_port,
    };
    let child = crate::state::try_box_context(StcpContext::connected_child(
        listener.transport,
        local,
        peer,
        shared,
    )?)?;

    {
        let mut inner = child.inner.lock();
        inner.connection_id = connection_id;
        inner.udp_peer_addr = peer_addr;
        inner.udp_peer_port = peer_port;
    }

    let child_ptr = Box::into_raw(child) as usize;

    if listener_carrier == 0 {
        unsafe { drop(Box::from_raw(child_ptr as *mut StcpContext)) };
        return Err(StcpError::Kernel(-107));
    }

    let child_carrier = unsafe {
        stcp_carrier_create_udp_child(
            listener_carrier as *mut c_void,
            child_ptr as *mut c_void,
            peer_addr,
            peer_port,
        )
    };

    if child_carrier.is_null() {
        unsafe { drop(Box::from_raw(child_ptr as *mut StcpContext)) };
        return Err(StcpError::NoMem);
    }

    {
        let child_ref = unsafe { &*(child_ptr as *const StcpContext) };
        child_ref.inner.lock().carrier = child_carrier as usize;
    }

    // Retain Rust ownership until publication succeeds. If a final reserve
    // or listener check fails, detach/destroy the C carrier before dropping
    // the unpublished child and returning its RX admission reservation.
    let child = unsafe { Box::from_raw(child_ptr as *mut StcpContext) };
    match publish_udp_child(listener, listener_ptr, connection_id, peer_addr,
                            peer_port, listener_carrier, child) {
        Ok((child_ptr, owner)) => {
            wake_accept(owner);
            Ok(child_ptr)
        }
        Err((error, child)) => {
            child.inner.lock().carrier = 0;
            unsafe { stcp_carrier_destroy(child_carrier); }
            drop(child);
            Err(error)
        }
    }
}

pub(crate) fn unregister_context(ctx: &StcpContext) {
    let ptr = ctx as *const StcpContext as usize;
    UDP_SESSIONS.lock().retain(|entry| {
        entry.child != ptr && entry.listener != ptr
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_carrier_receive(
    raw_ctx: *mut c_void,
    data: *const u8,
    len: usize,
) -> c_int {
    stcp_rust_carrier_receive_from(raw_ctx, data, len, 0, 0)
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_carrier_receive_from(
    raw_ctx: *mut c_void,
    data: *const u8,
    len: usize,
    peer_addr: u32,
    peer_port: u16,
) -> c_int {
    if raw_ctx.is_null() || (data.is_null() && len != 0) {
        return -22;
    }

    let ctx = unsafe { &*(raw_ctx as *const StcpContext) };
    let bytes = if len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(data, len) }
    };

    // Preserve the existing terminal RX budget policy before
    // validating UDP datagram structure.
    if ctx.transport == crate::state::Transport::Udp && bytes.len() > RX_WIRE_BUDGET {
        crate::session::rx_budget_snapshot(ctx, 1, bytes.len());
        crate::session::fail_rx_budget(ctx);
        return -105;
    }

    // An empty internal receive call may resume processing data
    // already queued after an allocation stall.
    // Non-empty UDP datagrams must contain exactly one complete frame.
    if ctx.transport == crate::state::Transport::Udp && !bytes.is_empty() {
        let header = match Header::decode(bytes) {
            Ok(header) => header,
            Err(_) => {
                debug_event(981, ctx, bytes.len(), 0);
                return 0;
            }
        };

        let expected = match STCP_HEADER_LEN.checked_add(header.payload_len) {
            Some(expected) => expected,
            None => {
                debug_event(981, ctx, bytes.len(), 0);
                return 0;
            }
        };

        if bytes.len() != expected {
            debug_event(981, ctx, bytes.len(), expected);
            return 0;
        }
    }

    let state = ctx.inner.lock().state;
    if state != SocketState::Listening || ctx.transport != crate::state::Transport::Udp {
        return queue_to_context(ctx, bytes);
    }

    if bytes.len() < STCP_HEADER_LEN {
        return -71;
    }

    let header = match Header::decode(bytes) {
        Ok(header) => header,
        Err(error) => return error.errno(),
    };

    if header.connection_id == 0 {
        return -71;
    }

    let listener_ptr = ctx as *const StcpContext as usize;
    let entry = match find_udp_child(listener_ptr, header.connection_id) {
        Some(entry) => entry,
        None => {
            if header.packet_type != PacketType::PublicKey {
                /* Unknown connection IDs are silently discarded. */
                return 0;
            }
            // Do not reserve a child or RX admission slot for a malformed
            // first datagram. PublicKey must contain the complete wire key.
            if header.payload_len != crate::frame::STCP_PUBLIC_KEY_LEN ||
               header.flags & !crate::frame::FLAG_COMPRESSION_CAPABLE != 0 ||
               bytes.len() < STCP_HEADER_LEN + crate::frame::STCP_PUBLIC_KEY_LEN {
                return -71;
            }
            match create_udp_child(
                ctx,
                listener_ptr,
                header.connection_id,
                peer_addr,
                peer_port,
            ) {
                Ok(child) => UdpSessionEntry {
                    listener: listener_ptr,
                    connection_id: header.connection_id,
                    child,
                    peer_addr,
                    peer_port,
                },
                Err(error) => return error.errno(),
            }
        }
    };

    if entry.peer_addr != peer_addr || entry.peer_port != peer_port {
        return 0;
    }

    let child = unsafe { &*(entry.child as *const StcpContext) };
    queue_to_context(child, bytes)
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_get_udp_peer(
    raw_ctx: *mut c_void,
    out_addr: *mut u32,
    out_port: *mut u16,
) -> c_int {
    if raw_ctx.is_null() || out_addr.is_null() || out_port.is_null() {
        return -22;
    }
    let ctx = unsafe { &*(raw_ctx as *const StcpContext) };
    let inner = ctx.inner.lock();
    if inner.udp_peer_port == 0 {
        return -107;
    }
    unsafe {
        *out_addr = inner.udp_peer_addr;
        *out_port = inner.udp_peer_port;
    }
    0
}
