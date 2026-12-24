//! The decode helper process (docs/plan.md §7, "Panics and containment").
//!
//! The viewer starts itself again as `cartouche --decode-helper file PATH` (or `pattern WxH`) at
//! the top of `main`, so the start overlaps the X connection (M2: spawning the binary took
//! 1.6-2.3 ms). The two talk over a Unix socket pair, which is the helper's stdin:
//!
//! 1. helper → viewer: the probe result;
//! 2. viewer → helper: the plan, with the frame's memfd passed as a descriptor (`SCM_RIGHTS`);
//! 3. helper → viewer: done; the helper rendered straight into the shared frame.
//!
//! What a thread cannot contain, a process does: an allocation failure, a stack overflow, a panic
//! while unwinding, or a decoder that never returns. The helper caps its own address space and
//! dies with the viewer; the viewer gives each answer a deadline, and a helper that dies, hangs
//! or answers garbage is killed and reaped, and the image fails, not the viewer.
//!
//! Every message is a 4-byte little-endian length and a payload of at most [`MAX_MESSAGE`] bytes,
//! parsed all or nothing (BD-1): the peer is our own binary, but a corrupted helper is the case
//! this exists for.

use crate::config::Transparency;
use crate::decode::{FrameInfo, JobParams, Outcome, Probed, Source, encode_png, load, render};
use cartouche_display::FrameMemory;
use cartouche_format::{Orientation, PixelLayout, Size};
use cartouche_pipeline::{Plan, Viewport, frame_len};
use rustix::fd::OwnedFd;
use std::ffi::OsString;
use std::io::{Read as _, Write as _};
use std::os::fd::AsFd as _;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

/// The largest message either side accepts.
const MAX_MESSAGE: usize = 1 << 16;
/// How long the probe may take: headers only, so seconds are generous.
const PROBE_DEADLINE: Duration = Duration::from_secs(10);
/// How long decoding and rendering may take: a 200 MP progressive JPEG fits comfortably.
const RENDER_DEADLINE: Duration = Duration::from_secs(30);
/// The helper's address-space cap: an 800 MB raster at the 200 MP limit, its resampled copy, and
/// the decoder's own buffers fit; a decompression bomb that slips past `Limits` does not.
const ADDRESS_SPACE: u64 = 8 << 30;

/// Why the helper's answer is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HelperFailure {
    /// It exited or crashed (a closed socket).
    Died,
    /// It did not answer within the deadline.
    TimedOut,
    /// It answered something that does not parse.
    Garbled,
}

impl HelperFailure {
    /// The reason, for the title.
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::Died => "the decoder crashed",
            Self::TimedOut => "the decoder took too long",
            Self::Garbled => "the decoder failed",
        }
    }
}

// --- the codec ---------------------------------------------------------------------------------

/// A bounds-checked reader over one message.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1)?.first().copied()
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn bytes(&mut self) -> Option<Vec<u8>> {
        let n = usize::try_from(self.u32()?).ok()?;
        Some(self.take(n)?.to_vec())
    }
    fn text(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?).ok()
    }
    fn size(&mut self) -> Option<Size> {
        Size::new(self.u32()?, self.u32()?)
    }
    fn rgb(&mut self) -> Option<[u8; 3]> {
        self.take(3)?.try_into().ok()
    }
    /// Nothing may follow the last field.
    fn end<T>(self, value: T) -> Option<T> {
        self.0.is_empty().then_some(value)
    }
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_u32(out, u32::try_from(b.len()).unwrap_or(u32::MAX));
    out.extend_from_slice(b);
}

fn put_size(out: &mut Vec<u8>, s: Size) {
    put_u32(out, s.width());
    put_u32(out, s.height());
}

fn put_text(out: &mut Vec<u8>, t: Option<&str>) {
    match t {
        Some(t) => {
            out.push(1);
            put_bytes(out, t.as_bytes());
        }
        None => out.push(0),
    }
}

/// An optional text: `Ok(None)` for an absent one, `Err` for one that does not parse.
fn get_text(r: &mut Reader<'_>) -> Result<Option<String>, ()> {
    match r.u8().ok_or(())? {
        0 => Ok(None),
        1 => r.text().map(Some).ok_or(()),
        _ => Err(()),
    }
}

pub(crate) fn encode_probed(p: &Probed) -> Vec<u8> {
    let mut out = Vec::new();
    match p {
        Probed::Image { shown, animated, pixel_bytes } => {
            out.push(1);
            put_size(&mut out, *shown);
            out.push(u8::from(*animated));
            out.push(*pixel_bytes);
        }
        Probed::Failed(reason) => {
            out.push(2);
            put_bytes(&mut out, reason.as_bytes());
        }
    }
    out
}

pub(crate) fn decode_probed(b: &[u8]) -> Option<Probed> {
    let mut r = Reader(b);
    let p = match r.u8()? {
        1 => {
            let shown = r.size()?;
            let animated = match r.u8()? {
                0 => false,
                1 => true,
                _ => return None,
            };
            Probed::Image { shown, animated, pixel_bytes: r.u8()? }
        }
        2 => Probed::Failed(r.text()?),
        _ => return None,
    };
    r.end(p)
}

