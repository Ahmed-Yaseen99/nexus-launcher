//! Steam Stop and ordinary OS termination request owned cleanup instead of
//! killing a Core which still owns separate SDK, Wine and cloud process groups.
use std::{
    io,
    sync::atomic::{AtomicBool, Ordering},
};
static CLOSE_REQUESTED: AtomicBool = AtomicBool::new(false);
extern "C" fn request_close(_: i32) {
    CLOSE_REQUESTED.store(true, Ordering::Relaxed);
}
pub(crate) fn install() -> io::Result<()> {
    use nix::sys::signal::{sigaction, SaFlags, SigAction, SigHandler, SigSet, Signal};
    let action = SigAction::new(
        SigHandler::Handler(request_close),
        SaFlags::SA_RESTART,
        SigSet::empty(),
    );
    // The handler only stores a lock-free boolean. No allocation, I/O, locks,
    // child signals or GUI work is performed in asynchronous signal context.
    unsafe {
        sigaction(Signal::SIGINT, &action).map_err(io::Error::from)?;
        sigaction(Signal::SIGTERM, &action).map_err(io::Error::from)?;
    }
    Ok(())
}
pub(crate) fn take_close_request() -> bool {
    CLOSE_REQUESTED.swap(false, Ordering::Relaxed)
}
