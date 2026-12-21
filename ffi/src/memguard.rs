//! The memory key's guard on Android (0.39.0, `lb_core::memseal`): the key lives on its own
//! anonymous page, outside the normal heap, marked `MADV_DONTDUMP` (left out of core dumps) and
//! locked with `mlock` (never swapped out); both are best effort. A key rotation overwrites the
//! page. Unlike Windows (where the kernel keeps the key that protects it) the key is in the app's
//! own memory: root or a debuggable build can still read it from `/proc/<pid>/mem`. No Keystore
//! guard: it would need a binder call per use and still pass the key through Java buffers
//! (director decision, 2026-12-21).
#![allow(unsafe_code)]

use lb_core::memseal::{MemGuard, KEY_LEN};

/// Installs the guard (once, before anything is sealed; later calls change nothing).
pub(crate) fn install() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if let Some(g) = PageGuard::new() {
            lb_core::memseal::install(Box::new(g));
        }
    });
}

/// The marker `protect` returns: the key itself is on the page.
const MARKER: &[u8] = b"page";

struct PageGuard {
    /// The page's address (a `usize` so the guard is `Send + Sync`; it is never freed).
    addr: usize,
    lock: std::sync::Mutex<()>,
}

#[cfg(unix)]
impl PageGuard {
    fn new() -> Option<PageGuard> {
        let len = page_len();
        // SAFETY: an anonymous private mapping; the result is checked before use.
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return None;
        }
        // SAFETY: `p` is the mapping of `len` bytes made above. Failures only lose the extra
        // protection (no dump exclusion, or swappable), so they are ignored.
        unsafe {
            #[cfg(any(target_os = "linux", target_os = "android"))]
            libc::madvise(p, len, libc::MADV_DONTDUMP);
            libc::mlock(p, len);
        }
        Some(PageGuard { addr: p as usize, lock: std::sync::Mutex::new(()) })
    }

    fn page(&self) -> *mut u8 {
        self.addr as *mut u8
    }
}

#[cfg(not(unix))]
impl PageGuard {
    fn new() -> Option<PageGuard> {
        None
    }
    fn page(&self) -> *mut u8 {
        std::ptr::null_mut()
    }
}

#[cfg(unix)]
fn page_len() -> usize {
    // SAFETY: sysconf has no preconditions.
    let n = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if n > 0 {
        n as usize
    } else {
        4096
    }
}

impl MemGuard for PageGuard {
    fn name(&self) -> &'static str {
        "no-dump page"
    }

    fn protect(&self, key: &[u8; KEY_LEN]) -> Result<Vec<u8>, String> {
        let _g = self.lock.lock().map_err(|_| "poisoned".to_string())?;
        for (i, b) in key.iter().enumerate() {
            // SAFETY: the page holds at least KEY_LEN bytes and lives as long as the process.
            unsafe { std::ptr::write_volatile(self.page().add(i), *b) };
        }
        Ok(MARKER.to_vec())
    }

    fn unprotect(&self, blob: &[u8], out: &mut [u8; KEY_LEN]) -> Result<(), String> {
        if blob != MARKER {
            return Err("not this guard's blob".into());
        }
        let _g = self.lock.lock().map_err(|_| "poisoned".to_string())?;
        for (i, b) in out.iter_mut().enumerate() {
            // SAFETY: as above.
            *b = unsafe { std::ptr::read_volatile(self.page().add(i)) };
        }
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_page_holds_the_key() {
        let g = PageGuard::new().unwrap();
        let blob = g.protect(&[5u8; KEY_LEN]).unwrap();
        assert_eq!(blob, MARKER, "the key is not in the blob");
        let mut out = [0u8; KEY_LEN];
        g.unprotect(&blob, &mut out).unwrap();
        assert_eq!(out, [5u8; KEY_LEN]);
        g.protect(&[6u8; KEY_LEN]).unwrap();
        g.unprotect(&blob, &mut out).unwrap();
        assert_eq!(out, [6u8; KEY_LEN], "a rotation overwrites the page");
    }
}
