use crate::BackgroundExecutor;
use futures::future::BoxFuture;
use std::{fs, io, io::Read as _, path::Path};

/// Reads application resources for `img(PathBuf)` and `svg().external_path(...)`.
///
/// GPUI caches asset loads, including errors. A failed read never falls back to
/// the host filesystem. Embedded assets, HTTP requests, system fonts and native
/// platform operations do not go through this interface.
pub(crate) trait FileSystem: Send + Sync + 'static {
    /// Returns the complete file, or `io::ErrorKind::FileTooLarge` if it exceeds
    /// `limit`. Enforce the limit while reading rather than truncating the result.
    fn read<'a>(&'a self, path: &'a Path, limit: ReadLimit) -> BoxFuture<'a, io::Result<Vec<u8>>>;
}

/// Maximum size of a resource before decoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadLimit {
    /// Read the entire file without a size limit.
    Unlimited,
    /// Accept at most this many bytes, inclusive.
    Bytes(u64),
}

/// GPUI's default filesystem, which reads regular files on the background executor.
pub(crate) struct LocalFileSystem {
    executor: BackgroundExecutor,
}

impl LocalFileSystem {
    /// Creates a host filesystem for use on its own or behind a custom [`FileSystem`].
    pub(crate) fn new(executor: BackgroundExecutor) -> Self {
        Self { executor }
    }
}

impl FileSystem for LocalFileSystem {
    fn read<'a>(&'a self, path: &'a Path, limit: ReadLimit) -> BoxFuture<'a, io::Result<Vec<u8>>> {
        Box::pin(async move {
            let path = path.to_owned();
            self.executor
                .spawn(async move { read_file(&path, limit) })
                .await
        })
    }
}

fn read_file(path: &Path, limit: ReadLimit) -> io::Result<Vec<u8>> {
    // Opening a named pipe can block forever, so check the file type first.
    let metadata = fs::metadata(path)?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        ));
    }
    let ReadLimit::Bytes(max_bytes) = limit else {
        return fs::read(path);
    };
    let too_large = || {
        io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!("{} exceeds the limit of {max_bytes} bytes", path.display()),
        )
    };
    if metadata.len() > max_bytes {
        return Err(too_large());
    }

    // The file can grow after the metadata check, so cap the read too.
    read_at_most(fs::File::open(path)?, max_bytes, metadata.len() as usize)?.ok_or_else(too_large)
}

fn read_at_most(
    reader: impl io::Read,
    max_bytes: u64,
    capacity: usize,
) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::with_capacity(capacity);
    reader
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= max_bytes).then_some(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TestAppContext;

    #[crate::test]
    async fn local_file_limits(cx: &mut TestAppContext) {
        let fs = cx.update(|cx| cx.file_system().clone());
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let expected = fs::read(&path).unwrap();
        let length = expected.len() as u64;
        assert_eq!(
            fs.read(&path, ReadLimit::Unlimited).await.unwrap(),
            expected
        );
        assert_eq!(
            fs.read(&path, ReadLimit::Bytes(length)).await.unwrap(),
            expected
        );
        assert_eq!(
            fs.read(&path, ReadLimit::Bytes(length - 1))
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::FileTooLarge
        );
    }

    #[test]
    fn local_file_must_be_a_regular_file() {
        assert_eq!(
            read_file(Path::new(env!("CARGO_MANIFEST_DIR")), ReadLimit::Unlimited)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        #[cfg(unix)]
        assert_eq!(
            read_file(Path::new("/dev/zero"), ReadLimit::Bytes(16))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }

    struct UnreadableReader;

    impl io::Read for UnreadableReader {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            panic!("reader should not be read")
        }
    }

    #[test]
    fn local_read_stops_one_byte_past_the_limit() {
        let at_limit = io::Cursor::new(vec![0; 16]);
        let bytes = read_at_most(at_limit, 16, 0).expect("read should succeed");
        assert_eq!(bytes.map(|bytes| bytes.len()), Some(16));

        let over_limit = io::Cursor::new(vec![0; 17]).chain(UnreadableReader);
        let bytes = read_at_most(over_limit, 16, 0).expect("read should succeed");
        assert!(bytes.is_none());
    }
}
