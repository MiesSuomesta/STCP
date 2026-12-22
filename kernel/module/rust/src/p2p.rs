#[path = "p2p/noise.rs"]
mod noise;

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ffi::c_int;

use crate::error::StcpError;

/*
 * Native STCP_P2P protocol core.
 *
 * IMPORTANT: these names/framing are wire compatibility points with the
 * rust-libp2p golden reference.  Do not replace them with STCP-specific
 * shortcuts.  Noise and Yamux remain independent P2P layers above STCP.
 */
pub const MULTISTREAM_ID: &[u8] = b"/multistream/1.0.0\n";
pub const NOISE_ID: &[u8] = b"/noise\n";
pub const YAMUX_ID: &[u8] = b"/yamux/1.0.0\n";
pub const PING_ID: &[u8] = b"/ipfs/ping/1.0.0\n";

const EINVAL: c_int = -22;
const ENOSYS: c_int = -38;
const EPROTO: c_int = -71;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum P2pStage {
    Init = 0,
    TransportReady = 1,
    SecurityMultistream = 2,
    NoiseHandshake = 3,
    MuxerMultistream = 4,
    YamuxReady = 5,
    PingMultistream = 6,
    Ready = 7,
    Failed = 255,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeStatus {
    NeedMore,
    Frame(usize, usize), /* prefix bytes, payload bytes */
}

/* unsigned-varint as used by multistream-select length prefixes */
pub fn encode_uvarint(mut value: usize, out: &mut [u8]) -> Result<usize, StcpError> {
    let mut i = 0usize;
    loop {
        if i >= out.len() {
            return Err(StcpError::NoMem);
        }
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out[i] = byte;
        i += 1;
        if value == 0 {
            return Ok(i);
        }
    }
}

pub fn decode_uvarint(input: &[u8]) -> Result<Option<(usize, usize)>, StcpError> {
    let mut value = 0usize;
    let mut shift = 0usize;

    for (i, byte) in input.iter().copied().enumerate() {
        if shift >= usize::BITS as usize || i >= 10 {
            return Err(StcpError::Protocol);
        }
        value |= ((byte & 0x7f) as usize) << shift;
        if byte & 0x80 == 0 {
            return Ok(Some((value, i + 1)));
        }
        shift += 7;
    }

    Ok(None)
}

pub fn encode_multistream_frame(payload: &[u8], out: &mut [u8]) -> Result<usize, StcpError> {
    let mut prefix = [0u8; 10];
    let pn = encode_uvarint(payload.len(), &mut prefix)?;
    let total = pn.checked_add(payload.len()).ok_or(StcpError::NoMem)?;
    if out.len() < total {
        return Err(StcpError::NoMem);
    }
    out[..pn].copy_from_slice(&prefix[..pn]);
    out[pn..total].copy_from_slice(payload);
    Ok(total)
}

pub fn decode_multistream_frame(input: &[u8]) -> Result<DecodeStatus, StcpError> {
    let Some((len, prefix_len)) = decode_uvarint(input)? else {
        return Ok(DecodeStatus::NeedMore);
    };
    let total = prefix_len.checked_add(len).ok_or(StcpError::Protocol)?;
    if input.len() < total {
        return Ok(DecodeStatus::NeedMore);
    }
    Ok(DecodeStatus::Frame(prefix_len, len))
}

#[derive(Debug)]
pub struct P2pContext {
    stage: P2pStage,
    rx: Vec<u8>,
    tx: Vec<u8>,
}

impl P2pContext {
    pub fn new() -> Self {
        Self { stage: P2pStage::Init, rx: Vec::new(), tx: Vec::new() }
    }

    pub fn stage(&self) -> P2pStage { self.stage }

    pub fn transport_ready(&mut self) -> Result<(), StcpError> {
        if self.stage != P2pStage::Init {
            return Err(StcpError::InvalidState);
        }
        self.stage = P2pStage::TransportReady;
        self.queue_multistream(MULTISTREAM_ID)?;
        self.stage = P2pStage::SecurityMultistream;
        Ok(())
    }

    fn queue_multistream(&mut self, payload: &[u8]) -> Result<(), StcpError> {
        let mut frame = [0u8; 128];
        let n = encode_multistream_frame(payload, &mut frame)?;
        self.tx.try_reserve(n).map_err(|_| StcpError::NoMem)?;
        self.tx.extend_from_slice(&frame[..n]);
        Ok(())
    }

    pub fn feed(&mut self, data: &[u8]) -> Result<(), StcpError> {
        self.rx.try_reserve(data.len()).map_err(|_| StcpError::NoMem)?;
        self.rx.extend_from_slice(data);
        self.process()
    }

    fn process(&mut self) -> Result<(), StcpError> {
        loop {
            let DecodeStatus::Frame(prefix, len) = decode_multistream_frame(&self.rx)? else {
                return Ok(());
            };
            let end = prefix + len;
            let payload = &self.rx[prefix..end];

            match self.stage {
                P2pStage::SecurityMultistream => {
                    if payload == MULTISTREAM_ID {
                        /* Peer hello: consume it and wait for /noise. */
                    } else if payload == NOISE_ID {
                        self.stage = P2pStage::NoiseHandshake;
                    } else {
                        self.stage = P2pStage::Failed;
                        return Err(StcpError::Protocol);
                    }
                }
                P2pStage::NoiseHandshake => {
                    /*
                     * Noise XX handshake bytes are binary and length framed by
                     * the libp2p Noise transport, not multistream-select.  The
                     * actual Noise state machine lands here in the next step.
                     */
                    return Ok(());
                }
                _ => return Ok(()),
            }

            self.rx.drain(..end);
        }
    }

    pub fn drain_tx(&mut self, out: &mut [u8]) -> usize {
        let n = core::cmp::min(out.len(), self.tx.len());
        out[..n].copy_from_slice(&self.tx[..n]);
        self.tx.drain(..n);
        n
    }
}

pub fn selftest() -> Result<(), StcpError> {
    noise::selftest()?;
    let cases: &[(usize, &[u8])] = &[
        (0, &[0x00]),
        (1, &[0x01]),
        (127, &[0x7f]),
        (128, &[0x80, 0x01]),
        (300, &[0xac, 0x02]),
    ];
    for (value, expected) in cases {
        let mut buf = [0u8; 10];
        let n = encode_uvarint(*value, &mut buf)?;
        if &buf[..n] != *expected { return Err(StcpError::Protocol); }
        let Some((decoded, used)) = decode_uvarint(&buf[..n])? else {
            return Err(StcpError::Protocol);
        };
        if decoded != *value || used != n { return Err(StcpError::Protocol); }
    }

    for proto in [MULTISTREAM_ID, NOISE_ID, YAMUX_ID, PING_ID] {
        let mut frame = [0u8; 128];
        let n = encode_multistream_frame(proto, &mut frame)?;
        match decode_multistream_frame(&frame[..n])? {
            DecodeStatus::Frame(prefix, len) => {
                if &frame[prefix..prefix + len] != proto { return Err(StcpError::Protocol); }
            }
            DecodeStatus::NeedMore => return Err(StcpError::Protocol),
        }
    }

    let mut ctx = P2pContext::new();
    ctx.transport_ready()?;
    if ctx.stage() != P2pStage::SecurityMultistream { return Err(StcpError::Protocol); }
    let mut tx = [0u8; 64];
    let n = ctx.drain_tx(&mut tx);
    match decode_multistream_frame(&tx[..n])? {
        DecodeStatus::Frame(prefix, len) if &tx[prefix..prefix + len] == MULTISTREAM_ID => {}
        _ => return Err(StcpError::Protocol),
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_p2p_core_abi_version() -> u32 { 2 }

#[unsafe(no_mangle)]
pub extern "C" fn stcp_p2p_core_selftest() -> c_int {
    match selftest() { Ok(()) => 0, Err(e) => e.errno() }
}

/*
 * 0 until exact libp2p Noise XX + Yamux + ping stream state machines exist.
 * The application must not advertise native compatibility before that point.
 */
#[unsafe(no_mangle)]
pub extern "C" fn stcp_p2p_core_ready() -> c_int { 0 }

/* Phase-2 capability bits. Noise primitives/framing/identity verification are present,
 * but full transport readiness remains false until Yamux and ping are complete. */
#[unsafe(no_mangle)]
pub extern "C" fn stcp_p2p_noise_core_ready() -> c_int { 1 }

#[unsafe(no_mangle)]
pub extern "C" fn stcp_p2p_noise_selftest() -> c_int {
    match noise::selftest() { Ok(()) => 0, Err(e) => e.errno() }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_p2p_noise_dialer_new(identity_seed: *const u8, out_ctx: *mut *mut core::ffi::c_void) -> c_int {
    if out_ctx.is_null() {
        return EINVAL;
    }

    unsafe {
        *out_ctx = core::ptr::null_mut();
    }

    if identity_seed.is_null() {
        return EINVAL;
    }
    match unsafe {
        noise::NoiseInitiator::from_identity_seed_ptr(identity_seed)
    } {
        Ok(ctx) => match Box::try_new(ctx) {
            Ok(boxed) => {
                unsafe {
                    *out_ctx = Box::into_raw(boxed).cast();
                }
                0
            }
            Err(_) => StcpError::NoMem.errno(),
        },
        Err(e) => e.errno(),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_p2p_noise_dialer_free(ctx: *mut core::ffi::c_void) {
    if !ctx.is_null() { unsafe { drop(Box::from_raw(ctx.cast::<noise::NoiseInitiator>())); } }
}

fn copy_out(bytes: &[u8], out: *mut u8, cap: usize) -> c_int {
    if out.is_null() {
        return EINVAL;
    }

    if bytes.len() > c_int::MAX as usize {
        return EINVAL;
    }

    if cap < bytes.len() {
        return StcpError::NoMem.errno();
    }

    unsafe {
        core::ptr::copy_nonoverlapping(
            bytes.as_ptr(), out, bytes.len()
        );
    }

    bytes.len() as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_p2p_noise_dialer_message1(ctx:*mut core::ffi::c_void,out:*mut u8,cap:usize)->c_int {
    if ctx.is_null() || out.is_null() {
        return EINVAL;
    }

    let c = unsafe {
        &mut *ctx.cast::<noise::NoiseInitiator>()
    };

    match c.write_message1() {
        Ok(v) => {
            let rc = copy_out(&v, out, cap);
            if rc < 0 {
                c.fail_handshake();
            }
            rc
        }
        Err(e) => e.errno(),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_p2p_noise_dialer_message2(ctx:*mut core::ffi::c_void,msg2:*const u8,msg2_len:usize,out3:*mut u8,cap:usize)->c_int {
    if ctx.is_null() || msg2.is_null() || out3.is_null()
        || msg2_len > isize::MAX as usize
    {
        return EINVAL;
    }

    let c = unsafe {
        &mut *ctx.cast::<noise::NoiseInitiator>()
    };

    let input = unsafe {
        core::slice::from_raw_parts(msg2, msg2_len)
    };

    match c.read_message2_write_message3(input) {
        Ok(v) => {
            let rc = copy_out(&v, out3, cap);
            if rc < 0 {
                c.fail_handshake();
            }
            rc
        }
        Err(e) => e.errno(),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_p2p_noise_dialer_complete(ctx:*mut core::ffi::c_void)->c_int {
    if ctx.is_null(){return 0;} let c=unsafe{&*ctx.cast::<noise::NoiseInitiator>()}; if c.complete(){1}else{0}
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_p2p_noise_listener_new(identity_seed:*const u8,out_ctx:*mut *mut core::ffi::c_void)->c_int {
    if out_ctx.is_null() {
        return EINVAL;
    }

    unsafe {
        *out_ctx = core::ptr::null_mut();
    }

    if identity_seed.is_null() {
        return EINVAL;
    }
    match unsafe {
        noise::NoiseResponder::from_identity_seed_ptr(identity_seed)
    } {
        Ok(ctx) => match Box::try_new(ctx) {
            Ok(boxed) => {
                unsafe {
                    *out_ctx = Box::into_raw(boxed).cast();
                }
                0
            }
            Err(_) => StcpError::NoMem.errno(),
        },
        Err(e)=>e.errno(),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_p2p_noise_listener_free(ctx:*mut core::ffi::c_void) {
    if !ctx.is_null(){unsafe{drop(Box::from_raw(ctx.cast::<noise::NoiseResponder>()));}}
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_p2p_noise_listener_message1(ctx:*mut core::ffi::c_void,msg1:*const u8,msg1_len:usize,out2:*mut u8,cap:usize)->c_int {
    if ctx.is_null() || msg1.is_null() || out2.is_null()
        || msg1_len > isize::MAX as usize
    {
        return EINVAL;
    }

    let c = unsafe {
        &mut *ctx.cast::<noise::NoiseResponder>()
    };

    let input = unsafe {
        core::slice::from_raw_parts(msg1, msg1_len)
    };

    match c.read_message1_write_message2(input) {
        Ok(v) => {
            let rc = copy_out(&v, out2, cap);
            if rc < 0 {
                c.fail_handshake();
            }
            rc
        }
        Err(e) => e.errno(),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_p2p_noise_listener_message3(ctx:*mut core::ffi::c_void,msg3:*const u8,msg3_len:usize)->c_int {
    if ctx.is_null() || msg3.is_null()
        || msg3_len > isize::MAX as usize
    {
        return EINVAL;
    }
    let c=unsafe{&mut *ctx.cast::<noise::NoiseResponder>()};
    let input=unsafe{core::slice::from_raw_parts(msg3,msg3_len)};
    match c.read_message3(input){Ok(())=>0,Err(e)=>e.errno()}
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_p2p_noise_listener_complete(ctx:*mut core::ffi::c_void)->c_int {
    if ctx.is_null(){return 0;}
    let c=unsafe{&*ctx.cast::<noise::NoiseResponder>()};
    if c.complete(){1}else{0}
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_p2p_core_stage_name(stage: u32) -> *const u8 {
    match stage {
        0 => b"init\0".as_ptr(),
        1 => b"transport-ready\0".as_ptr(),
        2 => b"security-multistream\0".as_ptr(),
        3 => b"noise-handshake\0".as_ptr(),
        4 => b"muxer-multistream\0".as_ptr(),
        5 => b"yamux-ready\0".as_ptr(),
        6 => b"ping-multistream\0".as_ptr(),
        7 => b"ready\0".as_ptr(),
        _ => b"failed\0".as_ptr(),
    }
}


#[cfg(test)]
mod h2a_ffi_oom_tests {
    use super::*;
    use crate::OomFault;
    use super::noise::h2a_seed_observer::Observer;
    use core::ffi::c_void;
    use core::ptr::null_mut;

    const ROUNDS: usize = 32;
    const ENOMEM: c_int = -12;

    fn sentinel() -> *mut c_void {
        core::ptr::NonNull::<c_void>::dangling().as_ptr()
    }

    fn create(
        role: usize,
        seed: &[u8; 32],
        out: &mut *mut c_void,
    ) -> c_int {
        match role {
            1 => stcp_p2p_noise_dialer_new(
                seed.as_ptr(), out
            ),
            2 => stcp_p2p_noise_listener_new(
                seed.as_ptr(), out
            ),
            _ => unreachable!(),
        }
    }

    fn release(role: usize, ctx: *mut c_void) {
        match role {
            1 => stcp_p2p_noise_dialer_free(ctx),
            2 => stcp_p2p_noise_listener_free(ctx),
            _ => unreachable!(),
        }
    }

    // Ensure successfully created contexts are released
    // even if a subsequent test assertion fails.
    struct Context {
        role: usize,
        ptr: *mut c_void,
    }

    impl Context {
        fn new(role: usize, seed: &[u8; 32]) -> Self {
            let mut ctx = Self {
                role,
                ptr: null_mut(),
            };

            let rc = create(role, seed, &mut ctx.ptr);

            assert_eq!(rc, 0);
            assert!(!ctx.ptr.is_null());

            ctx
        }
    }

    impl Drop for Context {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                release(self.role, self.ptr);
                self.ptr = null_mut();
            }
        }
    }

    fn assert_ffi_recovery() {
        let i = Context::new(1, &[0x51; 32]);
        let r = Context::new(2, &[0xA7; 32]);

        assert_eq!(
            stcp_p2p_noise_dialer_complete(i.ptr), 0
        );

        assert_eq!(
            stcp_p2p_noise_listener_complete(r.ptr), 0
        );

        let mut m1 = [0u8; 512];
        let mut m2 = [0u8; 512];
        let mut m3 = [0u8; 512];

        let n1 = stcp_p2p_noise_dialer_message1(
            i.ptr, m1.as_mut_ptr(), m1.len()
        );

        assert_eq!(n1, 32);

        let n2 = stcp_p2p_noise_listener_message1(
            r.ptr,
            m1.as_ptr(),
            n1 as usize,
            m2.as_mut_ptr(),
            m2.len(),
        );

        assert!(n2 > 0);
        assert!((n2 as usize) <= m2.len());

        let n3 = stcp_p2p_noise_dialer_message2(
            i.ptr,
            m2.as_ptr(),
            n2 as usize,
            m3.as_mut_ptr(),
            m3.len(),
        );

        assert!(n3 > 0);
        assert!((n3 as usize) <= m3.len());

        assert_eq!(
            stcp_p2p_noise_listener_message3(
                r.ptr, m3.as_ptr(), n3 as usize
            ),
            0
        );

        assert_eq!(
            stcp_p2p_noise_dialer_complete(i.ptr), 1
        );

        assert_eq!(
            stcp_p2p_noise_listener_complete(r.ptr), 1
        );

        assert_eq!(stcp_p2p_core_abi_version(), 2);

        // Both contexts are released by Drop.
    }

    fn allocation_count(role: usize) -> usize {
        let mut expected = None;

        for value in 1u8..=32 {
            let seed = [value; 32];
            let mut out = null_mut();

            let observer = Observer::arm(value);

            let fault = OomFault::count_only();
            let rc = create(role, &seed, &mut out);
            let stats = fault.finish();

            observer.assert_clean(1);
            assert_eq!(seed, [value; 32]);
            drop(observer);

            if rc == 0 && !out.is_null() {
                release(role, out);
            }

            assert_eq!(rc, 0);
            assert!(!out.is_null());
            assert_eq!(stats.hits, 0);

            match expected {
                None => expected = Some(stats.calls),
                Some(n) => assert_eq!(stats.calls, n),
            }
        }

        let count = expected.unwrap();

        println!(
            "[H2A FFI OOM] role={} allocations={} samples=32",
            role, count
        );

        // Four Noise constructor allocations plus Box.
        assert_eq!(count, 5);

        count
    }

    fn run_oom(role: usize) {
        let count = allocation_count(role);

        let points = match std::env::var("H2A_FFI_OOM_AT") {
            Ok(value) => {
                let n: usize = value.parse().unwrap();
                assert!((1..=count).contains(&n));
                n..=n
            }

            Err(std::env::VarError::NotPresent) => 1..=count,

            Err(error) => panic!("Invalid OOM selector: {error}"),
        };

        for point in points {
            for value in 1u8..=ROUNDS as u8 {
                let seed = [value; 32];

                // Non-null marker: error paths must overwrite it.
                // This marker must never be dereferenced or freed.
                let mut out = sentinel();

                let observer = Observer::arm(value);

                let fault = OomFault::arm(point);
                let rc = create(role, &seed, &mut out);
                let stats = fault.finish();

                observer.assert_clean(1);
                assert_eq!(seed, [value; 32]);
                drop(observer);

                // Release unexpected successful allocations
                // before reporting the test failure.
                if rc == 0
                    && !out.is_null()
                    && out != sentinel()
                {
                    release(role, out);
                }

                assert_eq!(stats.calls, point);
                assert_eq!(stats.hits, 1);
                assert_eq!(rc, ENOMEM);
                assert!(out.is_null());

                assert_ffi_recovery();
            }

            println!(
                "[PASS] FFI OOM role={} point={} cases={}",
                role, point, ROUNDS
            );
        }
    }

    #[test]
    fn h2a_ffi_oom_dialer() {
        run_oom(1);
    }

    #[test]
    fn h2a_ffi_oom_listener() {
        run_oom(2);
    }

    #[test]
    fn h2a_ffi_constructor_invalid_arguments() {
        let seed = [0x51u8; 32];

        for _ in 0..ROUNDS {
            let mut out = sentinel();

            let fault = OomFault::count_only();

            let rc = stcp_p2p_noise_dialer_new(
                core::ptr::null(), &mut out
            );

            let stats = fault.finish();

            assert_eq!(rc, EINVAL);
            assert!(out.is_null());
            assert_eq!(stats.calls, 0);

            out = sentinel();

            let fault = OomFault::count_only();

            let rc = stcp_p2p_noise_listener_new(
                core::ptr::null(), &mut out
            );

            let stats = fault.finish();

            assert_eq!(rc, EINVAL);
            assert!(out.is_null());
            assert_eq!(stats.calls, 0);

            let fault = OomFault::count_only();

            let a = stcp_p2p_noise_dialer_new(
                seed.as_ptr(), null_mut()
            );

            let b = stcp_p2p_noise_listener_new(
                seed.as_ptr(), null_mut()
            );

            let stats = fault.finish();

            assert_eq!(a, EINVAL);
            assert_eq!(b, EINVAL);
            assert_eq!(stats.calls, 0);

            assert_eq!(
                stcp_p2p_noise_dialer_new(
                    core::ptr::null(), null_mut()
                ),
                EINVAL
            );

            assert_eq!(
                stcp_p2p_noise_listener_new(
                    core::ptr::null(), null_mut()
                ),
                EINVAL
            );

            stcp_p2p_noise_dialer_free(null_mut());
            stcp_p2p_noise_listener_free(null_mut());

            assert_ffi_recovery();
        }
    }

    #[test]
    fn h2a_ffi_constructor_zero_seed() {
        let seed = [0u8; 32];

        for _ in 0..ROUNDS {
            for role in 1..=2 {
                let mut out = sentinel();

                let rc = create(role, &seed, &mut out);

                assert_eq!(rc, StcpError::Crypto.errno());
                assert!(out.is_null());
            }

            assert_ffi_recovery();
        }
    }



    unsafe extern "C" {
        fn stcp_test_rng_arm(fail_at: u32);
        fn stcp_test_rng_calls() -> u32;
        fn stcp_test_rng_hits() -> u32;
        fn stcp_test_rng_reset();
    }

    struct FfiSeedRngFault;

    impl FfiSeedRngFault {
        fn arm(point: u32) -> Self {
            unsafe {
                stcp_test_rng_arm(point);
            }
            Self
        }

        fn assert_hit(&self, point: u32) {
            unsafe {
                assert_eq!(stcp_test_rng_calls(), point);
                assert_eq!(stcp_test_rng_hits(), 1);
            }
        }
    }

    impl Drop for FfiSeedRngFault {
        fn drop(&mut self) {
            unsafe {
                stcp_test_rng_reset();
            }
        }
    }

    fn run_seed_rng_failure(role: usize, point: u32) {
        for value in 1u8..=ROUNDS as u8 {
            let seed = [value; 32];
            let mut out = sentinel();

            let observer = Observer::arm(value);
            let fault = FfiSeedRngFault::arm(point);

            let rc = create(role, &seed, &mut out);

            fault.assert_hit(point);
            drop(fault);

            if rc == 0
                && !out.is_null()
                && out != sentinel()
            {
                release(role, out);
            }

            assert_eq!(rc, -11);
            assert!(out.is_null());

            observer.assert_clean(1);
            assert_eq!(seed, [value; 32]);

            drop(observer);

            assert_ffi_recovery();
        }

        println!(
            "[PASS] FFI SEED RNG role={} point={} cases={}",
            role, point, ROUNDS
        );
    }

    #[test]
    fn h2a_ffi_seed_dialer_static_rng_failure() {
        run_seed_rng_failure(1, 1);
    }

    #[test]
    fn h2a_ffi_seed_dialer_ephemeral_rng_failure() {
        run_seed_rng_failure(1, 2);
    }

    #[test]
    fn h2a_ffi_seed_listener_static_rng_failure() {
        run_seed_rng_failure(2, 1);
    }

    const EPROTO: c_int = -71;

    #[test]
    fn h2a_ffi_output_message1() {
        for _ in 0..ROUNDS {
            for cap in [0usize, 1, 16, 31] {
                let i = Context::new(1, &[0x51; 32]);
                let mut out = [0xA5u8; 512];

                assert_eq!(
                    stcp_p2p_noise_dialer_message1(
                        i.ptr, out.as_mut_ptr(), cap
                    ),
                    ENOMEM
                );

                assert_eq!(out, [0xA5; 512]);

                assert_eq!(
                    stcp_p2p_noise_dialer_complete(i.ptr),
                    0
                );

                assert_eq!(
                    stcp_p2p_noise_dialer_message1(
                        i.ptr, out.as_mut_ptr(), out.len()
                    ),
                    EPROTO
                );

                assert_eq!(out, [0xA5; 512]);

                assert_ffi_recovery();
            }
        }
    }

    #[test]
    fn h2a_ffi_output_message2() {
        for _ in 0..ROUNDS {
            for cap in [0usize, 1, 16, 31] {
                let i = Context::new(1, &[0x51; 32]);
                let r = Context::new(2, &[0xA7; 32]);

                let mut m1 = [0u8; 512];
                let mut out = [0xA5u8; 512];

                let n1 = stcp_p2p_noise_dialer_message1(
                    i.ptr, m1.as_mut_ptr(), m1.len()
                );

                assert_eq!(n1, 32);

                assert_eq!(
                    stcp_p2p_noise_listener_message1(
                        r.ptr,
                        m1.as_ptr(),
                        n1 as usize,
                        out.as_mut_ptr(),
                        cap,
                    ),
                    ENOMEM
                );

                assert_eq!(out, [0xA5; 512]);

                assert_eq!(
                    stcp_p2p_noise_listener_complete(r.ptr),
                    0
                );

                assert_eq!(
                    stcp_p2p_noise_listener_message1(
                        r.ptr,
                        m1.as_ptr(),
                        n1 as usize,
                        out.as_mut_ptr(),
                        out.len(),
                    ),
                    EPROTO
                );

                assert_eq!(out, [0xA5; 512]);

                assert_ffi_recovery();
            }
        }
    }

    #[test]
    fn h2a_ffi_output_message3() {
        for _ in 0..ROUNDS {
            for cap in [0usize, 1, 16, 31] {
                let i = Context::new(1, &[0x51; 32]);
                let r = Context::new(2, &[0xA7; 32]);

                let mut m1 = [0u8; 512];
                let mut m2 = [0u8; 512];
                let mut out = [0xA5u8; 512];

                let n1 = stcp_p2p_noise_dialer_message1(
                    i.ptr, m1.as_mut_ptr(), m1.len()
                );

                assert_eq!(n1, 32);

                let n2 = stcp_p2p_noise_listener_message1(
                    r.ptr,
                    m1.as_ptr(),
                    n1 as usize,
                    m2.as_mut_ptr(),
                    m2.len(),
                );

                assert!(n2 > 0);
                assert!((n2 as usize) <= m2.len());

                assert_eq!(
                    stcp_p2p_noise_dialer_message2(
                        i.ptr,
                        m2.as_ptr(),
                        n2 as usize,
                        out.as_mut_ptr(),
                        cap,
                    ),
                    ENOMEM
                );

                assert_eq!(out, [0xA5; 512]);

                // Message 3 generation normally completes
                // the initiator. Failed delivery must undo
                // that readiness and invalidate its keys.
                assert_eq!(
                    stcp_p2p_noise_dialer_complete(i.ptr),
                    0
                );

                assert_eq!(
                    stcp_p2p_noise_dialer_message2(
                        i.ptr,
                        m2.as_ptr(),
                        n2 as usize,
                        out.as_mut_ptr(),
                        out.len(),
                    ),
                    EPROTO
                );

                assert_eq!(out, [0xA5; 512]);

                assert_ffi_recovery();
            }
        }
    }

    #[test]
    fn h2a_ffi_invalid_buffers_preserve_state() {
        for _ in 0..ROUNDS {
            let i = Context::new(1, &[0x51; 32]);
            let r = Context::new(2, &[0xA7; 32]);

            let mut m1 = [0u8; 512];
            let mut m2 = [0u8; 512];
            let mut m3 = [0u8; 512];

            let huge = (isize::MAX as usize) + 1;

            assert_eq!(
                stcp_p2p_noise_dialer_message1(
                    i.ptr, null_mut(), 512
                ),
                EINVAL
            );

            let n1 = stcp_p2p_noise_dialer_message1(
                i.ptr, m1.as_mut_ptr(), m1.len()
            );

            assert_eq!(n1, 32);

            assert_eq!(
                stcp_p2p_noise_listener_message1(
                    r.ptr, m1.as_ptr(), 32,
                    null_mut(), 512
                ),
                EINVAL
            );

            assert_eq!(
                stcp_p2p_noise_listener_message1(
                    r.ptr, core::ptr::null(), 32,
                    m2.as_mut_ptr(), m2.len()
                ),
                EINVAL
            );

            assert_eq!(
                stcp_p2p_noise_listener_message1(
                    r.ptr, m1.as_ptr(), huge,
                    m2.as_mut_ptr(), m2.len()
                ),
                EINVAL
            );

            let n2 = stcp_p2p_noise_listener_message1(
                r.ptr, m1.as_ptr(), 32,
                m2.as_mut_ptr(), m2.len()
            );

            assert!(n2 > 0);
            assert!((n2 as usize) <= m2.len());

            assert_eq!(
                stcp_p2p_noise_dialer_message2(
                    i.ptr, m2.as_ptr(), n2 as usize,
                    null_mut(), 512
                ),
                EINVAL
            );

            assert_eq!(
                stcp_p2p_noise_dialer_message2(
                    i.ptr, core::ptr::null(), n2 as usize,
                    m3.as_mut_ptr(), m3.len()
                ),
                EINVAL
            );

            assert_eq!(
                stcp_p2p_noise_dialer_message2(
                    i.ptr, m2.as_ptr(), huge,
                    m3.as_mut_ptr(), m3.len()
                ),
                EINVAL
            );

            let n3 = stcp_p2p_noise_dialer_message2(
                i.ptr, m2.as_ptr(), n2 as usize,
                m3.as_mut_ptr(), m3.len()
            );

            assert!(n3 > 0);
            assert!((n3 as usize) <= m3.len());

            assert_eq!(
                stcp_p2p_noise_listener_message3(
                    r.ptr, core::ptr::null(), n3 as usize
                ),
                EINVAL
            );

            assert_eq!(
                stcp_p2p_noise_listener_message3(
                    r.ptr, m3.as_ptr(), huge
                ),
                EINVAL
            );

            assert_eq!(
                stcp_p2p_noise_listener_message3(
                    r.ptr, m3.as_ptr(), n3 as usize
                ),
                0
            );

            assert_eq!(
                stcp_p2p_noise_dialer_complete(i.ptr), 1
            );

            assert_eq!(
                stcp_p2p_noise_listener_complete(r.ptr), 1
            );
        }
    }

    #[test]
    fn h2a_ffi_null_context_operations() {
        let input = [0u8; 32];
        let mut out = [0xA5u8; 512];

        assert_eq!(
            stcp_p2p_noise_dialer_message1(
                null_mut(), out.as_mut_ptr(), out.len()
            ),
            EINVAL
        );

        assert_eq!(
            stcp_p2p_noise_dialer_message2(
                null_mut(), input.as_ptr(), input.len(),
                out.as_mut_ptr(), out.len()
            ),
            EINVAL
        );

        assert_eq!(
            stcp_p2p_noise_listener_message1(
                null_mut(), input.as_ptr(), input.len(),
                out.as_mut_ptr(), out.len()
            ),
            EINVAL
        );

        assert_eq!(
            stcp_p2p_noise_listener_message3(
                null_mut(), input.as_ptr(), input.len()
            ),
            EINVAL
        );

        assert_eq!(
            stcp_p2p_noise_dialer_complete(null_mut()), 0
        );

        assert_eq!(
            stcp_p2p_noise_listener_complete(null_mut()), 0
        );

        assert_eq!(out, [0xA5; 512]);
        assert_eq!(stcp_p2p_core_abi_version(), 2);

        assert_ffi_recovery();
    }

}
