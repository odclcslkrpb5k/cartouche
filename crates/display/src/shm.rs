//! Frame memory shared with the X server (MIT-SHM, docs/plan.md §4.1, §4.2).
//!
//! The project's one `unsafe` exception (docs/plan.md §7): mapping a memfd segment, and handing
//! out the mapping as a byte slice. tools/check-structure fails on `unsafe` anywhere else.
//!
//! Ownership is the safety argument. A [`FrameMemory`] is the only handle to its mapping in this
//! process. The renderer owns the frame while it writes: a worker thread holds it by value and
//! gives it back through a channel, or the decode helper process (docs/plan.md §7) maps its own
//! view of the same memfd through [`FrameMemory::map`]. The viewer does not touch its own
//! mapping until the helper has said it is done, or has been killed and reaped. The server reads
//! the segment only after that, so no two parties ever write, or write and read, at once. Mapping
//! a memfd only ever yields plain memory: a peer can change its bytes but never make this
//! mapping unsound.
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
    /// The memfd behind the mapping, kept so it can be shared with the decode helper.
    fd: OwnedFd,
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
        let for_server = rustix::io::dup(&fd)?;
        Ok((Self::map(fd, len)?, for_server))
    }

    /// Maps `len` bytes of a frame memfd made by [`FrameMemory::new`], in the decode helper.
    ///
    /// # Errors
    /// [`rustix::io::Errno::INVAL`] if the memfd is not exactly `len` bytes; the system call's
    /// error if it cannot be mapped.
    pub fn map(fd: OwnedFd, len: usize) -> rustix::io::Result<Self> {
        // The size is the peer's claim; the file's is the fact. A mapping past the end of the
        // file would fault on access.
        let size = rustix::fs::fstat(&fd)?.st_size;
        if u64::try_from(size).ok() != u64::try_from(len).ok() || len == 0 {
            return Err(rustix::io::Errno::INVAL);
        }
        // SAFETY: `fd` is a memfd of exactly `len` bytes (checked above), mapped shared and
        // read-write; the kernel picks the address, so nothing else lives there.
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
        Ok(Self { ptr, len, fd })
    }

    /// A new descriptor for the same memory, to send to the decode helper.
    ///
    /// # Errors
    /// The system call's error, if the descriptor cannot be duplicated.
    pub fn share(&self) -> rustix::io::Result<OwnedFd> {
        rustix::io::dup(&self.fd)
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
    fn a_shared_descriptor_maps_the_same_bytes() {
        let (mut frame, _fd) = FrameMemory::new(4096).unwrap();
        let mut other = FrameMemory::map(frame.share().unwrap(), 4096).unwrap();
        other.bytes_mut().fill(9);
        assert!(frame.bytes_mut().iter().all(|&b| b == 9));
    }

    #[test]
    fn a_size_the_file_does_not_have_is_refused() {
        let (frame, _fd) = FrameMemory::new(4096).unwrap();
        assert!(FrameMemory::map(frame.share().unwrap(), 8192).is_err());
        assert!(FrameMemory::map(frame.share().unwrap(), 0).is_err());
    }

    #[test]
    fn a_mapping_is_zeroed_writable_and_sized() {
        let (mut frame, _fd) = FrameMemory::new(4096).unwrap();
        assert_eq!(frame.len(), 4096);
        assert!(frame.bytes_mut().iter().all(|&b| b == 0));
        frame.bytes_mut().fill(7);
        assert!(frame.bytes_mut().iter().all(|&b| b == 7));
    }
}
