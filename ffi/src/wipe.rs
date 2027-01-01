//! The library's allocator (Android 0.19.1): freed memory is zeroed first.
//!
//! Secrets cross the boundary to Kotlin in UniFFI's buffers, and libraries keep scratch copies of
//! their own (serde_json for escaped strings, a `String` that grows). Those are plain `Vec`s: they
//! are freed, not wiped, and a password stayed readable in the native heap until the memory was
//! used again. Every block of up to [`WIPE_MAX`] bytes is zeroed here when it is freed, moved or
//! shrunk, whoever allocated it.
//!
//! Larger blocks (filter lists, downloads, images) are left alone when they are freed or grow:
//! no secret is that big, and zeroing them would cost time. C and C++ code (OpenVPN, SQLite) uses
//! the system allocator directly and is not covered.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{compiler_fence, Ordering};

/// Blocks up to this size are zeroed when freed.
pub(crate) const WIPE_MAX: usize = 64 * 1024;

#[global_allocator]
static ALLOC: Wiping<System> = Wiping(System);

/// Zeroes what it frees, on top of the allocator `A`.
pub(crate) struct Wiping<A>(pub(crate) A);

/// Zeroes `len` bytes at `ptr` with volatile writes: a plain `write_bytes` right before the free
/// is a dead store the compiler may drop.
///
/// # Safety
/// `ptr` is valid for writes of `len` bytes.
unsafe fn wipe(ptr: *mut u8, len: usize) {
    const WORD: usize = size_of::<usize>();
    let mut i = 0;
    // SAFETY: every write stays within `len` bytes of `ptr`; word writes start at an aligned
    // address.
    unsafe {
        while i < len && !(ptr as usize + i).is_multiple_of(WORD) {
            ptr.add(i).write_volatile(0);
            i += 1;
        }
        while i + WORD <= len {
            ptr.add(i).cast::<usize>().write_volatile(0);
            i += WORD;
        }
        while i < len {
            ptr.add(i).write_volatile(0);
            i += 1;
        }
    }
    compiler_fence(Ordering::SeqCst);
}

