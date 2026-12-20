use std::ffi::c_void;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::ptr::null_mut;

use magnus::rb_sys::protect;
use magnus::Error;
use rb_sys::{rb_thread_call_without_gvl, Qnil};

/// Runs `work` while other Ruby threads run. `Send` keeps Ruby values out of it.
pub(crate) fn call_without_gvl<F, T>(work: F) -> Result<T, Error>
where
    F: Fn() -> T + Send,
    T: Send,
{
    unsafe extern "C" fn run(work: *mut c_void) -> *mut c_void {
        (*work.cast::<&mut dyn FnMut()>())();
        null_mut()
    }

    let mut result = None;
    // A panic must not cross the C frames below; it resumes under the lock.
    let mut work: &mut dyn FnMut() = &mut || result = Some(catch_unwind(AssertUnwindSafe(&work)));
    // Ruby handles interrupts (Thread#kill, Timeout) around the call by jumping
    // out of it, which `protect` turns into an error.
    let interrupt = protect(|| {
        let data = (&raw mut work).cast();
        unsafe { rb_thread_call_without_gvl(Some(run), data, None, null_mut()) };
        Qnil.into()
    });
    match (result, interrupt) {
        (Some(Err(panic)), _) => resume_unwind(panic),
        (_, Err(interrupt)) => Err(interrupt),
        (Some(Ok(result)), Ok(_)) => Ok(result),
        (None, Ok(_)) => unreachable!("Ruby runs the work or raises"),
    }
}
