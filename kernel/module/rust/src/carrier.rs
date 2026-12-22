use alloc::{
    boxed::Box,
    collections::VecDeque,
    vec::Vec,
};

use core::{
    ffi::{c_int, c_void},
    hint::spin_loop,
    sync::atomic::Ordering,
};

use crate::{
    byte_queue::{ByteQueue, RX_WIRE_BUDGET, RX_CHUNK_LIMIT},
    crypto::Role,
    error::StcpError,
    frame::{Header, PacketType, STCP_HEADER_LEN},
    spinlock::SpinLock,
    state::{Address, Connection, Side, SocketState, StcpContext},
};

unsafe extern "C" {
    fn stcp_carrier_needs_reliability(carrier: *const c_void) -> bool;
    fn stcp_carrier_create_udp_child_checked(
        listener: *mut c_void,
        child_rust_ctx: *mut c_void,
        peer_addr: u32,
        peer_port: u16,
        out_child: *mut *mut c_void,
    ) -> c_int;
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
    unsafe { stcp_kernel_debug_event(event, ctx as *const StcpContext as usize, arg0, arg1); }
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

    let ret = unsafe {
        stcp_carrier_send(
            carrier as *mut c_void,
            bytes.as_ptr(),
            bytes.len(),
            flags,
        )
    };

    if ret < 0 {
        return Err(StcpError::Kernel(ret as i32));
    }
    if ret as usize != bytes.len() {
        return Err(StcpError::Kernel(-5));
    }
    Ok(())
}

fn queue_to_context(ctx: &StcpContext, bytes: &[u8]) -> c_int {
    debug_event(310, ctx, bytes.len(), 0);
    let (shared, side, owner) = {
        let inner = ctx.inner.lock();
        // Normal shutdown marks the context Closed before
        // the underlying carrier has finished shutting down.
        // Discard late RX data without manufacturing ENOTCONN.
        if inner.state == SocketState::Closed &&
            inner.rx_terminal_errno == 0
        {
            return 0;
        }

        // Preserve genuine terminal errors and diagnostics.
        if inner.state == SocketState::Error ||
            inner.state == SocketState::Closed
        {
            if inner.rx_terminal_errno == -71 {
                debug_event(9103, ctx, inner.state as usize, bytes.len());
            }

            return if inner.rx_terminal_errno != 0 {
                inner.rx_terminal_errno
            } else {
                -107
            };
        }
        let Some(endpoint) = &inner.connection else {
            return -107;
        };
        (endpoint.shared.clone(), endpoint.side, inner.owner)
    };

    let queued = { incoming_queue(&shared, side).lock().push_slice_bounded(bytes, RX_WIRE_BUDGET, RX_CHUNK_LIMIT) };
    if let Err(error) = queued
    {
        if error.errno() == -105 { crate::session::fail_rx_budget(ctx); }
        if matches!(error, StcpError::NoMem) {
            /* NOMEM-9001: incoming carrier bytes could not be appended to
             * the wire ByteQueue. arg0=received byte count, arg1=errno. */
            debug_event(9001, ctx, bytes.len(), error.errno().unsigned_abs() as usize);
        }
        return error.errno();
    }
    debug_event(311, ctx, bytes.len(), owner);

    /* External TCP server children are created before the first wire frame is
     * consumed.  Adopt the client's non-zero connection id from the initial
     * PublicKey frame after bytes have been appended, so split TCP headers are
     * handled correctly.  The mature Raspberry Pi in-kernel paired path keeps
     * connection_id == 0 and is otherwise unchanged. */
    let mut adopted_connection_id = false;
    {
        let mut inner = ctx.inner.lock();
        if inner.role == Role::Server && inner.connection_id == 0 {
            let mut header_bytes = [0u8; STCP_HEADER_LEN];
            let copied = incoming_queue(&shared, side)
                .lock()
                .peek_prefix(&mut header_bytes);

            if copied == STCP_HEADER_LEN {
                match Header::decode(&header_bytes) {
                    Ok(header) if header.packet_type == PacketType::PublicKey &&
                                  header.connection_id != 0 => {
                        inner.connection_id = header.connection_id;
                        adopted_connection_id = true;
                    }
                    Ok(header) if header.connection_id == 0 => {
                        /* Existing local Linux/Raspberry paired TCP path. */
                    }
                    Ok(_) => return -71,
                    Err(error) => return error.errno(),
                }
            }
        }
    }

    /* Snapshot only. Do not call is_connected() here: it advances the
     * handshake and can perform the Ready transition before the baseline is
     * captured, losing the only connect wakeup. */
    let was_connected = crate::session::is_ready_snapshot(ctx);
    let had_peer_public_key = crate::session::peer_public_key_ready_snapshot(ctx);

    debug_event(312, ctx, was_connected as usize, adopted_connection_id as usize);
    match crate::session::progress_receive(ctx) {
        Ok(readable) => {
            let became_connected =
                !was_connected && crate::session::is_ready_snapshot(ctx);

            debug_event(313, ctx, readable as usize, became_connected as usize);
            let peer_public_key_became_ready = !had_peer_public_key &&
                crate::session::peer_public_key_ready_snapshot(ctx);
            if readable || became_connected || adopted_connection_id || peer_public_key_became_ready {
                wake_recv(owner);
            }
        }
        Err(StcpError::NoMem) => { crate::session::note_rx_allocation_stall(ctx); wake_recv(owner); return 0; }
        Err(error) => {
            /* Before accept() attaches the UDP child carrier, ENOTCONN is expected. */
            if error.errno() != -107 && error.errno() != -11 {
                return error.errno();
            }
        }
    }

    0
}

