use crate::sync::Mutex;
use alloc::sync::Arc;
use alloc::vec::Vec;

pub const STDIN: usize = 0;
pub const STDOUT: usize = 1;
pub const STDERR: usize = 2;
pub const MAX_FDS: usize = 64;
pub const SEEK_SET: u64 = 0;
pub const SEEK_CUR: u64 = 1;
pub const SEEK_END: u64 = 2;
pub const O_RDONLY: u64 = 0;
pub const O_WRONLY: u64 = 1;
pub const O_RDWR: u64 = 2;
pub const O_CREAT: u64 = 0x40;
pub const O_TRUNC: u64 = 0x200;
const PIPE_CAPACITY: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenError {
    NoSpace,
    InvalidFlags,
    InvalidPath,
    NotFound,
    PermissionDenied,
    Io,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeekError {
    Invalid,
    Io,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadError {
    Invalid,
    WouldBlock,
    ConnectionReset,
    Io,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteError {
    NoSpace,
    Invalid,
    WouldBlock,
    BrokenPipe,
    Io,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatError {
    Invalid,
    Io,
}

pub struct FileWrite {
    path: [u8; 255],
    path_len: usize,
    contents: Vec<u8>,
}

pub struct FileRead {
    inode: u32,
    offset: u64,
    #[cfg(test)]
    test_contents: Option<Vec<u8>>,
}

/// A seekable file opened through `open` with write access; `readable` is only
/// set for `O_RDWR` handles.
pub struct File {
    path: [u8; 255],
    path_len: usize,
    inode: u32,
    offset: u64,
    readable: bool,
}

pub enum FileDescriptor {
    Stdin,
    Console,
    Socket(Arc<crate::net::Socket>),
    PipeRead(Arc<Mutex<Pipe>>),
    PipeWrite(Arc<Mutex<Pipe>>),
    FileWrite(Arc<Mutex<FileWrite>>),
    FileRead(Arc<Mutex<FileRead>>),
    File(Arc<Mutex<File>>),
}

impl Clone for FileDescriptor {
    fn clone(&self) -> Self {
        match self {
            Self::Stdin => Self::Stdin,
            Self::Console => Self::Console,
            Self::Socket(socket) => Self::Socket(socket.clone()),
            Self::PipeRead(pipe) => {
                pipe.lock().readers += 1;
                Self::PipeRead(pipe.clone())
            }
            Self::PipeWrite(pipe) => {
                pipe.lock().writers += 1;
                Self::PipeWrite(pipe.clone())
            }
            Self::FileWrite(file) => Self::FileWrite(file.clone()),
            Self::FileRead(file) => Self::FileRead(file.clone()),
            Self::File(file) => Self::File(file.clone()),
        }
    }
}

impl Drop for FileDescriptor {
    fn drop(&mut self) {
        match self {
            Self::PipeRead(pipe) => {
                let mut pipe = pipe.lock();
                pipe.readers = pipe.readers.saturating_sub(1);
            }
            Self::PipeWrite(pipe) => {
                let mut pipe = pipe.lock();
                pipe.writers = pipe.writers.saturating_sub(1);
            }
            Self::Stdin | Self::Console | Self::Socket(_) | Self::FileWrite(_) | Self::FileRead(_) | Self::File(_) => {}
        }
    }
}

pub struct Pipe {
    bytes: [u8; PIPE_CAPACITY],
    head: usize,
    length: usize,
    readers: usize,
    writers: usize,
}

impl Pipe {
    fn new() -> Self {
        Self {
            bytes: [0; PIPE_CAPACITY],
            head: 0,
            length: 0,
            readers: 0,
            writers: 1,
        }
    }

    fn read(&mut self, output: &mut [u8]) -> usize {
        let count = output.len().min(self.length);
        for slot in output.iter_mut().take(count) {
            *slot = self.bytes[self.head];
            self.head = (self.head + 1) % PIPE_CAPACITY;
            self.length -= 1;
        }
        count
    }

    fn write(&mut self, input: &[u8]) -> usize {
        let count = input.len().min(PIPE_CAPACITY - self.length);
        for byte in input.iter().take(count) {
            let tail = (self.head + self.length) % PIPE_CAPACITY;
            self.bytes[tail] = *byte;
            self.length += 1;
        }
        count
    }
}

pub fn initial_table() -> [Option<FileDescriptor>; MAX_FDS] {
    let mut table = [const { None }; MAX_FDS];
    table[STDIN] = Some(FileDescriptor::Stdin);
    table[STDOUT] = Some(FileDescriptor::Console);
    table[STDERR] = Some(FileDescriptor::Console);
    table
}

pub fn create_pipe() -> Option<(FileDescriptor, FileDescriptor)> {
    let pipe = Arc::new(Mutex::new(Pipe::new()));
    let read_end = pipe.clone();
    read_end.lock().readers = 1;
    Some((
        FileDescriptor::PipeRead(read_end),
        FileDescriptor::PipeWrite(pipe),
    ))
}

pub fn create_file_write(path: &str) -> Result<FileDescriptor, ()> {
    let path_bytes = path.as_bytes();
    if path_bytes.is_empty() || path_bytes.len() > 255 {
        return Err(());
    }
    crate::fs::ext2::write_file(path, &[]).map_err(|_| ())?;
    let mut stored_path = [0; 255];
    stored_path[..path_bytes.len()].copy_from_slice(path_bytes);
    Ok(FileDescriptor::FileWrite(Arc::new(Mutex::new(FileWrite {
        path: stored_path,
        path_len: path_bytes.len(),
        contents: Vec::new(),
    }))))
}

pub fn open_file_read(path: &str) -> Result<FileDescriptor, OpenError> {
    let inode = crate::fs::ext2::open_read_only(path).map_err(|error| match error {
        crate::fs::ext2::Ext2Error::InvalidPath => OpenError::InvalidPath,
        crate::fs::ext2::Ext2Error::NotFound => OpenError::NotFound,
        crate::fs::ext2::Ext2Error::PermissionDenied => OpenError::PermissionDenied,
        _ => OpenError::Io,
    })?;
    Ok(FileDescriptor::FileRead(Arc::new(Mutex::new(FileRead {
        inode,
        offset: 0,
        #[cfg(test)]
        test_contents: None,
    }))))
}

pub fn create_file_read(path: &str) -> Result<FileDescriptor, ()> {
    open_file_read(path).map_err(|_| ())
}

/// Reject unknown flag bits, the `O_WRONLY | O_RDWR` access combination, and
/// `O_TRUNC` without write access.
pub fn valid_open_flags(flags: u64) -> bool {
    if flags & !(O_WRONLY | O_RDWR | O_CREAT | O_TRUNC) != 0 {
        return false;
    }
    let access = flags & (O_WRONLY | O_RDWR);
    if access == O_WRONLY | O_RDWR {
        return false;
    }
    flags & O_TRUNC == 0 || access != 0
}

pub fn open(path: &str, flags: u64) -> Result<FileDescriptor, OpenError> {
    if !valid_open_flags(flags) {
        return Err(OpenError::InvalidFlags);
    }
    let path_bytes = path.as_bytes();
    if path_bytes.is_empty() || path_bytes.len() > 255 {
        return Err(OpenError::InvalidPath);
    }
    let access = flags & (O_WRONLY | O_RDWR);
    let writable = access != O_RDONLY;
    let readable = access == O_RDWR;
    let needs_read_check = access != O_WRONLY;
    let inode = match crate::fs::ext2::open_read_only_unchecked(path) {
        Ok(inode) => {
            if needs_read_check {
                crate::fs::ext2::check_read_permission(path).map_err(|error| match error {
                    crate::fs::ext2::Ext2Error::PermissionDenied => OpenError::PermissionDenied,
                    crate::fs::ext2::Ext2Error::NotFound => OpenError::NotFound,
                    crate::fs::ext2::Ext2Error::InvalidPath => OpenError::InvalidPath,
                    _ => OpenError::Io,
                })?;
            }
            if writable {
                crate::fs::ext2::check_write_permission(path).map_err(|error| match error {
                    crate::fs::ext2::Ext2Error::PermissionDenied => OpenError::PermissionDenied,
                    crate::fs::ext2::Ext2Error::NotFound => OpenError::NotFound,
                    crate::fs::ext2::Ext2Error::InvalidPath => OpenError::InvalidPath,
                    _ => OpenError::Io,
                })?;
            }
            if writable && flags & O_TRUNC != 0 {
                crate::fs::ext2::write_file(path, &[]).map_err(|error| match error {
                    crate::fs::ext2::Ext2Error::PermissionDenied => OpenError::PermissionDenied,
                    crate::fs::ext2::Ext2Error::NoSpace => OpenError::NoSpace,
                    _ => OpenError::Io,
                })?;
            }
            inode
        }
        Err(crate::fs::ext2::Ext2Error::NotFound) => {
            if flags & O_CREAT == 0 {
                return Err(OpenError::NotFound);
            }
            crate::fs::ext2::write_file(path, &[]).map_err(|error| match error {
                crate::fs::ext2::Ext2Error::NotFound => OpenError::NotFound,
                crate::fs::ext2::Ext2Error::NoSpace => OpenError::NoSpace,
                crate::fs::ext2::Ext2Error::PermissionDenied => OpenError::PermissionDenied,
                _ => OpenError::Io,
            })?;
            crate::fs::ext2::open_read_only_unchecked(path).map_err(|_| OpenError::Io)?
        }
        Err(crate::fs::ext2::Ext2Error::InvalidPath) => return Err(OpenError::InvalidPath),
        Err(crate::fs::ext2::Ext2Error::PermissionDenied) => {
            return Err(OpenError::PermissionDenied);
        }
        Err(_) => return Err(OpenError::Io),
    };
    if !writable {
        return Ok(FileDescriptor::FileRead(Arc::new(Mutex::new(FileRead {
            inode,
            offset: 0,
            #[cfg(test)]
            test_contents: None,
        }))));
    }
    let mut stored_path = [0; 255];
    stored_path[..path_bytes.len()].copy_from_slice(path_bytes);
    Ok(FileDescriptor::File(Arc::new(Mutex::new(File {
        path: stored_path,
        path_len: path_bytes.len(),
        inode,
        offset: 0,
        readable,
    }))))
}

pub fn stat(descriptor: &FileDescriptor) -> Result<(u64, u64), StatError> {
    match descriptor {
        FileDescriptor::FileRead(file) => {
            let file = file.lock();
            #[cfg(test)]
            if let Some(contents) = file.test_contents.as_ref() {
                return Ok((contents.len() as u64, crate::fs::ext2::FILE_TYPE_REGULAR));
            }
            crate::fs::ext2::stat_by_inode(file.inode).map_err(|_| StatError::Io)
        }
        FileDescriptor::File(file) => {
            let file = file.lock();
            crate::fs::ext2::stat_by_inode(file.inode).map_err(|_| StatError::Io)
        }
        FileDescriptor::FileWrite(file) => {
            let file = file.lock();
            Ok((file.contents.len() as u64, crate::fs::ext2::FILE_TYPE_REGULAR))
        }
        FileDescriptor::Stdin
        | FileDescriptor::Console
        | FileDescriptor::PipeRead(_)
        | FileDescriptor::Socket(_)
        | FileDescriptor::PipeWrite(_) => Err(StatError::Invalid),
    }
}

pub fn close(descriptor: FileDescriptor) {
    drop(descriptor);
}

#[cfg(test)]
pub(crate) fn test_file_read_descriptor(contents: Vec<u8>) -> FileDescriptor {
    FileDescriptor::FileRead(Arc::new(Mutex::new(FileRead {
        inode: 0,
        offset: 0,
        test_contents: Some(contents),
    })))
}

fn compute_seek_offset(
    current: u64,
    offset: i64,
    whence: u64,
    file_size: u64,
) -> Result<u64, SeekError> {
    let base: i128 = match whence {
        SEEK_SET => 0,
        SEEK_CUR => i128::from(current),
        SEEK_END => i128::from(file_size),
        _ => return Err(SeekError::Invalid),
    };
    let next = base + i128::from(offset);
    if next < 0 || next > i64::MAX as i128 {
        return Err(SeekError::Invalid);
    }
    Ok(next as u64)
}

pub fn seek(descriptor: &FileDescriptor, offset: i64, whence: u64) -> Result<u64, SeekError> {
    match descriptor {
        FileDescriptor::FileRead(file) => {
            let mut file = file.lock();
            #[cfg(test)]
            if let Some(contents) = file.test_contents.as_ref() {
                let next_offset =
                    compute_seek_offset(file.offset, offset, whence, contents.len() as u64)?;
                file.offset = next_offset;
                return Ok(next_offset);
            }
            let file_size = match whence {
                SEEK_SET | SEEK_CUR => 0,
                SEEK_END => {
                    crate::fs::ext2::file_size_by_inode(file.inode).map_err(|_| SeekError::Io)?
                }
                _ => return Err(SeekError::Invalid),
            };
            let next_offset = compute_seek_offset(file.offset, offset, whence, file_size)?;
            file.offset = next_offset;
            Ok(next_offset)
        }
        FileDescriptor::File(file) => {
            let mut file = file.lock();
            let file_size = match whence {
                SEEK_SET | SEEK_CUR => 0,
                SEEK_END => {
                    crate::fs::ext2::file_size_by_inode(file.inode).map_err(|_| SeekError::Io)?
                }
                _ => return Err(SeekError::Invalid),
            };
            let next_offset = compute_seek_offset(file.offset, offset, whence, file_size)?;
            file.offset = next_offset;
            Ok(next_offset)
        }
        FileDescriptor::Stdin
        | FileDescriptor::Console
        | FileDescriptor::PipeRead(_)
        | FileDescriptor::PipeWrite(_)
        | FileDescriptor::Socket(_)
        | FileDescriptor::FileWrite(_) => Err(SeekError::Invalid),
    }
}

pub fn read(descriptor: &FileDescriptor, output: &mut [u8]) -> Result<usize, ReadError> {
    match descriptor {
        FileDescriptor::Socket(socket) => socket.read(output).map_err(|error| match error {
            crate::net::Error::WouldBlock => ReadError::WouldBlock,
            crate::net::Error::BrokenPipe => ReadError::ConnectionReset,
            crate::net::Error::Invalid => ReadError::Invalid,
            _ => ReadError::Io,
        }),
        FileDescriptor::Stdin => {
            if output.is_empty() {
                return Ok(0);
            }
            let count = crate::drivers::input::read_available(output);
            if count == 0 {
                Err(ReadError::WouldBlock)
            } else {
                Ok(count)
            }
        }
        FileDescriptor::PipeRead(pipe) => {
            if output.is_empty() {
                return Ok(0);
            }
            let mut pipe = pipe.lock();
            if pipe.length == 0 && pipe.writers != 0 {
                Err(ReadError::WouldBlock)
            } else {
                Ok(pipe.read(output))
            }
        }
        FileDescriptor::FileRead(file) => {
            if output.is_empty() {
                return Ok(0);
            }
            let mut file = file.lock();
            #[cfg(test)]
            if let Some(contents) = file.test_contents.as_ref() {
                let start = usize::try_from(file.offset)
                    .unwrap_or(usize::MAX)
                    .min(contents.len());
                let remaining = &contents[start..];
                let count = output.len().min(remaining.len());
                output[..count].copy_from_slice(&remaining[..count]);
                file.offset += count as u64;
                return Ok(count);
            }
            let (count, _) = crate::fs::ext2::read_inode_at(file.inode, file.offset, output)
                .map_err(|_| ReadError::Io)?;
            file.offset = file.offset.checked_add(count as u64).ok_or(ReadError::Io)?;
            Ok(count)
        }
        FileDescriptor::File(file) => {
            if output.is_empty() {
                return Ok(0);
            }
            let mut file = file.lock();
            if !file.readable {
                return Err(ReadError::Invalid);
            }
            let (count, _) = crate::fs::ext2::read_inode_at(file.inode, file.offset, output)
                .map_err(|_| ReadError::Io)?;
            file.offset = file.offset.checked_add(count as u64).ok_or(ReadError::Io)?;
            Ok(count)
        }
        FileDescriptor::Console | FileDescriptor::PipeWrite(_) | FileDescriptor::FileWrite(_) => {
            Err(ReadError::Invalid)
        }
    }
}

pub fn write(descriptor: &FileDescriptor, input: &[u8]) -> Result<usize, WriteError> {
    write_inner(descriptor, input, None)
}

pub(crate) fn write_with_owner(
    descriptor: &FileDescriptor,
    input: &[u8],
    owner: u64,
) -> Result<usize, WriteError> {
    write_inner(descriptor, input, Some(owner))
}

fn file_write_error(error: crate::fs::ext2::Ext2Error) -> WriteError {
    match error {
        crate::fs::ext2::Ext2Error::NoSpace => WriteError::NoSpace,
        _ => WriteError::Io,
    }
}

fn write_inner(
    descriptor: &FileDescriptor,
    input: &[u8],
    owner: Option<u64>,
) -> Result<usize, WriteError> {
    match descriptor {
        FileDescriptor::Socket(socket) => socket.write(input).map_err(|error| match error {
            crate::net::Error::WouldBlock => WriteError::WouldBlock,
            crate::net::Error::BrokenPipe => WriteError::BrokenPipe,
            crate::net::Error::Invalid => WriteError::Invalid,
            _ => WriteError::Io,
        }),
        FileDescriptor::Console => {
            let owner = match owner {
                Some(owner) => owner,
                None => crate::tasking::scheduler::current_task_id()
                    .map(|task| task.get())
                    .ok_or(WriteError::Io)?,
            };
            if crate::gui::write_terminal(owner, input) {
                Ok(input.len())
            } else if !crate::framebuffer::is_initialized() {
                crate::console::serial::write_bytes(input);
                Ok(input.len())
            } else {
                Err(WriteError::Io)
            }
        }
        FileDescriptor::PipeWrite(pipe) => {
            let mut pipe = pipe.lock();
            if pipe.readers == 0 {
                Err(WriteError::BrokenPipe)
            } else {
                let count = pipe.write(input);
                if count == 0 && !input.is_empty() {
                    Err(WriteError::WouldBlock)
                } else {
                    Ok(count)
                }
            }
        }
        FileDescriptor::FileWrite(file) => {
            let mut file = file.lock();
            file.contents.extend_from_slice(input);
            let path =
                core::str::from_utf8(&file.path[..file.path_len]).map_err(|_| WriteError::Io)?;
            crate::fs::ext2::write_file(path, &file.contents).map_err(file_write_error)?;
            Ok(input.len())
        }
        FileDescriptor::File(file) => {
            let mut file = file.lock();
            let path =
                core::str::from_utf8(&file.path[..file.path_len]).map_err(|_| WriteError::Io)?;
            let start = usize::try_from(file.offset).map_err(|_| WriteError::Io)?;
            let end = start
                .checked_add(input.len())
                .and_then(|end| u64::try_from(end).ok())
                .ok_or(WriteError::Io)?;
            if start != 0
                && crate::fs::ext2::try_append_blocks(path, start, input)
                    .map_err(file_write_error)?
            {
                file.offset = end;
                return Ok(input.len());
            }
            let mut contents = crate::fs::ext2::read_file_vec(path, usize::MAX)
                .map_err(|_| WriteError::Io)?
                .unwrap_or_default();
            if end > contents.len() as u64 {
                contents.resize(start, 0);
                contents.extend_from_slice(input);
            } else {
                contents[start..end as usize].copy_from_slice(input);
            }
            crate::fs::ext2::write_file(path, &contents).map_err(file_write_error)?;
            file.offset = end;
            Ok(input.len())
        }
        FileDescriptor::Stdin | FileDescriptor::PipeRead(_) | FileDescriptor::FileRead(_) => {
            Err(WriteError::Invalid)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn open_flag_validation_rejects_unknown_bits_and_conflicting_modes() {
        assert!(valid_open_flags(O_RDONLY));
        assert!(valid_open_flags(O_WRONLY));
        assert!(valid_open_flags(O_RDWR));
        assert!(valid_open_flags(O_WRONLY | O_CREAT));
        assert!(valid_open_flags(O_RDWR | O_CREAT | O_TRUNC));
        assert!(valid_open_flags(O_RDONLY | O_CREAT));
        assert!(!valid_open_flags(O_WRONLY | O_RDWR));
        assert!(!valid_open_flags(O_RDONLY | O_TRUNC));
        assert!(!valid_open_flags(0x400));
        assert!(!valid_open_flags(u64::MAX));
    }

    #[test_case]
    fn pipe_transfers_bytes_without_blocking() {
        let (reader, writer) = create_pipe().expect("create pipe");
        assert_eq!(read(&reader, &mut [0u8; 3]), Err(ReadError::WouldBlock));
        assert_eq!(write(&writer, b"abc"), Ok(3));
        let mut output = [0u8; 4];
        assert_eq!(read(&reader, &mut output), Ok(3));
        assert_eq!(&output[..3], b"abc");
    }

    #[test_case]
    fn full_pipe_reports_would_block() {
        let (reader, writer) = create_pipe().expect("create pipe");
        let input = [b'x'; PIPE_CAPACITY];
        assert_eq!(write(&writer, &input), Ok(PIPE_CAPACITY));
        assert_eq!(write(&writer, b"x"), Err(WriteError::WouldBlock));
        drop(reader);
    }

    #[test_case]
    fn standard_descriptor_table_has_console_endpoints() {
        let table = initial_table();
        assert!(matches!(table[STDIN], Some(FileDescriptor::Stdin)));
        assert!(matches!(table[STDOUT], Some(FileDescriptor::Console)));
        assert!(matches!(table[STDERR], Some(FileDescriptor::Console)));
    }

    #[test_case]
    fn closing_pipe_endpoints_exposes_eof_and_broken_pipe() {
        let (reader, writer) = create_pipe().expect("create pipe");
        close(reader);
        assert_eq!(write(&writer, b"x"), Err(WriteError::BrokenPipe));

        let (reader, writer) = create_pipe().expect("create pipe");
        close(writer);
        assert_eq!(read(&reader, &mut [0u8; 1]), Ok(0));
    }

    #[test_case]
    fn dropping_cloned_endpoints_updates_pipe_lifetime() {
        let (reader, writer) = create_pipe().expect("create pipe");
        let inherited_writer = writer.clone();
        close(writer);
        assert_eq!(read(&reader, &mut [0u8; 1]), Err(ReadError::WouldBlock));
        drop(inherited_writer);
        assert_eq!(read(&reader, &mut [0u8; 1]), Ok(0));
    }

    #[test_case]
    fn file_read_descriptor_returns_contents_then_eof() {
        let descriptor = FileDescriptor::FileRead(Arc::new(Mutex::new(FileRead {
            inode: 0,
            offset: 0,
            test_contents: Some(b"abc".to_vec()),
        })));
        let mut output = [0; 4];
        assert_eq!(read(&descriptor, &mut output), Ok(3));
        assert_eq!(&output[..3], b"abc");
        assert_eq!(read(&descriptor, &mut output), Ok(0));
    }

    #[test_case]
    fn file_read_descriptor_supports_bounded_streaming_and_seek() {
        let data: Vec<u8> = (0..10_000usize).map(|index| (index % 251) as u8).collect();
        let descriptor = FileDescriptor::FileRead(Arc::new(Mutex::new(FileRead {
            inode: 0,
            offset: 0,
            test_contents: Some(data.clone()),
        })));
        let mut collected = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let count = read(&descriptor, &mut chunk).expect("bounded read");
            if count == 0 {
                break;
            }
            collected.extend_from_slice(&chunk[..count]);
        }
        assert_eq!(collected, data);

        assert_eq!(seek(&descriptor, 5000, SEEK_SET), Ok(5000));
        assert_eq!(seek(&descriptor, -100, SEEK_CUR), Ok(4900));
        let mut slice = [0u8; 4];
        assert_eq!(read(&descriptor, &mut slice), Ok(4));
        assert_eq!(&slice, &data[4900..4904]);

        assert_eq!(seek(&descriptor, -2, SEEK_END), Ok(9998));
        assert_eq!(read(&descriptor, &mut slice), Ok(2));
        assert_eq!(&slice[..2], &data[9998..10_000]);
        assert_eq!(read(&descriptor, &mut slice), Ok(0));

        assert_eq!(seek(&descriptor, -1, SEEK_SET), Err(SeekError::Invalid));
        assert_eq!(seek(&descriptor, 0, 99), Err(SeekError::Invalid));
        assert_eq!(
            seek(&FileDescriptor::Console, 0, SEEK_SET),
            Err(SeekError::Invalid)
        );
    }

    #[test_case]
    fn file_read_descriptor_handles_empty_reads_past_eof_seek_and_invalid_operations() {
        let first = test_file_read_descriptor(b"abcdef".to_vec());
        let second = test_file_read_descriptor(b"abcdef".to_vec());

        // Empty read does not advance offset.
        assert_eq!(read(&first, &mut []), Ok(0));
        assert_eq!(seek(&first, 0, SEEK_CUR), Ok(0));
        let mut buf = [0u8; 2];
        assert_eq!(read(&first, &mut buf), Ok(2));
        assert_eq!(&buf, b"ab");
        assert_eq!(read(&first, &mut []), Ok(0));
        assert_eq!(seek(&first, 0, SEEK_CUR), Ok(2));

        // Independent open descriptors keep independent offsets.
        assert_eq!(seek(&second, 0, SEEK_CUR), Ok(0));
        assert_eq!(read(&second, &mut buf), Ok(2));
        assert_eq!(&buf, b"ab");

        // Seeking past EOF succeeds and subsequent reads report EOF (0).
        assert_eq!(seek(&first, 10, SEEK_SET), Ok(10));
        assert_eq!(seek(&first, 0, SEEK_CUR), Ok(10));
        assert_eq!(read(&first, &mut buf), Ok(0));
        assert_eq!(seek(&first, 4, SEEK_END), Ok(10));
        assert_eq!(read(&first, &mut buf), Ok(0));

        // Overflowing i64::MAX fails cleanly without mutating offset.
        assert_eq!(seek(&first, i64::MAX, SEEK_SET), Ok(i64::MAX as u64));
        assert_eq!(seek(&first, 1, SEEK_CUR), Err(SeekError::Invalid));
        assert_eq!(seek(&first, i64::MAX, SEEK_END), Err(SeekError::Invalid));
        assert_eq!(seek(&first, 0, SEEK_CUR), Ok(i64::MAX as u64));

        // Non-seekable descriptors and writing to a read-only file descriptor fail.
        let (pipe_read, pipe_write) = create_pipe().expect("create pipe");
        assert_eq!(
            seek(&FileDescriptor::Stdin, 0, SEEK_SET),
            Err(SeekError::Invalid)
        );
        assert_eq!(seek(&pipe_read, 0, SEEK_SET), Err(SeekError::Invalid));
        assert_eq!(seek(&pipe_write, 0, SEEK_SET), Err(SeekError::Invalid));
        assert_eq!(write(&first, b"x"), Err(WriteError::Invalid));

        close(pipe_read);
        close(pipe_write);
        close(first);
        close(second);
    }
}