pub(crate) fn encode_params(p: &JobParams) -> Vec<u8> {
    let mut out = Vec::new();
    put_size(&mut out, p.plan.window);
    put_size(&mut out, p.plan.image);
    out.push(match p.layout {
        PixelLayout::Bgrx => 0,
        PixelLayout::Xrgb => 1,
    });
    out.extend_from_slice(&p.margin);
    match &p.transparency {
        Transparency::Checker => out.push(0),
        Transparency::Colour(c) => {
            out.push(1);
            out.extend_from_slice(c);
        }
        Transparency::Image(path) => {
            out.push(2);
            put_bytes(&mut out, path.as_os_str().as_bytes());
        }
    }
    out.push(u8::try_from(p.view.exif()).unwrap_or(1));
    out.push(u8::from(p.fast));
    match p.viewport {
        None => out.push(0),
        Some(v) => {
            out.push(1);
            put_size(&mut out, v.image);
            for at in [v.origin.0, v.origin.1] {
                put_u32(&mut out, i32::try_from(at).unwrap_or(0).cast_unsigned());
            }
        }
    }
    out.push(u8::from(p.tiled));
    put_frame_index(&mut out, p.frame);
    out
}

pub(crate) fn decode_params(b: &[u8]) -> Option<JobParams> {
    let mut r = Reader(b);
    let plan = Plan { window: r.size()?, image: r.size()? };
    let layout = match r.u8()? {
        0 => PixelLayout::Bgrx,
        1 => PixelLayout::Xrgb,
        _ => return None,
    };
    let margin = r.rgb()?;
    let transparency = match r.u8()? {
        0 => Transparency::Checker,
        1 => Transparency::Colour(r.rgb()?),
        2 => Transparency::Image(PathBuf::from(OsString::from_vec(r.bytes()?))),
        _ => return None,
    };
    let view = Orientation::from_exif(u16::from(r.u8()?))?;
    let fast = match r.u8()? {
        0 => false,
        1 => true,
        _ => return None,
    };
    let viewport = match r.u8()? {
        0 => None,
        1 => {
            let image = r.size()?;
            let (x, y) = (r.u32()?.cast_signed(), r.u32()?.cast_signed());
            Some(Viewport { image, origin: (i64::from(x), i64::from(y)) })
        }
        _ => return None,
    };
    let tiled = match r.u8()? {
        0 => false,
        1 => true,
        _ => return None,
    };
    let frame = get_frame_index(&mut r).ok()?;
    r.end(JobParams { plan, layout, margin, transparency, view, fast, viewport, tiled, frame })
}

/// A copy request: the tag, then the view's EXIF value.
/// For an animation, the frame showing follows as four bytes (little-endian); none for a still.
pub(crate) fn encode_png_request(view: Orientation, frame: Option<u32>) -> Vec<u8> {
    let mut out = [&b"png"[..], &[u8::try_from(view.exif()).unwrap_or(1)]].concat();
    if let Some(n) = frame {
        out.extend_from_slice(&n.to_le_bytes());
    }
    out
}

pub(crate) fn decode_png_request(b: &[u8]) -> Option<(Orientation, Option<u32>)> {
    let view = |v: u8| Orientation::from_exif(u16::from(v));
    match b {
        [b'p', b'n', b'g', v] => Some((view(*v)?, None)),
        [b'p', b'n', b'g', v, n @ ..] => {
            let frame: [u8; 4] = n.try_into().ok()?;
            Some((view(*v)?, Some(u32::from_le_bytes(frame))))
        }
        _ => None,
    }
}

pub(crate) fn encode_outcome(o: &Outcome) -> Vec<u8> {
    let mut out = Vec::new();
    put_text(&mut out, o.failed.as_deref());
    put_text(&mut out, o.note.as_deref());
    for m in o.micros {
        put_u32(&mut out, m);
    }
    out.push(u8::from(o.soft));
    match o.frame {
        None => out.push(0),
        Some(f) => {
            out.push(1);
            put_u32(&mut out, f.index);
            put_u32(&mut out, f.delay_ms);
            put_frame_index(&mut out, f.count);
            put_u32(&mut out, f.passes);
        }
    }
    out
}

/// An optional frame index or count: 0, or 1 and the value.
fn put_frame_index(out: &mut Vec<u8>, v: Option<u32>) {
    match v {
        None => out.push(0),
        Some(n) => {
            out.push(1);
            put_u32(out, n);
        }
    }
}

fn get_frame_index(r: &mut Reader<'_>) -> Result<Option<u32>, ()> {
    match r.u8().ok_or(())? {
        0 => Ok(None),
        1 => r.u32().map(Some).ok_or(()),
        _ => Err(()),
    }
}

pub(crate) fn decode_outcome(b: &[u8]) -> Option<Outcome> {
    let mut r = Reader(b);
    let failed = get_text(&mut r).ok()?;
    let note = get_text(&mut r).ok()?;
    let mut micros = [0u32; 4];
    for m in &mut micros {
        *m = r.u32()?;
    }
    let soft = match r.u8()? {
        0 => false,
        1 => true,
        _ => return None,
    };
    let frame = match r.u8()? {
        0 => None,
        1 => {
            let (index, delay_ms) = (r.u32()?, r.u32()?);
            let count = get_frame_index(&mut r).ok()?;
            Some(FrameInfo { index, delay_ms, count, passes: r.u32()? })
        }
        _ => return None,
    };
    r.end(Outcome { failed, note, micros, soft, frame })
}

