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
//! the segment only after that, so no two parties ever write, or write and read, at once.
//!
//! A peer holding the memfd can change its bytes, which are plain memory, but not its size: every
//! frame memfd is sealed against shrinking and growing at creation (`F_SEAL_SHRINK`, `GROW`,
//! `SEAL`), and [`FrameMemory::map`] refuses one without those seals. Without them, a compromised
//! helper could `ftruncate` the memfd and turn the viewer's next access into a SIGBUS (M2 review).
#![expect(
    unsafe_code,
    reason = "mmap/munmap of the shared frame segment; the safety argument is above"
)]

use rustix::fd::OwnedFd;
use rustix::fs::{
    MemfdFlags, SealFlags, fcntl_add_seals, fcntl_get_seals, ftruncate, memfd_create,
};
use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};
use std::ptr::NonNull;

/// The seals every frame memfd carries: fixed size, and no further seals (so none can be removed
/// or added to turn it writable-only or similar).
const REQUIRED_SEALS: SealFlags = SealFlags::SHRINK.union(SealFlags::GROW).union(SealFlags::SEAL);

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
        let fd = memfd_create("cartouche-frame", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?;
        ftruncate(&fd, u64::try_from(len).map_err(|_e| rustix::io::Errno::INVAL)?)?;
        // Sealed at its size: no holder of the memfd (the helper, the server) can shrink it
        // under a mapping, which would make the next access a SIGBUS (M2 review).
        fcntl_add_seals(&fd, REQUIRED_SEALS)?;
        let for_server = rustix::io::dup(&fd)?;
        // The viewer writes its own view only on failure: no page tables built up front.
        Ok((Self::map_with(fd, len, MapFlags::SHARED)?, for_server))
    }

    /// Maps `len` bytes of a frame memfd made by [`FrameMemory::new`], in the decode helper.
    ///
    /// # Errors
    /// [`rustix::io::Errno::INVAL`] if the memfd is not exactly `len` bytes; the system call's
    /// error if it cannot be mapped.
    /// The page tables are built at once (`MAP_POPULATE`): the renderer writes every byte, and
    /// one pass in the kernel is cheaper than a fault per page (M2 measurement: the write of a
    /// 1860x1046 frame went from 6 ms to 3.3 ms). The helper maps on a thread of its own while it
    /// decodes, so the population is off the critical path.
    pub fn map(fd: OwnedFd, len: usize) -> rustix::io::Result<Self> {
        Self::map_with(fd, len, MapFlags::SHARED | MapFlags::POPULATE)
    }

    fn map_with(fd: OwnedFd, len: usize, flags: MapFlags) -> rustix::io::Result<Self> {
        // The size is the peer's claim; the file's is the fact. A mapping past the end of the
        // file would fault on access.
        let size = rustix::fs::fstat(&fd)?.st_size;
        if u64::try_from(size).ok() != u64::try_from(len).ok() || len == 0 {
            return Err(rustix::io::Errno::INVAL);
        }
        // Only a memfd sealed at this size is mapped: then no one can shrink it later.
        if !fcntl_get_seals(&fd)?.contains(REQUIRED_SEALS) {
            return Err(rustix::io::Errno::PERM);
        }
        // SAFETY: `fd` is a memfd of exactly `len` bytes (checked above), mapped shared and
        // read-write (with or without MAP_POPULATE, which only builds page tables early); the
        // kernel picks the address, so nothing else lives there.
        let raw = unsafe {
            mmap(std::ptr::null_mut(), len, ProtFlags::READ | ProtFlags::WRITE, flags, &fd, 0)?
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
    fn frames_are_sealed_against_resizing_and_unsealed_memfds_are_refused() {
        use rustix::fs::{MemfdFlags, SealFlags, fcntl_get_seals, ftruncate, memfd_create};
        let (frame, _fd) = FrameMemory::new(4096).unwrap();
        let shared = frame.share().unwrap();
        assert!(fcntl_get_seals(&shared).unwrap().contains(SealFlags::SHRINK | SealFlags::GROW));
        assert!(ftruncate(&shared, 0).is_err(), "a sealed frame cannot be shrunk");
        let bare = memfd_create("unsealed", MemfdFlags::CLOEXEC).unwrap();
        ftruncate(&bare, 4096).unwrap();
        assert!(FrameMemory::map(bare, 4096).is_err(), "an unsealed memfd is not mapped");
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