struct UdpSessionGuard {
    entry: UdpSessionEntry,
}

impl Drop for UdpSessionGuard {
    fn drop(&mut self) {
        /* The matching release path cannot free child until this reaches 0. */
        let child = unsafe { &*(self.entry.child as *const StcpContext) };
        child.udp_demux_refs.fetch_sub(1, Ordering::Release);
    }
}

fn acquire_udp_child(
    listener: usize,
    connection_id: u64,
) -> Option<UdpSessionGuard> {
    /* The registry lock closes the lookup-vs-unregister race: unregister
     * cannot remove/free this child between finding it and taking the ref. */
    let sessions = UDP_SESSIONS.lock();
    let entry = sessions
        .iter()
        .find(|entry| {
            entry.listener == listener && entry.connection_id == connection_id
        })
        .copied()?;

    let child = unsafe { &*(entry.child as *const StcpContext) };
    child.udp_demux_refs.fetch_add(1, Ordering::Acquire);
    drop(sessions);

    Some(UdpSessionGuard { entry })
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

    let mut child_carrier = core::ptr::null_mut();
    let status = unsafe {
        stcp_carrier_create_udp_child_checked(
            listener_carrier as *mut c_void,
            child_ptr as *mut c_void,
            peer_addr,
            peer_port,
            &mut child_carrier,
        )
    };

    if status != 0 || child_carrier.is_null() {
        unsafe { drop(Box::from_raw(child_ptr as *mut StcpContext)) };
        return Err(if status < 0 {
            StcpError::Kernel(status)
        } else {
            // A successful FFI call must always provide an owned carrier.
            StcpError::Kernel(-5)
        });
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

    // Remove and drain one child at a time: teardown must never allocate.
    // Pin the child while the registry lock still guarantees its lifetime.
    // A concurrent child release then waits for this pin as well as real RX
    // readers; a raw pointer cannot become dangling between removal and wait.
    let before = UDP_SESSIONS.lock().len();
    unsafe { stcp_kernel_debug_event(210, ptr, before, 0); }
    loop {
        let child_ptr = {
            let mut sessions = UDP_SESSIONS.lock();
            let Some(entry) = sessions.iter().find(|entry| {
                entry.child == ptr || entry.listener == ptr
            }).copied() else { break; };
            let child = unsafe { &*(entry.child as *const StcpContext) };
            child.udp_demux_refs.fetch_add(1, Ordering::Acquire);
            // Remove every alias of this child before dropping the lock, so
            // another unregister cannot take a second teardown pin and wait
            // for ours while we wait for theirs.
            sessions.retain(|candidate| candidate.child != entry.child);
            entry.child
        };
        let child = unsafe { &*(child_ptr as *const StcpContext) };
        // One reference is our pin. Guard destruction does not need the
        // registry lock, so existing receivers can finish while we wait.
        while child.udp_demux_refs.load(Ordering::Acquire) != 1 {
            spin_loop();
        }
        child.udp_demux_refs.fetch_sub(1, Ordering::Release);
        // Do not dereference child again: its own releaser may now free it.
    }
    let after = UDP_SESSIONS.lock().len();
    unsafe { stcp_kernel_debug_event(211, ptr, before, after); }

    /* Another unregister (notably listener teardown) may have removed this
     * child entry first. A context must therefore always drain its own RX
     * references before its Box can be freed. */
    while ctx.udp_demux_refs.load(Ordering::Acquire) != 0 {
        spin_loop();
    }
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

    crate::crypto::crypto_diag_stage_set(10);
    let ctx = unsafe { &*(raw_ctx as *const StcpContext) };
    let bytes = if len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(data, len) }
    };

    let state = ctx.inner.lock().state;
    if state != SocketState::Listening || ctx.transport != crate::state::Transport::Udp {
        let rc = queue_to_context(ctx, bytes);
        crate::crypto::crypto_diag_stage_set(110);
        if rc == StcpError::NoMem.errno() {
            /* NOMEM-9090: carrier_receive final result is -ENOMEM.
             * arg0=input bytes, arg1=current socket state. */
            debug_event(9090, ctx, bytes.len(), state as usize);
        }
        return rc;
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
    unsafe { stcp_kernel_debug_event(220, listener_ptr, header.connection_id as usize, header.packet_type as usize); }
    let guard = match acquire_udp_child(listener_ptr, header.connection_id) {
        Some(guard) => {
            unsafe { stcp_kernel_debug_event(221, listener_ptr, header.connection_id as usize, guard.entry.child); }
            guard
        },
        None => {
            unsafe { stcp_kernel_debug_event(222, listener_ptr, header.connection_id as usize, 0); }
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
                Ok(_) => match acquire_udp_child(listener_ptr, header.connection_id) {
                    Some(guard) => guard,
                    None => return -107,
                },
                Err(error) => return error.errno(),
            }
        }
    };

    let entry = guard.entry;
    if entry.peer_addr != peer_addr || entry.peer_port != peer_port {
        return 0;
    }

    unsafe { stcp_kernel_debug_event(223, listener_ptr, header.connection_id as usize, entry.child); }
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
