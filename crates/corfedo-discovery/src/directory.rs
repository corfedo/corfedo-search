//! The RAM directory of a snapshot build, which also counts the files still being written.
use std::{
    io::{self, BufWriter, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tantivy::directory::{
    AntiCallToken, Directory, FileHandle, FileSlice, RamDirectory, TerminatingWrite, WatchCallback,
    WatchHandle, WritePtr,
    error::{DeleteError, OpenReadError, OpenWriteError},
};

/// Capacity of the buffer in front of each open file.
const BUFFER_BYTES: usize = 8 * 1024;

/// A [`RamDirectory`] that counts the memory of its open files. [`RamDirectory::total_mem_usage`]
/// counts flushed files only. An open file is a vector grown by doubling, so it holds up to
/// twice its written bytes until its writer drops, besides the exact copy a flush stores.
#[derive(Debug, Clone, Default)]
pub(crate) struct BuildDirectory {
    files: RamDirectory,
    /// Buffers and twice the written bytes of the open files.
    writing: Arc<AtomicUsize>,
    /// Written bytes of the open files.
    written: Arc<AtomicUsize>,
}

impl BuildDirectory {
    /// Flushed files plus what the open files hold.
    pub fn bytes(&self) -> usize {
        self.files.total_mem_usage() + self.writing.load(Ordering::Relaxed)
    }

    /// Flushed files plus the bytes written to the open files, the size the index files have
    /// once flushed.
    pub fn written_bytes(&self) -> usize {
        self.files.total_mem_usage() + self.open_written_bytes()
    }

    /// Bytes written to the open files.
    pub fn open_written_bytes(&self) -> usize {
        self.written.load(Ordering::Relaxed)
    }
}

struct CountedWriter {
    inner: Box<dyn TerminatingWrite + Send + Sync>,
    held: usize,
    writing: Arc<AtomicUsize>,
    bytes: usize,
    written: Arc<AtomicUsize>,
}

impl Write for CountedWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.held += 2 * written;
        self.writing.fetch_add(2 * written, Ordering::Relaxed);
        self.bytes += written;
        self.written.fetch_add(written, Ordering::Relaxed);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl TerminatingWrite for CountedWriter {
    fn terminate_ref(&mut self, token: AntiCallToken) -> io::Result<()> {
        self.inner.terminate_ref(token)
    }
}

impl Drop for CountedWriter {
    fn drop(&mut self) {
        self.writing.fetch_sub(self.held, Ordering::Relaxed);
        self.written.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

impl Directory for BuildDirectory {
    fn get_file_handle(&self, path: &Path) -> Result<Arc<dyn FileHandle>, OpenReadError> {
        self.files.get_file_handle(path)
    }

    fn open_read(&self, path: &Path) -> Result<FileSlice, OpenReadError> {
        self.files.open_read(path)
    }

    fn delete(&self, path: &Path) -> Result<(), DeleteError> {
        self.files.delete(path)
    }

    fn exists(&self, path: &Path) -> Result<bool, OpenReadError> {
        self.files.exists(path)
    }

    fn open_write(&self, path: &Path) -> Result<WritePtr, OpenWriteError> {
        let inner = self
            .files
            .open_write(path)?
            .into_inner()
            .map_err(|e| OpenWriteError::wrap_io_error(e.into_error(), path.to_owned()))?;
        self.writing.fetch_add(BUFFER_BYTES, Ordering::Relaxed);
        Ok(BufWriter::with_capacity(
            BUFFER_BYTES,
            Box::new(CountedWriter {
                inner,
                held: BUFFER_BYTES,
                writing: self.writing.clone(),
                bytes: 0,
                written: self.written.clone(),
            }),
        ))
    }

    fn atomic_read(&self, path: &Path) -> Result<Vec<u8>, OpenReadError> {
        self.files.atomic_read(path)
    }

    fn atomic_write(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        self.files.atomic_write(path, data)
    }

    fn sync_directory(&self) -> io::Result<()> {
        self.files.sync_directory()
    }

    fn watch(&self, callback: WatchCallback) -> tantivy::Result<WatchHandle> {
        self.files.watch(callback)
    }
}
