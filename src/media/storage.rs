//! Directory-relative storage. Unix directory descriptors prevent symlink traversal.

use std::{io, path::Path};

#[cfg(unix)]
mod unix {
    use super::*;
    use std::{
        ffi::CString,
        fs::File,
        io::{Read, Seek, SeekFrom},
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::ffi::OsStrExt,
        },
        path::Component,
        sync::atomic::{AtomicU64, Ordering},
    };

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    fn name(value: &[u8]) -> io::Result<CString> {
        CString::new(value)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid file name"))
    }

    fn open_at(dir: &File, entry: &[u8], flags: i32, mode: u32) -> io::Result<File> {
        let entry = name(entry)?;
        let fd = unsafe {
            libc::openat(
                dir.as_raw_fd(),
                entry.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                mode,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // openat returned a newly owned descriptor.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    fn directory(dir: &File, entry: &[u8]) -> io::Result<File> {
        let entry_name = name(entry)?;
        let result = unsafe { libc::mkdirat(dir.as_raw_fd(), entry_name.as_ptr(), 0o700) };
        if result < 0 && io::Error::last_os_error().kind() != io::ErrorKind::AlreadyExists {
            return Err(io::Error::last_os_error());
        }
        open_at(dir, entry, libc::O_RDONLY | libc::O_DIRECTORY, 0)
    }

    fn lock(file: &File) -> io::Result<()> {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Discard an incomplete final line and position the locked file for appending.
    pub fn read_manifest(file: &mut File) -> io::Result<Vec<u8>> {
        const MAX_MANIFEST: u64 = 64 * 1024 * 1024;
        let mut bytes = Vec::new();
        (&mut *file)
            .take(MAX_MANIFEST + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_MANIFEST {
            return Err(io::Error::other("manifest exceeds size limit"));
        }
        let complete = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        bytes.truncate(complete);
        file.set_len(complete as u64)?;
        file.seek(SeekFrom::Start(complete as u64))?;
        Ok(bytes)
    }

    pub struct Storage {
        root: File,
    }

    impl Storage {
        pub fn new(path: &Path) -> io::Result<Self> {
            let start = if path.is_absolute() { "/" } else { "." };
            let mut dir = File::open(start)?;
            for component in path.components() {
                match component {
                    Component::RootDir | Component::CurDir => {}
                    Component::Normal(part) => dir = directory(&dir, part.as_bytes())?,
                    _ => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "parent traversal is forbidden",
                        ));
                    }
                }
            }
            Ok(Self { root: dir })
        }

        pub fn temporary(&self, category: &str) -> io::Result<Temporary> {
            let dir = directory(&self.root, category.as_bytes())?;
            let name = format!(
                ".partial-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            );
            let file = open_at(
                &dir,
                name.as_bytes(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
                0o600,
            )?;
            Ok(Temporary {
                dir,
                name,
                file,
                category: category.into(),
            })
        }

        pub fn manifest_new(&self) -> io::Result<File> {
            let file = open_at(
                &self.root,
                b"manifest.ndjson",
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
                0o600,
            )?;
            lock(&file)?;
            Ok(file)
        }

        pub fn manifest_resume(&self) -> io::Result<File> {
            let file = open_at(
                &self.root,
                b"manifest.ndjson",
                libc::O_RDWR | libc::O_NONBLOCK,
                0,
            )?;
            if !file.metadata()?.is_file() {
                return Err(io::Error::other("manifest is not a regular file"));
            }
            lock(&file)?;
            Ok(file)
        }

        pub fn verify(
            &self,
            category: &str,
            filename: &str,
            hash: &str,
            size: u64,
        ) -> io::Result<()> {
            let dir = open_at(
                &self.root,
                category.as_bytes(),
                libc::O_RDONLY | libc::O_DIRECTORY,
                0,
            )?;
            let mut file = open_at(
                &dir,
                filename.as_bytes(),
                libc::O_RDONLY | libc::O_NONBLOCK,
                0,
            )?;
            let metadata = file.metadata()?;
            if !metadata.is_file() || metadata.len() != size {
                return Err(io::Error::other("asset size mismatch"));
            }
            let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
            let mut buf = [0; 8192];
            let mut count = 0u64;
            loop {
                let n = file.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                count = count.saturating_add(n as u64);
                if count > size {
                    return Err(io::Error::other("asset size mismatch"));
                }
                digest.update(&buf[..n]);
            }
            if count != size || super::hex(digest.finish().as_ref()) != hash {
                return Err(io::Error::other("asset hash mismatch"));
            }
            Ok(())
        }
    }

    pub struct Temporary {
        dir: File,
        name: String,
        pub file: File,
        category: String,
    }

    impl Temporary {
        pub fn finish(self, hash: &str, extension: &str) -> io::Result<String> {
            let final_name = format!("{hash}.{extension}");
            let from = name(self.name.as_bytes())?;
            let to = name(final_name.as_bytes())?;
            self.file.sync_all()?;
            let result = unsafe {
                libc::linkat(
                    self.dir.as_raw_fd(),
                    from.as_ptr(),
                    self.dir.as_raw_fd(),
                    to.as_ptr(),
                    0,
                )
            };
            if result < 0 {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::AlreadyExists {
                    return Err(error);
                }
                let mut existing = open_at(
                    &self.dir,
                    final_name.as_bytes(),
                    libc::O_RDONLY | libc::O_NONBLOCK,
                    0,
                )?;
                if !existing.metadata()?.is_file() {
                    return Err(io::Error::other("existing asset is not a file"));
                }
                let mut context = ring::digest::Context::new(&ring::digest::SHA256);
                let mut buf = [0; 8192];
                loop {
                    let n = existing.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    context.update(&buf[..n]);
                }
                if super::hex(context.finish().as_ref()) != hash {
                    return Err(io::Error::other("existing asset hash mismatch"));
                }
            }
            self.dir.sync_all()?;
            Ok(format!("{}/{}", self.category, final_name))
        }
    }

    impl Drop for Temporary {
        fn drop(&mut self) {
            if let Ok(name) = name(self.name.as_bytes()) {
                unsafe {
                    libc::unlinkat(self.dir.as_raw_fd(), name.as_ptr(), 0);
                }
            }
        }
    }
}

#[cfg(unix)]
pub use unix::{Storage, read_manifest};

#[cfg(not(unix))]
pub struct Storage;

#[cfg(not(unix))]
impl Storage {
    pub fn new(_: &Path) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "secure media storage requires Unix",
        ))
    }
    pub fn temporary(&self, _: &str) -> io::Result<Temporary> {
        unreachable!()
    }
    pub fn manifest_resume(&self) -> io::Result<std::fs::File> {
        unreachable!()
    }
    pub fn verify(&self, _: &str, _: &str, _: &str, _: u64) -> io::Result<()> {
        unreachable!()
    }
    pub fn manifest_new(&self) -> io::Result<std::fs::File> {
        unreachable!()
    }
}

#[cfg(not(unix))]
pub struct Temporary {
    pub file: std::fs::File,
}

#[cfg(not(unix))]
impl Temporary {
    pub fn finish(self, _: &str, _: &str) -> io::Result<String> {
        unreachable!()
    }
}

pub(super) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut result = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut result, "{byte:02x}").unwrap();
    }
    result
}

#[cfg(not(unix))]
pub fn read_manifest(_: &mut std::fs::File) -> io::Result<Vec<u8>> {
    unreachable!()
}
