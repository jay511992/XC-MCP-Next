//! Rust-owned exports and lifecycle for the Windows plugin ABI.
//!
//! DllMain is deliberately absent: initialization, waits, logging and thread
//! joins all happen through explicit host entrypoints, never under loader lock.

#![deny(unsafe_op_in_unsafe_fn)]

pub use xcmcp_core as core;

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, OnceLock,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use xcmcp_host_win::{HostContext, HostContextHandle, HostHandles};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Fresh,
    Initializing,
    Active,
    Closing,
    Closed,
}

struct Runtime {
    phase: Phase,
    cancel: Option<Arc<AtomicBool>>,
    worker: Option<JoinHandle<()>>,
    host: Option<Arc<HostContextHandle>>,
}

impl Default for Runtime {
    fn default() -> Self {
        Self {
            phase: Phase::Fresh,
            cancel: None,
            worker: None,
            host: None,
        }
    }
}

static RUNTIME: OnceLock<Mutex<Runtime>> = OnceLock::new();
fn runtime() -> &'static Mutex<Runtime> {
    RUNTIME.get_or_init(|| Mutex::new(Runtime::default()))
}

fn init(
    fun_set: *mut std::ffi::c_void,
    main_frame: *mut std::ffi::c_void,
    version: i32,
    _reserved: i32,
) -> bool {
    let host = match unsafe { HostHandles::from_init(fun_set, main_frame, version) } {
        Ok(host) => host,
        Err(_) => return false,
    };
    let mut state = match runtime().lock() {
        Ok(state) => state,
        Err(_) => return false,
    };
    match state.phase {
        Phase::Active | Phase::Initializing => return true,
        Phase::Fresh => {}
        Phase::Closing | Phase::Closed => return false,
    }

    state.phase = Phase::Initializing;
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = Arc::clone(&cancel);
    let worker = thread::Builder::new()
        .name("xc-mcp-host-ready".into())
        .spawn(move || {
            // The old plugin delayed pane queries until the host had settled. Keep
            // the delay cancellable; no ABI call is made from this worker thread.
            let deadline = Instant::now() + Duration::from_secs(6);
            while Instant::now() < deadline && !worker_cancel.load(Ordering::Acquire) {
                thread::park_timeout(Duration::from_millis(20));
            }
        });
    match worker {
        Ok(worker) => {
            state.host = Some(Arc::new(HostContextHandle::new(host, None)));
            state.cancel = Some(cancel);
            state.worker = Some(worker);
            state.phase = Phase::Active;
            true
        }
        Err(_) => {
            state.phase = Phase::Fresh;
            false
        }
    }
}

fn shutdown() -> bool {
    let worker = {
        let mut state = match runtime().lock() {
            Ok(state) => state,
            Err(_) => return false,
        };
        match state.phase {
            Phase::Closed => return true,
            Phase::Fresh => {
                state.phase = Phase::Closed;
                return true;
            }
            Phase::Initializing | Phase::Closing => return false,
            Phase::Active => {}
        }
        state.phase = Phase::Closing;
        if let Some(host) = state.host.as_ref() {
            host.invalidate();
        }
        if let Some(cancel) = state.cancel.take() {
            cancel.store(true, Ordering::Release);
        }
        state.worker.take()
    };
    if let Some(worker) = worker {
        if worker.join().is_err() {
            return false;
        }
    }
    let mut state = match runtime().lock() {
        Ok(state) => state,
        Err(_) => return false,
    };
    // Drop host function/handle references only after the worker has exited.
    state.host.take();
    state.phase = Phase::Closed;
    true
}

/// Shared safe host capability for transport/tools. UI dispatch returns
/// `HostUnavailable` until the IDE's UI-thread scheduler is installed.
pub fn active_host_context() -> Option<Arc<dyn HostContext>> {
    let state = runtime().lock().ok()?;
    if state.phase != Phase::Active {
        return None;
    }
    state
        .host
        .as_ref()
        .map(|host| Arc::clone(host) as Arc<dyn HostContext>)
}

fn abi_init(
    fun_set: *mut std::ffi::c_void,
    main_frame: *mut std::ffi::c_void,
    version: i32,
    reserved: i32,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        i32::from(init(fun_set, main_frame, version, reserved))
    }))
    .unwrap_or(0)
}

fn abi_exit() -> i32 {
    catch_unwind(AssertUnwindSafe(|| i32::from(shutdown()))).unwrap_or(0)
}

/// IDE entrypoint; aliases are intentionally idempotent and share lifecycle.
#[no_mangle]
pub unsafe extern "system" fn OnInitPlug(
    fun_set: *mut std::ffi::c_void,
    main_frame: *mut std::ffi::c_void,
    version: i32,
    reserved: i32,
) -> i32 {
    abi_init(fun_set, main_frame, version, reserved)
}

#[no_mangle]
pub unsafe extern "system" fn OnPlugInit(
    fun_set: *mut std::ffi::c_void,
    main_frame: *mut std::ffi::c_void,
    version: i32,
    reserved: i32,
) -> i32 {
    abi_init(fun_set, main_frame, version, reserved)
}

#[no_mangle]
pub unsafe extern "system" fn OnExitPlug() -> i32 {
    abi_exit()
}

#[no_mangle]
pub unsafe extern "system" fn OnPlugExit() -> i32 {
    abi_exit()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_have_required_system_abi_signatures() {
        let _: unsafe extern "system" fn(
            *mut std::ffi::c_void,
            *mut std::ffi::c_void,
            i32,
            i32,
        ) -> i32 = OnInitPlug;
        let _: unsafe extern "system" fn() -> i32 = OnExitPlug;
    }

    #[test]
    fn bad_init_is_rejected_and_exit_is_idempotent() {
        assert_eq!(abi_init(std::ptr::null_mut(), 1usize as *mut _, 3, 1), 0);
        assert_eq!(abi_exit(), 1);
        assert_eq!(abi_exit(), 1);
    }
}