// --- the transport ---------------------------------------------------------------------------

fn framed(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len().saturating_add(4));
    put_bytes(&mut out, payload);
    out
}

fn send(stream: &mut UnixStream, payload: &[u8]) -> std::io::Result<()> {
    stream.write_all(&framed(payload))
}

/// Sends `payload` with `fd` attached to its first byte.
fn send_with_fd(stream: &mut UnixStream, payload: &[u8], fd: &OwnedFd) -> std::io::Result<()> {
    use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};
    let bytes = framed(payload);
    let fds = [fd.as_fd()];
    let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !control.push(SendAncillaryMessage::ScmRights(&fds)) {
        return Err(std::io::Error::other("descriptor buffer too small"));
    }
    let sent =
        sendmsg(&*stream, &[std::io::IoSlice::new(&bytes)], &mut control, SendFlags::empty())?;
    // A stream socket may take part of it; the rest follows as plain bytes.
    stream.write_all(bytes.get(sent..).unwrap_or_default())
}

/// Fills `buf`, by `deadline` if there is one. The deadline is absolute: the time left is set
/// before every read, so a peer that trickles a byte at a time cannot stretch it (M2 review: a
/// per-read timeout let a helper sending a byte every few seconds run for ever).
fn read_all(
    stream: &mut UnixStream,
    buf: &mut [u8],
    deadline: Option<Instant>,
) -> std::io::Result<()> {
    let mut filled = 0;
    while filled < buf.len() {
        if let Some(deadline) = deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            stream.set_read_timeout(Some(left))?;
        }
        match stream.read(buf.get_mut(filled..).unwrap_or_default()) {
            Ok(0) => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => filled = filled.saturating_add(n),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn read_payload(
    stream: &mut UnixStream,
    first: &[u8],
    deadline: Option<Instant>,
) -> std::io::Result<Vec<u8>> {
    let mut header = [0u8; 4];
    let (have, need) = header.split_at_mut(first.len().min(4));
    have.copy_from_slice(first.get(..have.len()).unwrap_or_default());
    read_all(stream, need, deadline)?;
    let len = usize::try_from(u32::from_le_bytes(header)).unwrap_or(usize::MAX);
    if len > MAX_MESSAGE {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "message too long"));
    }
    let mut payload = vec![0u8; len];
    read_all(stream, &mut payload, deadline)?;
    Ok(payload)
}

/// One whole message, by `deadline`.
fn recv(stream: &mut UnixStream, deadline: Instant) -> std::io::Result<Vec<u8>> {
    read_payload(stream, &[], Some(deadline))
}

/// Receives a message and the one descriptor attached to it, by `deadline` if one is given.
fn recv_with_fd(
    stream: &mut UnixStream,
    deadline: Option<Instant>,
) -> std::io::Result<(Vec<u8>, Option<OwnedFd>)> {
    use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, recvmsg};
    if let Some(at) = deadline {
        let left = at.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        stream.set_read_timeout(Some(left))?;
    }
    let mut first = [0u8; 4];
    let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let got = recvmsg(
        &*stream,
        &mut [std::io::IoSliceMut::new(&mut first)],
        &mut control,
        RecvFlags::CMSG_CLOEXEC,
    )?;
    let mut fd = None;
    for message in control.drain() {
        if let RecvAncillaryMessage::ScmRights(fds) = message {
            // The first descriptor; any others close as the iterator drops them.
            fd = fds.into_iter().next().or(fd);
        }
    }
    if got.bytes == 0 {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    let payload = read_payload(stream, first.get(..got.bytes).unwrap_or_default(), deadline)?;
    Ok((payload, fd))
}

fn failure(e: &std::io::Error) -> HelperFailure {
    // io::ErrorKind is non-exhaustive: anything else is a helper that is gone.
    let kind = e.kind();
    if kind == std::io::ErrorKind::WouldBlock || kind == std::io::ErrorKind::TimedOut {
        HelperFailure::TimedOut
    } else if kind == std::io::ErrorKind::InvalidData {
        HelperFailure::Garbled
    } else {
        HelperFailure::Died
    }
}

// --- the viewer's side -------------------------------------------------------------------------

/// A running helper. Dropping it kills and reaps the process if it has not exited.
#[derive(Debug)]
pub(crate) struct Helper {
    /// `None` once dropped (it may then be reaped on a thread of its own).
    child: Option<Child>,
    stream: UnixStream,
    /// [`PROBE_DEADLINE`] and [`RENDER_DEADLINE`]; tests shorten them.
    deadlines: (Duration, Duration),
}

impl Helper {
    /// Starts the helper for `source` (this binary, again).
    ///
    /// # Errors
    /// The binary cannot be found or started; the viewer then decodes in a thread.
    pub(crate) fn spawn(source: &Source) -> std::io::Result<Self> {
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.arg("--decode-helper");
        match source {
            Source::File(path) => cmd.arg("file").arg(path),
            Source::Pattern(size) => {
                cmd.arg("pattern").arg(format!("{}x{}", size.width(), size.height()))
            }
            Source::Nothing => cmd.arg("nothing"),
            Source::Refused(why) => cmd.arg("refused").arg(why),
        };
        cmd.env("GLIBC_TUNABLES", tunables(std::env::var_os("GLIBC_TUNABLES")));
        Self::start(cmd)
    }

