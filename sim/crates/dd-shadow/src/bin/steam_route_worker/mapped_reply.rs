//! Bulk route replies stay in a pagefile-backed window. Only frame sizes and
//! acknowledgements go through the worker's metered stdout/stdin pipes.
use std::{
    ffi::{OsStr, c_void},
    io::{self, BufRead, BufWriter, Write},
    os::windows::ffi::OsStrExt,
    ptr::NonNull,
};

const WINDOW: usize = 1024 * 1024; // Same size as REPLY_WINDOW in the launcher.
const FILE_MAP_WRITE: u32 = 2;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn OpenFileMappingW(access: u32, inherit: i32, name: *const u16) -> *mut c_void;
    fn MapViewOfFile(handle: *mut c_void, access: u32, high: u32, low: u32, size: usize) -> *mut c_void;
    fn CloseHandle(handle: *mut c_void) -> i32;
    fn UnmapViewOfFile(view: *const c_void) -> i32;
}

pub(super) struct Mapping(NonNull<u8>);

impl Mapping {
    pub(super) fn open(name: &OsStr) -> io::Result<Self> {
        let wide: Vec<_> = name.encode_wide().chain(Some(0)).collect();
        // The parent created the named mapping before launching this worker.
        unsafe {
            let handle = OpenFileMappingW(FILE_MAP_WRITE, 0, wide.as_ptr());
            if handle.is_null() { return Err(io::Error::last_os_error()); }
            let view = NonNull::new(MapViewOfFile(handle, FILE_MAP_WRITE, 0, 0, WINDOW).cast())
                .ok_or_else(io::Error::last_os_error);
            CloseHandle(handle); // An open view retains the section.
            view.map(Self)
        }
    }

    pub(super) fn send(
        &mut self, reply: &serde_json::Value, output: &mut impl Write,
        input: &mut io::Lines<impl BufRead>,
    ) -> io::Result<()> {
        let mut blocks = BufWriter::with_capacity(WINDOW, Blocks { mapping: self, output, input });
        let sent = serde_json::to_writer(&mut blocks, reply).map_err(io::Error::from)
            .and_then(|()| blocks.flush());
        // Do not retry an unacknowledged frame from BufWriter's destructor.
        let _ = blocks.into_parts();
        sent?;
        // Every outstanding block was acknowledged before this end marker.
        writeln!(output, "@0")?;
        output.flush()
    }
}

impl Drop for Mapping {
    fn drop(&mut self) { unsafe { UnmapViewOfFile(self.0.as_ptr().cast()); } }
}

struct Blocks<'a, W, R> {
    mapping: &'a mut Mapping,
    output: &'a mut W,
    input: &'a mut io::Lines<R>,
}

impl<W: Write, R: BufRead> Write for Blocks<'_, W, R> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = bytes.len().min(WINDOW);
        if n == 0 { return Ok(0); }
        // The view is WINDOW bytes. The parent reads only between our flushed
        // notification and its acknowledgement, before the next write.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.mapping.0.as_ptr(), n); }
        writeln!(self.output, "@{n}")?;
        self.output.flush()?;
        match self.input.next().transpose()?.as_deref() {
            Some("+") => Ok(n),
            _ => Err(io::Error::new(io::ErrorKind::BrokenPipe, "route reply acknowledgement missing")),
        }
    }

    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}