// SAFETY: every block comes from and goes back to `A` with the layout it was asked for; the
// contents are only written while the block is still owned here.
unsafe impl<A: GlobalAlloc> GlobalAlloc for Wiping<A> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract is `A`'s.
        unsafe { self.0.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as above.
        unsafe { self.0.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the block is `layout.size()` bytes and the caller gives it up.
        unsafe {
            if layout.size() <= WIPE_MAX {
                wipe(ptr, layout.size());
            }
            self.0.dealloc(ptr, layout);
        }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let old = layout.size();
        // SAFETY: `ptr` is a live block of `old` bytes; `new_size` is valid for its alignment
        // (the caller's contract).
        unsafe {
            if old > WIPE_MAX && new_size > WIPE_MAX {
                // Big before and after: `A` may resize it in place. What is cut off is zeroed.
                if new_size < old {
                    wipe(ptr.add(new_size), old - new_size);
                }
                return self.0.realloc(ptr, layout, new_size);
            }
            // Moved here and not by `A`, which would free the old block as it is.
            let new = self.0.alloc(Layout::from_size_align_unchecked(new_size, layout.align()));
            if !new.is_null() {
                std::ptr::copy_nonoverlapping(ptr, new, old.min(new_size));
                wipe(ptr, old);
                self.0.dealloc(ptr, layout);
            }
            new
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// What the allocator below was given back: each block's content just before its release.
    #[derive(Default)]
    struct Seen {
        freed: Vec<Vec<u8>>,
        /// Blocks handed to `realloc` with the new size, as they were at that moment.
        resized: Vec<(Vec<u8>, usize)>,
        refuse: bool,
    }

    /// Looks into a block while it is still allocated, then releases it.
    #[derive(Default)]
    struct Spy(Mutex<Seen>);

    unsafe impl GlobalAlloc for &Spy {
        unsafe fn alloc(&self, l: Layout) -> *mut u8 {
            if self.0.lock().unwrap().refuse {
                return std::ptr::null_mut();
            }
            // Zeroed, so the tests may read every byte of it.
            unsafe { System.alloc_zeroed(l) }
        }
        unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
            let content = unsafe { std::slice::from_raw_parts(p, l.size()) }.to_vec();
            self.0.lock().unwrap().freed.push(content);
            unsafe { System.dealloc(p, l) }
        }
        unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
            let content = unsafe { std::slice::from_raw_parts(p, l.size()) }.to_vec();
            self.0.lock().unwrap().resized.push((content, new));
            unsafe { System.realloc(p, l, new) }
        }
    }

    fn layout(size: usize, align: usize) -> Layout {
        Layout::from_size_align(size, align).unwrap()
    }

    /// A block of `size` bytes with no zero in it.
    unsafe fn filled(a: &Wiping<&Spy>, l: Layout) -> *mut u8 {
        unsafe {
            let p = a.alloc(l);
            for i in 0..l.size() {
                p.add(i).write(pattern(i));
            }
            p
        }
    }

    fn pattern(i: usize) -> u8 {
        (i % 251) as u8 + 1
    }

    fn zeros(b: &[u8]) -> bool {
        b.iter().all(|x| *x == 0)
    }

    #[test]
    fn a_freed_block_is_zero_before_it_is_released() {
        let spy = Spy::default();
        let a = Wiping(&spy);
        // Odd sizes and alignments: the bytes before and after the whole words too.
        for (size, align) in [(1, 1), (7, 1), (8, 8), (13, 1), (64, 16), (1000, 2), (WIPE_MAX, 8)] {
            unsafe {
                let p = filled(&a, layout(size, align));
                a.dealloc(p, layout(size, align));
            }
            let freed = spy.0.lock().unwrap().freed.pop().unwrap();
            assert_eq!(freed.len(), size);
            assert!(zeros(&freed), "{size} bytes");
        }
    }

    #[test]
    fn the_wipe_covers_exactly_the_range_it_is_given() {
        for start in 0..9 {
            for len in 0..40 {
                let mut b = [0xAAu8; 64];
                unsafe { wipe(b.as_mut_ptr().add(start), len) };
                for (i, x) in b.iter().enumerate() {
                    assert_eq!(*x == 0, (start..start + len).contains(&i), "start {start} len {len} at {i}");
                }
            }
        }
    }

    #[test]
    fn a_block_that_grows_moves_and_its_old_copy_is_wiped() {
        let spy = Spy::default();
        let a = Wiping(&spy);
        for (old, new) in [(5, 6), (100, 5000), (WIPE_MAX, WIPE_MAX + 1)] {
            unsafe {
                let p = filled(&a, layout(old, 1));
                let q = a.realloc(p, layout(old, 1), new);
                assert!((0..old).all(|i| q.add(i).read() == pattern(i)), "the content moved along");
                let seen = spy.0.lock().unwrap().freed.pop().unwrap();
                assert_eq!(seen.len(), old);
                assert!(zeros(&seen), "{old} -> {new}: the old copy");
                assert!(spy.0.lock().unwrap().resized.is_empty(), "never left to the system's realloc");
                a.dealloc(q, layout(new, 1));
                spy.0.lock().unwrap().freed.clear();
            }
        }
    }

    #[test]
    fn a_shrink_leaves_no_tail() {
        let spy = Spy::default();
        let a = Wiping(&spy);
        // Small, and a big block that becomes a small one: moved, the whole old block wiped.
        for (old, new) in [(100, 10), (WIPE_MAX, 1), (WIPE_MAX * 2, 64)] {
            unsafe {
                let p = filled(&a, layout(old, 1));
                let q = a.realloc(p, layout(old, 1), new);
                assert!((0..new).all(|i| q.add(i).read() == pattern(i)));
                let seen = spy.0.lock().unwrap().freed.pop().unwrap();
                assert_eq!(seen.len(), old);
                assert!(zeros(&seen), "{old} -> {new}");
                a.dealloc(q, layout(new, 1));
                spy.0.lock().unwrap().freed.clear();
            }
        }
        // Big before and after: resized by the system allocator, the cut-off part zeroed first.
        let (old, new) = (WIPE_MAX * 3, WIPE_MAX * 2);
        unsafe {
            let p = filled(&a, layout(old, 1));
            let q = a.realloc(p, layout(old, 1), new);
            let (seen, to) = spy.0.lock().unwrap().resized.pop().unwrap();
            assert_eq!(to, new);
            assert!((0..new).all(|i| seen[i] == pattern(i)), "what stays is untouched");
            assert!(zeros(&seen[new..]), "the tail");
            a.dealloc(q, layout(new, 1));
        }
    }

    #[test]
    fn a_failed_resize_keeps_the_old_block() {
        let spy = Spy::default();
        let a = Wiping(&spy);
        unsafe {
            let p = filled(&a, layout(100, 1));
            spy.0.lock().unwrap().refuse = true;
            assert!(a.realloc(p, layout(100, 1), 200).is_null());
            assert!((0..100).all(|i| p.add(i).read() == pattern(i)), "still the caller's, unchanged");
            assert!(spy.0.lock().unwrap().freed.is_empty());
            a.dealloc(p, layout(100, 1));
        }
    }

    #[test]
    fn big_blocks_are_released_as_they_are() {
        let spy = Spy::default();
        let a = Wiping(&spy);
        unsafe {
            let l = layout(WIPE_MAX + 1, 1);
            let p = filled(&a, l);
            a.dealloc(p, l);
        }
        assert!(!zeros(&spy.0.lock().unwrap().freed[0]), "documented: only blocks up to WIPE_MAX");
    }
}
