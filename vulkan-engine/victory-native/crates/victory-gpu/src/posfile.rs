//! Windows' positioned file reads and writes on other systems.

/// Windows' positioned file reads and writes (`std::os::windows::fs::FileExt`),
/// elsewhere: `pread`/`pwrite`, which leave the file's position alone (no
/// caller here depends on it).
#[allow(dead_code)]
pub(crate) trait FileExt {
    fn seek_read(&self, to: &mut [u8], at: u64) -> std::io::Result<usize>;
    fn seek_write(&self, bytes: &[u8], at: u64) -> std::io::Result<usize>;
}

impl FileExt for std::fs::File {
    fn seek_read(&self, to: &mut [u8], at: u64) -> std::io::Result<usize> {
        std::os::unix::fs::FileExt::read_at(self, to, at)
    }
    fn seek_write(&self, bytes: &[u8], at: u64) -> std::io::Result<usize> {
        std::os::unix::fs::FileExt::write_at(self, bytes, at)
    }
}
