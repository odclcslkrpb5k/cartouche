//! Frame memory shared with the X server (MIT-SHM, docs/plan.md §4.1, §4.2).
//!
//! The project's one `unsafe` exception (docs/plan.md §7): mapping a memfd segment, and handing
//! out the mapping as a byte slice. tools/check-structure fails on `unsafe` anywhere else.
//!
//! Ownership is the safety argument. A [`FrameMemory`] is the only handle to its mapping; the
//! worker that renders into it owns it while it writes, and gives it back (by value, through a
//! channel) before the frame is presented. The server reads the segment only after that, so no
//! two parties ever write, or write and read, at once.
#![expect(
    unsafe_code,
    reason = "mmap/munmap of the shared frame segment; the safety argument is above"
)]

use rustix::fd::OwnedFd;
use rustix::fs::{MemfdFlags, ftruncate, memfd_create};
use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};
use std::ptr::NonNull;

/// A frame's bytes, mapped from a memfd that the X server also maps.
#[derive(Debug)]
pub struct FrameMemory {
    ptr: NonNull<u8>,
    len: usize,
}

// SAFETY: the mapping is plain memory owned by this value alone; moving the owner to another
// thread moves the only access with it.
unsafe impl Send for FrameMemory {}

impl FrameMemory {
    /// A zeroed mapping of `len` bytes, and the memfd to give the server.
    ///
    /// # Errors
    /// The system call's error, if the memfd cannot be made, sized or mapped.
    pub fn new(len: usize) -> rustix::io::Result<(Self, OwnedFd)> {
        let fd = memfd_create("cartouche-frame", MemfdFlags::CLOEXEC)?;
        ftruncate(&fd, u64::try_from(len).map_err(|_e| rustix::io::Errno::INVAL)?)?;
        // SAFETY: a fresh memfd of exactly `len` bytes, mapped shared and read-write; the kernel
        // picks the address, so nothing else lives there.
        let raw = unsafe {
            mmap(
                std::ptr::null_mut(),
                len,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::SHARED,
                &fd,
                0,
            )?
        };
        let ptr = NonNull::new(raw.cast::<u8>()).ok_or(rustix::io::Errno::NOMEM)?;
        Ok((Self { ptr, len }, fd))
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The frame's bytes, for the renderer.
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: `ptr` maps `len` bytes for as long as `self` lives, and `&mut self` makes this
        // the only reference to them.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for FrameMemory {
    fn drop(&mut self) {
        // SAFETY: the region came from `mmap` with this length and is not used after drop. A
        // failed munmap leaks address space and nothing else, so its error is ignored.
        let unmapped = unsafe { munmap(self.ptr.as_ptr().cast(), self.len) };
        if unmapped.is_err() {}
    }
}

#[cfg(test)]
mod tests {
    use super::FrameMemory;

    #[test]
    fn a_mapping_is_zeroed_writable_and_sized() {
        let (mut frame, _fd) = FrameMemory::new(4096).unwrap();
        assert_eq!(frame.len(), 4096);
        assert!(frame.bytes_mut().iter().all(|&b| b == 0));
        frame.bytes_mut().fill(7);
        assert!(frame.bytes_mut().iter().all(|&b| b == 7));
    }
}
