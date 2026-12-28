//! Windows USB transport for T1Bridge's existing SEP state machine.
//! No externally supplied channel, endpoint, wire message or identity.
pub(crate) mod lease;
use crate::winusb::Interface;
use std::{
    ffi::c_void,
    io,
    time::{Duration, Instant},
};
use t1_platform::secret::wipe;

const SIZE: usize = 0x4400;
type Transfer = unsafe extern "C" fn(*mut c_void, *const u8, *mut u8, u32) -> i32;
unsafe extern "C" {
    fn t1_windows_negotiate(user: *mut c_void, io: Transfer) -> i32;
}
fn transact(
    device: &Interface,
    output: Option<&[u8]>,
    input: Option<&mut [u8]>,
    wait: u32,
) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_millis(wait as u64);
    // The T1 replies immediately. Arm the full inbound request before
    // issuing the corresponding outbound transfer and drain it on error.
    let mut pending = if input.is_some() {
        Some(device.read(SIZE)?)
    } else {
        None
    };
    if let Some(b) = output {
        device.write(b, wait)?;
    }
    if let (Some(rx), Some(dst)) = (pending.as_mut(), input) {
        let Some(mut bytes) = rx.wait(deadline.saturating_duration_since(Instant::now()))? else {
            return Err(io::ErrorKind::TimedOut.into());
        };
        let ok = bytes.len() == SIZE;
        if ok {
            dst.copy_from_slice(&bytes);
        }
        wipe(&mut bytes);
        if !ok {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }
    Ok(())
}
unsafe extern "C" fn transfer(c: *mut c_void, out: *const u8, input: *mut u8, ms: u32) -> i32 {
    if c.is_null() || (out.is_null() && input.is_null()) || !(1..=60000).contains(&ms) {
        return -1;
    }
    // SAFETY: win_session.c passes only two separate fixed 0x4400-byte arrays
    // from sep_session, or NULL for a unidirectional operation. The interface
    // is borrowed by the synchronous call and remains live through cleanup.
    let device = unsafe { &*c.cast::<Interface>() };
    let send = (!out.is_null()).then(|| unsafe { std::slice::from_raw_parts(out, SIZE) });
    let recv = (!input.is_null()).then(|| unsafe { std::slice::from_raw_parts_mut(input, SIZE) });
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        match transact(device, send, recv, ms) {
            Ok(()) => 0,
            Err(e)
                if e.kind() == io::ErrorKind::TimedOut
                    || matches!(e.raw_os_error(), Some(121 | 1460)) =>
            {
                1
            }
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => 2,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => 3,
            _ => -1,
        }
    }))
    .unwrap_or(-1)
}

/// Verify only the version, endpoint status and session teardown.
pub(crate) fn negotiate(device: &Interface) -> Result<(), i32> {
    // SAFETY: the C side neither retains the borrow nor accesses it on a second thread.
    let status =
        unsafe { t1_windows_negotiate(std::ptr::from_ref(device).cast_mut().cast(), transfer) };
    if status == 0 { Ok(()) } else { Err(status) }
}

#[cfg(test)]
mod tests {
    unsafe extern "C" {
        fn t1_windows_test_timeout() -> i32;
        fn t1_windows_test_silence() -> i32;
    }
    #[test]
    fn the_relay_listens_until_the_t1_is_silent() {
        // SAFETY: no parameters and no state.
        assert_eq!(unsafe { t1_windows_test_silence() }, 1);
    }
    #[test]
    fn native_handshake_timeout_releases_lock() {
        for _ in 0..2 {
            // SAFETY: no parameters or external state. Uses an unnamed mock lock.
            let status = unsafe { t1_windows_test_timeout() };
            assert_eq!(status, -102);
        }
    }
}
