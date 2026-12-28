//! Borrowed, single-use authorization from the T1 for private application
//! operations. No Winlogon tokens, Windows account secrets, or credentials
//! from another operating system enter this API.
use super::{Transfer, transfer};
use crate::{
    vault::{Record, Secret, Vault},
    winusb::Interface,
};
use std::{
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
};

#[repr(i32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Task {
    Bootstrap = 1,
    Notifications = 2,
    Enroll = 3,
    Match = 4,
}
const SECRET_LEN: usize = 32;
const MAX_SERIALIZED: usize = 32768;

#[repr(C)]
struct Material {
    secret: [u8; SECRET_LEN],
    blob: [u8; MAX_SERIALIZED],
    length: usize,
}
const _: () = assert!(std::mem::size_of::<Material>() == 32808);
#[repr(C)]
struct Ops {
    state: *mut c_void,
    load: unsafe extern "C" fn(*mut c_void, *mut Material) -> i32,
    save: unsafe extern "C" fn(*mut c_void, *const Material) -> i32,
    cancel: unsafe extern "C" fn(*mut c_void) -> i32,
    authorized: unsafe extern "C" fn(*mut c_void, i32, *const u8, usize) -> i32,
}
unsafe extern "C" {
    fn t1_windows_session(user: *mut c_void, io: Transfer, task: Task, owner: *const Ops) -> i32;
}
struct Lease<'a> {
    vault: &'a Vault,
    cancelled: &'a dyn Fn() -> bool,
    act: &'a mut dyn FnMut(&[u8]) -> bool,
    task: Task,
    used: bool,
    saved: bool,
}
fn guard(f: impl FnOnce() -> i32) -> i32 {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(-1)
}
unsafe extern "C" fn load(state: *mut c_void, m: *mut Material) -> i32 {
    guard(|| {
        if state.is_null() || m.is_null() {
            return -1;
        }
        // SAFETY: win_session.c passes live, stack-owned storage only for this call.
        let (lease, output) = unsafe { (&*state.cast::<Lease>(), &mut *m) };
        match lease.vault.load(Record::Keybag) {
            Ok(None) if lease.task == Task::Bootstrap => 1,
            Ok(Some(data))
                if lease.task != Task::Bootstrap
                    && (SECRET_LEN + 1..=SECRET_LEN + MAX_SERIALIZED).contains(&data.0.len()) =>
            {
                let (secret, blob) = data.0.split_at(SECRET_LEN);
                output.secret.copy_from_slice(secret);
                output.blob[..blob.len()].copy_from_slice(blob);
                output.length = blob.len();
                0
            }
            _ => -1,
        }
    })
}
unsafe extern "C" fn save(state: *mut c_void, m: *const Material) -> i32 {
    guard(|| {
        if state.is_null() || m.is_null() {
            return -1;
        }
        // SAFETY: material was created by this invocation of upstream AppleKeyStore handling.
        let (lease, input) = unsafe { (&mut *state.cast::<Lease>(), &*m) };
        if lease.task != Task::Bootstrap
            || lease.saved
            || !(1..=MAX_SERIALIZED).contains(&input.length)
        {
            return -1;
        }
        let mut data = Secret(Vec::with_capacity(SECRET_LEN + input.length));
        data.0.extend_from_slice(&input.secret);
        data.0.extend_from_slice(&input.blob[..input.length]);
        if lease.vault.save(Record::Keybag, &data.0, false).is_err() {
            return -1;
        }
        lease.saved = true;
        0
    })
}
unsafe extern "C" fn cancel(state: *mut c_void) -> i32 {
    guard(|| {
        if state.is_null() {
            return 1;
        }
        // SAFETY: cancellation is queried synchronously between exchanges.
        let lease = unsafe { &*state.cast::<Lease>() };
        (lease.cancelled)() as i32
    })
}
unsafe extern "C" fn authorized(
    state: *mut c_void,
    disposition: i32,
    credential: *const u8,
    len: usize,
) -> i32 {
    guard(|| {
        if state.is_null() || credential.is_null() || len != 16 {
            return -1;
        }
        // SAFETY: the C side keeps this authorization valid only through the closure,
        // then clears it even when the closure reports failure.
        let lease = unsafe { &mut *state.cast::<Lease>() };
        if lease.used || (lease.cancelled)() {
            return -1;
        }
        lease.used = true;
        match lease.task {
            Task::Bootstrap if disposition == 1 && lease.saved => 0,
            Task::Enroll | Task::Match if disposition == 0 => {
                let borrowed = unsafe { std::slice::from_raw_parts(credential, len) };
                if (lease.act)(borrowed) { 0 } else { -1 }
            }
            _ => -1,
        }
    })
}
pub(crate) fn run(
    device: &Interface,
    vault: &Vault,
    task: Task,
    cancelled: &dyn Fn() -> bool,
    act: &mut dyn FnMut(&[u8]) -> bool,
) -> Result<(), i32> {
    if cancelled() {
        return Err(-103);
    }
    let mut lease = Lease {
        vault,
        cancelled,
        act,
        task,
        used: false,
        saved: false,
    };
    let ops = Ops {
        state: ptr::from_mut(&mut lease).cast(),
        load,
        save,
        cancel,
        authorized,
    };
    // SAFETY: pointers and closures outlive this single synchronous native call.
    let status = unsafe {
        t1_windows_session(
            ptr::from_ref(device).cast_mut().cast(),
            transfer,
            task,
            &ops,
        )
    };
    if status != 0 {
        return Err(status);
    }
    if (task != Task::Notifications && !lease.used) || (task == Task::Bootstrap && !lease.saved) {
        return Err(-113);
    }
    Ok(())
}
