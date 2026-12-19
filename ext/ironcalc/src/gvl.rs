use std::ffi::c_void;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::ptr::null_mut;
use std::thread;

use magnus::rb_sys::protect;
use magnus::Error;
use rb_sys::{rb_thread_call_without_gvl, Qnil};

struct Call<F, T> {
    work: Option<F>,
    result: Option<thread::Result<T>>,
}

/// Runs `work` while other Ruby threads run. `Send` keeps Ruby values out of it.
pub(crate) fn call_without_gvl<F, T>(work: F) -> Result<T, Error>
where
    F: FnOnce() -> T + Send,
    T: Send,
{
    unsafe extern "C" fn run<F: FnOnce() -> T, T>(call: *mut c_void) -> *mut c_void {
        let call = &mut *call.cast::<Call<F, T>>();
        // A panic must not cross the C frames below; it resumes under the lock.
        call.result = call
            .work
            .take()
            .map(|work| catch_unwind(AssertUnwindSafe(work)));
        null_mut()
    }

    let mut call = Call {
        work: Some(work),
        result: None,
    };
    // Ruby handles interrupts (Thread#kill, Timeout) around the call by jumping
    // out of it, which `protect` turns into an error.
    let interrupt = protect(|| {
        let data = (&raw mut call).cast();
        unsafe { rb_thread_call_without_gvl(Some(run::<F, T>), data, None, null_mut()) };
        Qnil.into()
    });
    match (call.result, interrupt) {
        (Some(Err(panic)), _) => resume_unwind(panic),
        (_, Err(interrupt)) => Err(interrupt),
        (Some(Ok(result)), Ok(_)) => Ok(result),
        (None, Ok(_)) => unreachable!("Ruby runs the work or raises"),
    }
}