    /// Starts `cmd` as a helper, its stdin the socket. Tests start stand-ins that misbehave.
    pub(crate) fn start(mut cmd: Command) -> std::io::Result<Self> {
        let (ours, theirs) = UnixStream::pair()?;
        let child = cmd.stdin(Stdio::from(OwnedFd::from(theirs))).stdout(Stdio::null()).spawn()?;
        Ok(Self { child: Some(child), stream: ours, deadlines: (PROBE_DEADLINE, RENDER_DEADLINE) })
    }

    /// The helper's probe result.
    ///
    /// # Errors
    /// Why there is none.
    pub(crate) fn probed(&mut self) -> Result<Probed, HelperFailure> {
        let bytes =
            recv(&mut self.stream, Instant::now() + self.deadlines.0).map_err(|e| failure(&e))?;
        decode_probed(&bytes).ok_or(HelperFailure::Garbled)
    }

    /// Has the helper render `params` into `frame`. On any failure the helper is killed and
    /// reaped before this returns, so nothing writes to `frame` afterwards.
    ///
    /// # Errors
    /// Why there is no outcome.
    /// Renders through the helper. On success the helper comes back too: it has said it is
    /// done with the frame and exits by itself, so the caller reaps it after presenting rather
    /// than before (M2 review: its exit was on the critical path). On failure it is killed and
    /// reaped here, before anything is presented.
    pub(crate) fn render(
        mut self,
        params: &JobParams,
        frame: &FrameMemory,
    ) -> Result<(Outcome, Self), HelperFailure> {
        // On error `self` drops here: killed and reaped.
        self.exchange(params, frame).map(|outcome| (outcome, self))
    }

    /// The image as a PNG for the clipboard, with `view` applied (the decode stays in this
    /// helper, docs/plan.md §7).
    ///
    /// # Errors
    /// The helper died, garbled its answer, or could not encode (the reason).
    pub(crate) fn encode_png(
        &mut self,
        view: Orientation,
        frame: Option<u32>,
    ) -> Result<Vec<u8>, String> {
        /// The largest copy taken from a helper: a PNG of the largest image `Limits` allow.
        const MAX_PNG: usize = 1 << 30;
        send(&mut self.stream, &encode_png_request(view, frame)).map_err(|e| e.to_string())?;
        let deadline = Instant::now() + self.deadlines.1;
        let (bytes, fd) = recv_with_fd(&mut self.stream, Some(deadline))
            .map_err(|e| failure(&e).reason().to_owned())?;
        let garbled = || "the decode helper garbled the copy".to_owned();
        match (bytes.split_first(), fd) {
            (Some((1, len)), Some(fd)) => {
                let len = len.try_into().map(u64::from_le_bytes).map_err(|_e| garbled())?;
                let len =
                    usize::try_from(len).ok().filter(|n| *n <= MAX_PNG).ok_or_else(garbled)?;
                // Mapping checks the memfd is sealed at exactly that length.
                let mut memory = FrameMemory::map(fd, len).map_err(|_e| garbled())?;
                Ok(memory.bytes_mut().to_vec())
            }
            (Some((0, why)), None) => Err(String::from_utf8_lossy(why).into_owned()),
            _ => Err(garbled()),
        }
    }

