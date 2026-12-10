//! 0.36.0 (S3): is the system low on memory? Windows' own low-memory signal
//! (`CreateMemoryResourceNotification(LowMemoryResourceNotification)`, queried, not waited on)
//! or little commit headroom left (`GlobalMemoryStatusEx`: below 5 % or 512 MB of the commit
//! limit available, `core::memory::commit_low`). Polled on the tab-power timer.

use windows::core::BOOL;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Memory::{
    CreateMemoryResourceNotification, LowMemoryResourceNotification, QueryMemoryResourceNotification,
};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

/// What made memory low.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Low {
    /// Windows signals low physical memory.
    Physical,
    /// Little commit headroom (available, limit; bytes).
    Commit(u64, u64),
}

/// The low-memory notification object, kept for the whole run.
pub struct MemWatch {
    handle: HANDLE,
}

impl MemWatch {
    pub fn new() -> Option<MemWatch> {
        // SAFETY: a plain call; the handle is owned by the MemWatch and closed on drop.
        let handle = unsafe { CreateMemoryResourceNotification(LowMemoryResourceNotification) }.ok()?;
        Some(MemWatch { handle })
    }

    /// Windows' low-memory signal is set now.
    fn physical_low(&self) -> bool {
        let mut state = BOOL(0);
        // SAFETY: a valid notification handle and a local out-parameter.
        unsafe { QueryMemoryResourceNotification(self.handle, &mut state) }.is_ok() && state.as_bool()
    }

    /// Is memory low now (and why)?
    pub fn low(&self) -> Option<Low> {
        if self.physical_low() {
            return Some(Low::Physical);
        }
        let (avail, total) = commit()?;
        lb_core::memory::commit_low(avail, total).then_some(Low::Commit(avail, total))
    }
}

impl Drop for MemWatch {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateMemoryResourceNotification and is closed once.
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

/// The available commit and the commit limit, bytes.
fn commit() -> Option<(u64, u64)> {
    let mut s = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: `dwLength` is set as the call requires; `s` is a local.
    unsafe { GlobalMemoryStatusEx(&mut s) }.ok()?;
    Some((s.ullAvailPageFile, s.ullTotalPageFile))
}