    fn exchange(
        &mut self,
        params: &JobParams,
        frame: &FrameMemory,
    ) -> Result<Outcome, HelperFailure> {
        let fd = frame.share().map_err(|_e| HelperFailure::Died)?;
        send_with_fd(&mut self.stream, &encode_params(params), &fd)
            .map_err(|_e| HelperFailure::Died)?;
        let bytes =
            recv(&mut self.stream, Instant::now() + self.deadlines.1).map_err(|e| failure(&e))?;
        decode_outcome(&bytes).ok_or(HelperFailure::Garbled)
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else { return };
        if child.try_wait().ok().flatten().is_some() {
            return; // exited, and reaped by try_wait
        }
        // Killing can fail only if it exited meanwhile, which the reap below handles.
        drop(child.kill());
        // A killed process normally goes within microseconds. One stuck in the kernel (a hard
        // NFS mount) cannot be reaped yet; the viewer must not block on it (M2 review), so a
        // detached thread reaps it later. A process that has been sent SIGKILL never runs user
        // code again, so it cannot write to the frame meanwhile.
        for _ in 0..20 {
            if child.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(std::thread::spawn(move || drop(child.wait())));
    }
}

// --- the helper's side -------------------------------------------------------------------------

/// `cartouche --decode-helper file PATH | pattern WxH | nothing`.
fn parse_source(args: &[OsString]) -> Option<Source> {
    match args {
        [kind] if kind == "nothing" => Some(Source::Nothing),
        [kind, why] if kind == "refused" => {
            Some(Source::Refused(why.to_string_lossy().into_owned()))
        }
        [kind, path] if kind == "file" => Some(Source::File(PathBuf::from(path))),
        [kind, size] if kind == "pattern" => {
            let (w, h) = size.to_str()?.split_once('x')?;
            Some(Source::Pattern(Size::new(w.parse().ok()?, h.parse().ok()?)?))
        }
        _ => None,
    }
}

/// The helper's glibc tunables: malloc's large blocks on transparent huge pages, appended to any
/// the user set, unless they set `glibc.malloc.hugetlb` themselves (theirs is kept). On the desktop (M2 baseline,
/// n=15 each, interleaved) it took the 1080p PNG from 130 to 112 ms median and 164 to 137 ms
/// p90, and the 12 MP JPEG from 156 to 147 and 169 to 156: fewer page faults in decode and
/// resample, and no slower tail.
fn tunables(existing: Option<OsString>) -> OsString {
    // glibc's tunable that backs malloc with transparent huge pages (measured above).
    const HUGE_PAGES: &str = "glibc.malloc.hugetlb=1";
    match existing {
        Some(theirs) if theirs.to_string_lossy().contains("glibc.malloc.hugetlb") => theirs,
        Some(theirs) if !theirs.is_empty() => {
            let mut all = theirs;
            all.push(":");
            all.push(HUGE_PAGES);
            all
        }
        _ => HUGE_PAGES.into(),
    }
}

/// The frame being mapped on its own thread, then the mapping (or `None` if it failed).
enum Mapping {
    Pending(std::thread::JoinHandle<Option<FrameMemory>>),
    Ready(Option<FrameMemory>),
}

impl crate::decode::FrameSlot for Mapping {
    fn frame(&mut self) -> Option<&mut FrameMemory> {
        if let Self::Pending(_) = self
            && let Self::Pending(handle) = std::mem::replace(self, Self::Ready(None))
        {
            *self = Self::Ready(handle.join().ok().flatten());
        }
        match self {
            Self::Ready(frame) => frame.as_mut(),
            Self::Pending(_) => None,
        }
    }
}

/// The helper process's whole life. Its exit status is for diagnostics only: the viewer judges it
/// by its answers.
pub(crate) fn main(args: &[OsString]) -> ExitCode {
    use rustix::process::{Resource, Rlimit, Signal, set_parent_process_death_signal, setrlimit};
    // Die with the viewer; cap the address space. Failing either leaves a weaker helper, not a
    // broken one, so neither is fatal.
    let _dies_with_viewer = set_parent_process_death_signal(Some(Signal::KILL));
    let _address_space_capped = setrlimit(
        Resource::As,
        Rlimit { current: Some(ADDRESS_SPACE), maximum: Some(ADDRESS_SPACE) },
    );
    let Some(source) = parse_source(args) else { return ExitCode::from(2) };
    let Ok(fd) = std::io::stdin().as_fd().try_clone_to_owned() else { return ExitCode::from(3) };
    match serve(UnixStream::from(fd), &source) {
        // Answered: exit now, without freeing the file and the mapping one by one; the viewer
        // may be waiting to reap this process.
        Ok(()) => std::process::exit(0),
        Err(code) => ExitCode::from(code),
    }
}

/// The helper's side of the exchange over `stream`, for `source`: probe, answer, render into the
/// frame it is sent, answer. `Err` is an exit status for diagnostics. Separate from [`main`] so
/// the tests can run it in-process against the real [`Helper`].
fn serve(mut stream: UnixStream, source: &Source) -> Result<(), u8> {
    let (mut loaded, probed) = load(source);
    let failed_probe = matches!(probed, Probed::Failed(_));
    if send(&mut stream, &encode_probed(&probed)).is_err() || failed_probe {
        return Ok(());
    }
    // Render requests until the viewer closes its end: the first frame, then every re-render
    // (a flip, a rotation, a resize; docs/plan.md §4.5), from the raster cached in `loaded`.
    let mut first = true;
    loop {
        let Ok((bytes, fd)) = recv_with_fd(&mut stream, None) else {
            // The viewer is gone (or never asked): after the first frame, that is the end.
            return if first { Err(4) } else { Ok(()) };
        };
        // A request with no frame: the image as a PNG for the clipboard (docs/plan.md §4.8).
        let Some(fd) = fd else {
            let (view, frame) = decode_png_request(&bytes).ok_or(5u8)?;
            // The PNG in a sealed memfd of its own (megabytes: no socket message is that long),
            // its length in the answer.
            let sent = match encode_png(&mut loaded, view, frame).and_then(|png| {
                let (mut memory, fd) = FrameMemory::new(png.len()).map_err(|e| e.to_string())?;
                memory.bytes_mut().copy_from_slice(&png);
                Ok((png.len(), fd))
            }) {
                Ok((len, fd)) => {
                    let answer =
                        [&[1u8][..], &u64::try_from(len).unwrap_or(u64::MAX).to_le_bytes()]
                            .concat();
                    send_with_fd(&mut stream, &answer, &fd)
                }
                Err(reason) => send(&mut stream, &[&[0u8][..], reason.as_bytes()].concat()),
            };
            sent.map_err(|_e| 7u8)?;
            continue;
        };
        let params = decode_params(&bytes).ok_or(5u8)?;
        let len = frame_len(params.plan).ok_or(5u8)?;
        // Mapped (and its pages populated) on a thread while this one decodes: the population
        // costs milliseconds that would otherwise come before the decode (M2 measurement).
        let mut slot = Mapping::Pending(std::thread::spawn(move || FrameMemory::map(fd, len).ok()));
        let outcome = render(&mut loaded, &params, &mut slot);
        send(&mut stream, &encode_outcome(&outcome)).map_err(|_e| 7u8)?;
        first = false;
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Helper, HelperFailure, decode_outcome, decode_params, decode_probed, encode_outcome,
        encode_params, encode_probed,
    };
    use crate::config::Transparency;
    use crate::decode::{FrameInfo, JobParams, Outcome, Probed};
    use cartouche_display::FrameMemory;
    use cartouche_format::{Orientation, PixelLayout, Size};
    use cartouche_pipeline::{Plan, Viewport};
    use std::process::Command;
    use std::time::{Duration, Instant};

    fn params(transparency: Transparency) -> JobParams {
        let s = Size::new(64, 48).unwrap();
        JobParams {
            plan: Plan { window: s, image: s },
            layout: PixelLayout::Bgrx,
            margin: [1, 2, 3],
            transparency,
            view: cartouche_format::Orientation::Rotate90,
            fast: false,
            viewport: None,
            tiled: false,
            frame: None,
        }
    }

    #[test]
    fn every_message_round_trips() {
        // A zoomed view, its origin to the left of and below the window's corner.
        let mut zoomed = params(Transparency::Checker);
        zoomed.viewport =
            Some(Viewport { image: Size::new(400, 300).unwrap(), origin: (-120, 35) });
        assert_eq!(decode_params(&encode_params(&zoomed)), Some(zoomed.clone()));
        let tiled = JobParams { tiled: true, ..zoomed };
        assert_eq!(decode_params(&encode_params(&tiled)), Some(tiled));
        // A big-endian server's layout too.
        let mut xrgb = params(Transparency::Checker);
        xrgb.layout = PixelLayout::Xrgb;
        assert_eq!(decode_params(&encode_params(&xrgb)), Some(xrgb));
        for p in [
            Probed::Image { shown: Size::new(4000, 3000).unwrap(), animated: true, pixel_bytes: 9 },
            Probed::Failed("corrupt: x".into()),
        ] {
            assert_eq!(decode_probed(&encode_probed(&p)), Some(p));
        }
        for t in [
            Transparency::Checker,
            Transparency::Colour([9, 8, 7]),
            Transparency::Image("/a/b c.png".into()),
        ] {
            let p = params(t);
            assert_eq!(decode_params(&encode_params(&p)), Some(p));
        }
        for o in [
            Outcome::default(),
            Outcome {
                failed: Some("bad".into()),
                note: Some("n".into()),
                micros: [1, 2, 3, u32::MAX],
                soft: true,
                frame: Some(FrameInfo { index: 7, delay_ms: 20, count: Some(9), passes: 3 }),
            },
        ] {
            assert_eq!(decode_outcome(&encode_outcome(&o)), Some(o));
        }
    }

    #[test]
    fn truncated_padded_and_garbage_messages_are_refused() {
        let good = encode_params(&params(Transparency::Image("/x".into())));
        for cut in 0..good.len() {
            assert_eq!(decode_params(&good[..cut]), None, "cut at {cut}");
        }
        let mut padded = good.clone();
        padded.push(0);
        assert_eq!(decode_params(&padded), None);
        assert_eq!(decode_probed(&[9]), None);
        assert_eq!(decode_probed(&[1, 0, 0, 0, 0, 1, 0, 0, 0]), None, "a zero width is no size");
        assert_eq!(decode_outcome(&[2]), None);
    }

    /// A stand-in helper that runs `script` in a shell instead of answering. Like the real one it
    /// talks on its stdin (the socket), so the scripts write with `>&0`.
    /// The real helper side (`serve`) on a thread, over a socket pair, driven by the real
    /// [`Helper`]: the transport and the fd passing, without a process.
    fn in_process(source: crate::decode::Source) -> Helper {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        drop(std::thread::spawn(move || super::serve(theirs, &source)));
        Helper {
            child: None,
            stream: ours,
            deadlines: (Duration::from_secs(10), Duration::from_secs(10)),
        }
    }

    #[test]
    fn the_real_helper_side_renders_a_pattern_through_the_shared_frame() {
        let size = Size::new(64, 48).unwrap();
        let mut h = in_process(crate::decode::Source::Pattern(size));
        assert_eq!(h.probed(), Ok(Probed::Image { shown: size, animated: false, pixel_bytes: 0 }));
        let p = params(Transparency::Checker);
        let (mut frame, _fd) = FrameMemory::new(64 * 48 * 4).unwrap();
        let (outcome, _helper) = h.render(&p, &frame).unwrap();
        assert_eq!(outcome.failed, None);
        let mut want = vec![0u8; 64 * 48 * 4];
        cartouche_pipeline::render_pattern(p.plan, p.layout, p.margin, &mut want).unwrap();
        assert!(frame.bytes_mut() == want.as_slice(), "the frame holds the pattern");
    }

    #[test]
    fn the_real_helper_side_decodes_a_file_and_reports_its_phases() {
        let png = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../formats/tests/fixtures/png/rgb8.png");
        let mut h = in_process(crate::decode::Source::File(png));
        let Ok(Probed::Image { shown, .. }) = h.probed() else { panic!("the fixture probes") };
        let mut p = params(Transparency::Checker);
        p.plan = Plan { window: shown, image: shown };
        let len = usize::try_from(shown.pixels() * 4).unwrap();
        let (mut frame, _fd) = FrameMemory::new(len).unwrap();
        let (outcome, _helper) = h.render(&p, &frame).unwrap();
        assert_eq!(outcome.failed, None);
        assert!(frame.bytes_mut().iter().any(|&b| b != 0), "something was drawn");
    }

    #[test]
    fn huge_pages_are_added_to_the_users_tunables_unless_they_chose() {
        use super::tunables;
        let t = |v: Option<&str>| tunables(v.map(Into::into)).into_string().unwrap();
        assert_eq!(t(None), "glibc.malloc.hugetlb=1");
        assert_eq!(t(Some("")), "glibc.malloc.hugetlb=1");
        assert_eq!(
            t(Some("glibc.malloc.arena_max=2")),
            "glibc.malloc.arena_max=2:glibc.malloc.hugetlb=1"
        );
        assert_eq!(t(Some("glibc.malloc.hugetlb=0")), "glibc.malloc.hugetlb=0");
    }

    #[test]
    fn a_copy_is_the_full_image_as_shown_encoded_as_png() {
        // rgb8.png turned a quarter by the view: the PNG decodes (through the registry) to the
        // file's pixels turned the same way, at full size.
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../formats/tests/fixtures/png/rgb8.png");
        let mut h = in_process(crate::decode::Source::File(path.clone()));
        assert!(matches!(h.probed(), Ok(Probed::Image { .. })));
        let png = h.encode_png(Orientation::Rotate90, None).unwrap();
        let read = |bytes: &[u8]| {
            let format = cartouche_formats::sniff(bytes).unwrap();
            let info = format.probe(bytes, cartouche_format::Limits::default()).unwrap();
            format.decode(bytes, &info, info.stored, cartouche_format::Limits::default()).unwrap()
        };
        let original = read(&std::fs::read(&path).unwrap());
        let want = cartouche_pipeline::orient(&original, Orientation::Rotate90).unwrap();
        assert_eq!(read(&png), want);
        assert_eq!(
            super::decode_png_request(&super::encode_png_request(Orientation::Rotate270, None)),
            Some((Orientation::Rotate270, None))
        );
        assert_eq!(
            super::decode_png_request(&super::encode_png_request(
                Orientation::Identity,
                Some(70_000)
            )),
            Some((Orientation::Identity, Some(70_000)))
        );
        assert_eq!(super::decode_png_request(b"png"), None);
    }

    #[test]
    fn a_copy_of_an_animation_is_the_frame_showing() {
        // Frame 2 of the disposal GIF, as ImageMagick composes it (the fixture's reference); a
        // transparent pixel's colour is not compared.
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../formats/tests/fixtures/anim");
        let mut h = in_process(crate::decode::Source::File(dir.join("disposal.gif")));
        assert!(matches!(h.probed(), Ok(Probed::Image { animated: true, .. })));
        let png = h.encode_png(Orientation::Identity, Some(2)).unwrap();
        let format = cartouche_formats::sniff(&png).unwrap();
        let info = format.probe(&png, cartouche_format::Limits::default()).unwrap();
        let got =
            format.decode(&png, &info, info.stored, cartouche_format::Limits::default()).unwrap();
        let pam = std::fs::read(dir.join("disposal.f2.pam")).unwrap();
        let body = &pam[pam.windows(7).position(|w| w == b"ENDHDR\n").unwrap() + 7..];
        assert_eq!(got.pixels.len(), body.len());
        let same = got
            .pixels
            .chunks(4)
            .zip(body.chunks(4))
            .all(|(p, q)| p == q || (p[3] == 0 && q[3] == 0));
        assert!(same, "the copy is not frame 2");
    }

    #[test]
    fn the_helper_renders_again_from_its_cache_for_a_new_view() {
        // rgb8.png, then the same file turned a quarter: the second render reuses the decoded
        // raster (no decode time) and lands every pixel where the rotation says.
        let png = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../formats/tests/fixtures/png/rgb8.png");
        let mut h = in_process(crate::decode::Source::File(png));
        let Ok(Probed::Image { shown, .. }) = h.probed() else { panic!("the fixture probes") };
        let render = |h: Helper, view: Orientation, window: Size| {
            let mut p = params(Transparency::Checker);
            p.view = view;
            p.plan = Plan { window, image: window };
            let len = usize::try_from(window.pixels() * 4).unwrap();
            let (mut frame, _fd) = FrameMemory::new(len).unwrap();
            let (outcome, h) = h.render(&p, &frame).unwrap();
            assert_eq!(outcome.failed, None);
            (frame.bytes_mut().to_vec(), outcome, h)
        };
        let (upright, first, h) = render(h, Orientation::Identity, shown);
        assert!(first.micros[0] > 0, "the first render decodes");
        let turned_size = shown.transposed();
        let (turned, second, _h) = render(h, Orientation::Rotate90, turned_size);
        assert_eq!(second.micros[0], 0, "the second render reuses the cached raster");
        let (w, h) = (shown.width(), shown.height());
        for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w / 2, h / 3)] {
            let (tx, ty) = Orientation::Rotate90.map_pixel(shown, x, y).unwrap();
            let a = usize::try_from((y * w + x) * 4).unwrap();
            let b = usize::try_from((ty * turned_size.width() + tx) * 4).unwrap();
            assert_eq!(upright[a..a + 3], turned[b..b + 3], "pixel {x},{y}");
        }
    }

    #[test]
    fn a_drag_step_draws_soft_from_the_cache_and_the_next_render_sharpens() {
        // A JPEG first drawn tiny (decoded at 1/8), then at full size: a fast render (a drag
        // step) reuses the small raster and says so; a normal one decodes again (owner, §11).
        let jpeg = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../formats/tests/fixtures/jpeg/baseline-444.jpg");
        let mut h = in_process(crate::decode::Source::File(jpeg));
        let Ok(Probed::Image { shown, .. }) = h.probed() else { panic!("the fixture probes") };
        let render = |h: Helper, window: Size, fast: bool| {
            let mut p = params(Transparency::Checker);
            (p.view, p.fast) = (Orientation::Identity, fast);
            p.plan = Plan { window, image: window };
            let len = usize::try_from(window.pixels() * 4).unwrap();
            let (frame, _fd) = FrameMemory::new(len).unwrap();
            let (outcome, h) = h.render(&p, &frame).unwrap();
            assert_eq!(outcome.failed, None);
            (outcome, h)
        };
        let tiny = Size::new(shown.width().div_ceil(8), shown.height().div_ceil(8)).unwrap();
        let (first, h) = render(h, tiny, false);
        assert!(first.micros[0] > 0 && !first.soft);
        let (drag, h) = render(h, shown, true);
        assert!(drag.soft, "drawn from a raster smaller than the target");
        assert_eq!(drag.micros[0], 0, "no decode during a drag step");
        let (settled, _h) = render(h, shown, false);
        assert!(!settled.soft && settled.micros[0] > 0, "the next render decodes, sharp");
    }

    #[test]
    fn helper_arguments_name_a_file_or_a_pattern() {
        use super::parse_source;
        use crate::decode::Source;
        let args = |a: &[&str]| a.iter().map(std::ffi::OsString::from).collect::<Vec<_>>();
        assert!(
            matches!(parse_source(&args(&["file", "/x.png"])), Some(Source::File(p)) if p == std::path::Path::new("/x.png"))
        );
        assert!(
            matches!(parse_source(&args(&["pattern", "3x4"])), Some(Source::Pattern(s)) if s == Size::new(3, 4).unwrap())
        );
        assert!(parse_source(&args(&["pattern", "3by4"])).is_none());
        assert!(parse_source(&args(&["files", "/x.png"])).is_none());
        assert!(parse_source(&args(&["other", "3x4"])).is_none(), "only `pattern` takes a size");
        assert!(parse_source(&args(&["file"])).is_none());
    }

    fn stand_in(script: &str) -> Helper {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg(script);
        Helper::start(cmd).unwrap()
    }

    #[test]
    fn a_helper_that_aborts_is_a_failed_image_not_a_crash() {
        let mut h = stand_in("kill -ABRT $$");
        assert_eq!(h.probed(), Err(HelperFailure::Died));
    }

    #[test]
    fn a_helper_that_hangs_is_killed_at_its_deadline() {
        let mut h = stand_in("exec sleep 30");
        h.deadlines =
            (std::time::Duration::from_millis(200), std::time::Duration::from_millis(200));
        let started = std::time::Instant::now();
        assert_eq!(h.probed(), Err(HelperFailure::TimedOut));
        let pid = h.child.as_ref().unwrap().id();
        drop(h);
        // The deadline held, and dropping killed and reaped the stand-in at once: its process
        // is gone, not merely detached to a reaping thread (dropping no longer blocks).
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert!(
            !std::path::Path::new(&format!("/proc/{pid}")).exists(),
            "the helper still exists after it was dropped"
        );
    }

    #[test]
    fn a_helper_that_trickles_bytes_is_still_stopped_at_its_deadline() {
        // A length of 2^24 (too long, but read a byte at a time first), one byte every 100 ms:
        // every read succeeds, and the answer never completes within the 400 ms deadline.
        let mut h = stand_in(
            "for b in 1 2 3; do printf '\\000' >&0; sleep 0.1; done; printf '\\001' >&0; exec sleep 30",
        );
        h.deadlines = (Duration::from_millis(250), Duration::from_millis(250));
        let started = Instant::now();
        assert!(h.probed().is_err());
        drop(h);
        assert!(started.elapsed() < Duration::from_secs(3), "the deadline is absolute");
    }

    #[test]
    fn a_helper_that_answers_garbage_is_refused() {
        // A length of 3, then three bytes that are no probe result.
        let mut h = stand_in("printf '\\003\\000\\000\\000xyz' >&0; exec sleep 5");
        assert_eq!(h.probed(), Err(HelperFailure::Garbled));
    }

    #[test]
    fn a_helper_that_dies_mid_render_leaves_the_viewer_standing() {
        // A valid probe answer (an image of 64x48), then exit before rendering.
        let mut h = stand_in(
            "printf '\\013\\000\\000\\000\\001\\100\\000\\000\\000\\060\\000\\000\\000\\000\\011' >&0; exit 0",
        );
        assert_eq!(
            h.probed(),
            Ok(Probed::Image {
                shown: Size::new(64, 48).unwrap(),
                animated: false,
                pixel_bytes: 9
            })
        );
        let (frame, _fd) = FrameMemory::new(64 * 48 * 4).unwrap();
        assert_eq!(
            h.render(&params(Transparency::Checker), &frame).err(),
            Some(HelperFailure::Died)
        );
    }
}
