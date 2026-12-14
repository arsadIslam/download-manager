use crate::DownloadError;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub(crate) struct Destination {
    pub directory: PathBuf,
    pub identity: [u8; 16],
    pub filename: std::ffi::OsString,
}

#[derive(Clone)]
pub(crate) struct StageIdentity {
    pub name: String,
    pub file: [u8; 16],
}

#[derive(Clone)]
pub(crate) struct PublicationIdentity {
    pub directory: PathBuf,
    pub token: String,
    pub file: [u8; 16],
    pub file_birth: [u8; 16],
    pub directory_birth: [u8; 16],
}

pub(crate) use platform::{Publication, bind_destination, lock_store, stage_absent, sync_staging};

pub(crate) struct Stage {
    target: platform::Target,
    file: File,
    hash: Sha256,
    named: Option<platform::Named>,
    verified_metadata: Option<std::fs::Metadata>,
    #[cfg(test)]
    pub(crate) write_delay: std::time::Duration,
}

impl Stage {
    pub(crate) fn create(path: &Path) -> Result<Self, DownloadError> {
        let (target, file) = platform::create(path)?;
        Ok(Self {
            target,
            file,
            hash: Sha256::new(),
            named: None,
            verified_metadata: None,
            #[cfg(test)]
            write_delay: std::time::Duration::ZERO,
        })
    }

    pub(crate) fn create_managed(
        destination: &Destination,
    ) -> Result<(Self, StageIdentity), DownloadError> {
        let (target, file, named, identity) = platform::create_named(destination)?;
        let mut stage = Self::named(target, file, named);
        if let Err(error) = stage.checkpoint() {
            let _ = stage.discard();
            return Err(error);
        }
        Ok((stage, identity))
    }

    fn named(target: platform::Target, file: File, named: platform::Named) -> Self {
        Self {
            target,
            file,
            named: Some(named),
            hash: Sha256::new(),
            verified_metadata: None,
            #[cfg(test)]
            write_delay: std::time::Duration::ZERO,
        }
    }

    pub(crate) fn restore(
        destination: &Destination,
        identity: &StageIdentity,
        durable: u64,
        digest: [u8; 32],
    ) -> Result<Self, DownloadError> {
        let (target, file, named) = platform::open_named(destination, identity)?;
        let mut stage = Self::named(target, file, named);
        let length = stage.file.metadata()?.len();
        if length < durable {
            return Err(DownloadError::Readback);
        }
        stage.hash = hash_prefix(&mut stage.file, durable)?;
        if stage.digest() != digest {
            return Err(DownloadError::Readback);
        }
        stage.check_named()?;
        if length > durable {
            stage.file.set_len(durable)?;
        }
        stage.checkpoint()?;
        Ok(stage)
    }

    pub(crate) fn discard(&self) -> Result<(), DownloadError> {
        if let Some(named) = &self.named {
            named.discard(&self.file)?;
        }
        Ok(())
    }

    pub(crate) fn digest(&self) -> [u8; 32] {
        self.hash.clone().finalize().into()
    }

    fn check_named(&self) -> Result<(), DownloadError> {
        if let Some(named) = &self.named {
            named.check(&self.file)?;
        }
        Ok(())
    }

    pub(crate) fn checkpoint(&mut self) -> Result<[u8; 32], DownloadError> {
        self.check_named()?;
        self.file.sync_all()?;
        if let Some(named) = &self.named {
            named.sync_directory()?;
        }
        Ok(self.digest())
    }

    pub(crate) fn write(&mut self, bytes: &[u8]) -> Result<(), DownloadError> {
        #[cfg(test)]
        std::thread::sleep(self.write_delay);
        write_chunk(&mut self.file, &mut self.hash, bytes)
    }

    pub(crate) fn publish(
        mut self,
        size: u64,
        expected: Option<[u8; 32]>,
    ) -> Result<(PathBuf, [u8; 32]), DownloadError> {
        let digest = self.verify(size, expected)?;
        let destination = self.publish_verified()?;
        Ok((destination, digest))
    }

    pub(crate) fn verify(
        &mut self,
        size: u64,
        expected: Option<[u8; 32]>,
    ) -> Result<[u8; 32], DownloadError> {
        let digest = self.checkpoint()?;
        let before = self.file.metadata()?;
        if before.len() != size {
            return Err(DownloadError::Readback);
        }
        self.file.rewind()?;
        let mut readback = Sha256::new();
        let mut buffer = [0u8; 32 * 1024];
        let mut count = 0u64;
        loop {
            let read = self.file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            count = count.checked_add(read as u64).ok_or(DownloadError::Limit)?;
            readback.update(&buffer[..read]);
        }
        let actual: [u8; 32] = readback.finalize().into();
        let after = self.file.metadata()?;
        if digest != actual
            || count != size
            || before.len() != after.len()
            || before.modified()? != after.modified()?
        {
            return Err(DownloadError::Readback);
        }
        if expected.is_some_and(|trusted| trusted != actual) {
            return Err(DownloadError::Digest);
        }
        self.verified_metadata = Some(after);
        Ok(actual)
    }

    pub(crate) fn prepare_publication(
        &self,
        size: u64,
        digest: [u8; 32],
    ) -> Result<(Publication, PublicationIdentity), DownloadError> {
        self.check_verified()?;
        self.target.prepare_publication(
            &self.file,
            self.named.as_ref().ok_or(DownloadError::Readback)?,
            size,
            digest,
        )
    }

    pub(crate) fn take_verified_metadata(&mut self) -> Result<std::fs::Metadata, DownloadError> {
        self.verified_metadata.take().ok_or(DownloadError::Readback)
    }

    pub(crate) fn discard_exact(
        destination: &Destination,
        identity: &StageIdentity,
        size: u64,
        digest: [u8; 32],
        verified: Option<&std::fs::Metadata>,
        before_unlink: impl FnOnce() -> Result<(), DownloadError>,
    ) -> Result<(), DownloadError> {
        let (_, mut file, named) = platform::open_named(destination, identity)?;
        let version = match verified {
            Some(verified) if verified.len() == size => verified.clone(),
            Some(_) => return Err(DownloadError::Readback),
            None => verify_exact(&mut file, size, digest)?,
        };
        before_unlink()?;
        if !platform::unchanged(&version, &file.metadata()?)? {
            return Err(DownloadError::Readback);
        }
        named.discard(&file)
    }

    pub(crate) fn validate_exact(
        destination: &Destination,
        identity: &StageIdentity,
        size: u64,
        digest: [u8; 32],
    ) -> Result<(), DownloadError> {
        let (_, mut file, named) = platform::open_named(destination, identity)?;
        verify_exact(&mut file, size, digest)?;
        named.check(&file)
    }

    pub(crate) fn publish_verified(&self) -> Result<PathBuf, DownloadError> {
        self.check_verified()?;
        self.target
            .publish(&self.file, u64::from(self.named.is_some()))
    }

    fn check_verified(&self) -> Result<(), DownloadError> {
        self.check_named()?;
        let prior = self
            .verified_metadata
            .as_ref()
            .ok_or(DownloadError::Readback)?;
        let actual = self.file.metadata()?;
        if prior.len() != actual.len() || prior.modified()? != actual.modified()? {
            return Err(DownloadError::Readback);
        }
        Ok(())
    }
}

fn verify_exact(
    file: &mut File,
    length: u64,
    digest: [u8; 32],
) -> Result<std::fs::Metadata, DownloadError> {
    let before = file.metadata()?;
    if !before.is_file() || before.len() != length {
        return Err(DownloadError::Readback);
    }
    file.rewind()?;
    let readback: [u8; 32] = hash_prefix(file, length)?.finalize().into();
    let after = file.metadata()?;
    if after.len() != length || !platform::unchanged(&before, &after)? || readback != digest {
        return Err(DownloadError::Readback);
    }
    Ok(after)
}

fn hash_prefix(file: &mut File, mut left: u64) -> Result<Sha256, DownloadError> {
    let mut hash = Sha256::new();
    let mut buffer = [0; 32 * 1024];
    while left > 0 {
        let amount = left.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..amount])?;
        hash.update(&buffer[..amount]);
        left -= amount as u64;
    }
    Ok(hash)
}

fn write_chunk(
    file: &mut impl Write,
    hash: &mut Sha256,
    bytes: &[u8],
) -> Result<(), DownloadError> {
    file.write_all(bytes)?;
    hash.update(bytes);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[test]
    fn partial_write_then_full_disk_preserves_error_and_prefix_hash() {
        struct LimitedWriter(usize);
        impl Write for LimitedWriter {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if self.0 == 0 {
                    return Err(io::ErrorKind::StorageFull.into());
                }
                let written = self.0.min(bytes.len());
                self.0 -= written;
                Ok(written)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut hash = Sha256::new();
        let result = write_chunk(&mut LimitedWriter(2), &mut hash, b"too large");
        assert!(
            matches!(result,Err(DownloadError::Storage(error)) if error.kind()==io::ErrorKind::StorageFull)
        );
        assert_eq!(hash.finalize(), Sha256::digest([]));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn readback_detects_same_length_modification() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/readback-must-never-publish");
        let mut stage = Stage::create(&path).unwrap();
        stage.write(b"first").unwrap();
        stage.file.rewind().unwrap();
        stage.file.write_all(b"other").unwrap();
        assert!(matches!(
            stage.publish(5, None),
            Err(DownloadError::Readback)
        ));
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod platform {
    use super::*;
    use std::ffi::{CStr, CString, OsStr};
    use std::io::{Error, ErrorKind};
    use std::mem::MaybeUninit;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};

    const CLONE_NOFOLLOW_ANY: u32 = 0x0008;
    mod managed_publication;
    pub(super) use managed_publication::unchanged;
    pub(crate) use managed_publication::{Publication, stage_absent, sync_staging};

    const STAGING_DIRECTORY: &CStr = c".download-manager-staging";
    const ACL_TYPE_EXTENDED: libc::c_uint = 0x100;

    unsafe extern "C" {
        fn acl_get_fd_np(fd: libc::c_int, acl_type: libc::c_uint) -> *mut libc::c_void;
        fn acl_free(acl: *mut libc::c_void) -> libc::c_int;
    }

    pub(super) struct Target {
        directory: File,
        name: CString,
        identity: (u64, u64),
    }

    pub(super) struct Named {
        directory: File,
        name: CString,
    }

    fn identity(metadata: &std::fs::Metadata) -> [u8; 16] {
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&metadata.dev().to_be_bytes());
        bytes[8..].copy_from_slice(&metadata.ino().to_be_bytes());
        bytes
    }

    fn open_at(
        directory: &File,
        name: &CStr,
        flags: libc::c_int,
        mode: libc::mode_t,
    ) -> Result<File, Error> {
        let descriptor = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                mode as libc::c_int,
            )
        };
        if descriptor == -1 {
            Err(Error::last_os_error())
        } else {
            Ok(unsafe { File::from_raw_fd(descriptor) })
        }
    }

    fn private(file: &File, metadata: &std::fs::Metadata) -> bool {
        if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o077 != 0 {
            return false;
        }
        let acl = unsafe { acl_get_fd_np(file.as_raw_fd(), ACL_TYPE_EXTENDED) };
        if acl.is_null() {
            Error::last_os_error().kind() == ErrorKind::NotFound
        } else {
            unsafe { acl_free(acl) };
            false
        }
    }

    pub(crate) fn lock_store(path: &Path) -> Result<(PathBuf, File), crate::manager::ManagerError> {
        use crate::manager::ManagerError;
        match std::fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => (),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => (),
            Err(error) => return Err(DownloadError::Storage(error).into()),
        }
        let directory = File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)
            .map_err(DownloadError::from)?;
        let metadata = directory.metadata().map_err(DownloadError::from)?;
        if !private(&directory, &metadata) {
            return Err(ManagerError::PrivateStore);
        }
        require_local_apfs(&directory).map_err(DownloadError::from)?;
        let lock = open_at(
            &directory,
            c"owner.lock",
            libc::O_RDWR | libc::O_CREAT | libc::O_NONBLOCK,
            0o600,
        )
        .map_err(DownloadError::from)?;
        let lock_stat = lock.metadata().map_err(DownloadError::from)?;
        if !private(&lock, &lock_stat) || !lock_stat.is_file() || lock_stat.nlink() != 1 {
            return Err(ManagerError::PrivateStore);
        }
        match lock.try_lock() {
            Ok(()) => (),
            Err(std::fs::TryLockError::WouldBlock) => return Err(ManagerError::AlreadyOpen),
            Err(std::fs::TryLockError::Error(error)) => {
                return Err(DownloadError::Storage(error).into());
            }
        }
        let db = open_at(
            &directory,
            c"queue.sqlite",
            libc::O_RDWR | libc::O_CREAT | libc::O_NONBLOCK,
            0o600,
        )
        .map_err(DownloadError::from)?;
        let db_stat = db.metadata().map_err(DownloadError::from)?;
        if !private(&db, &db_stat) || !db_stat.is_file() || db_stat.nlink() != 1 {
            return Err(ManagerError::PrivateStore);
        }
        let dir_path = directory_path(&directory).ok_or(DownloadError::DestinationUnavailable)?;
        for sidecar in [
            c"queue.sqlite-wal",
            c"queue.sqlite-shm",
            c"queue.sqlite-journal",
        ] {
            match open_at(&directory, sidecar, libc::O_RDONLY | libc::O_NONBLOCK, 0) {
                Ok(file) => {
                    let stat = file.metadata().map_err(DownloadError::from)?;
                    if !private(&file, &stat) || !stat.is_file() || stat.nlink() != 1 {
                        return Err(ManagerError::PrivateStore);
                    }
                }
                Err(error) if error.kind() == ErrorKind::NotFound => (),
                _ => return Err(ManagerError::PrivateStore),
            }
        }
        Ok((dir_path.join("queue.sqlite"), lock))
    }

    fn anonymous_file() -> Result<File, Error> {
        unsafe {
            let stream = libc::tmpfile();
            if stream.is_null() {
                return Err(Error::last_os_error());
            }
            let descriptor = libc::fcntl(libc::fileno(stream), libc::F_DUPFD_CLOEXEC, 0);
            let result = if descriptor < 0 {
                Err(Error::last_os_error())
            } else {
                Ok(File::from_raw_fd(descriptor))
            };
            libc::fclose(stream);
            result
        }
    }

    fn require_local_apfs(directory: &File) -> Result<(), Error> {
        let mut info = MaybeUninit::<libc::statfs>::uninit();
        if unsafe { libc::fstatfs(directory.as_raw_fd(), info.as_mut_ptr()) } != 0 {
            return Err(Error::last_os_error());
        }
        let info = unsafe { info.assume_init() };
        let name = info.f_fstypename.map(|byte| byte as u8);
        let filesystem = CStr::from_bytes_until_nul(&name)
            .map_err(|_| Error::new(ErrorKind::InvalidData, "invalid filesystem name"))?;
        if info.f_flags & libc::MNT_LOCAL as u32 == 0 || filesystem.to_bytes() != b"apfs" {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "destination requires local APFS",
            ));
        }
        Ok(())
    }

    fn open_destination(path: &Path) -> Result<(File, CString), DownloadError> {
        let name = path
            .file_name()
            .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "missing destination basename"))?;
        if path
            .as_os_str()
            .as_bytes()
            .rsplit(|byte| *byte == b'/')
            .next()
            != Some(name.as_bytes())
        {
            return Err(Error::new(ErrorKind::InvalidInput, "destination must name a file").into());
        }
        let name = CString::new(name.as_bytes())
            .map_err(|_| Error::new(ErrorKind::InvalidInput, "invalid destination name"))?;
        let parent = path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let directory = File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY)
            .open(parent)?;
        require_local_apfs(&directory)?;
        Ok((directory, name))
    }

    pub(crate) fn bind_destination(path: &Path) -> Result<Destination, DownloadError> {
        let (directory, name) = open_destination(path)?;
        Ok(Destination {
            directory: directory_path(&directory).ok_or(DownloadError::DestinationUnavailable)?,
            identity: identity(&directory.metadata()?),
            filename: OsStr::from_bytes(name.as_bytes()).to_owned(),
        })
    }

    pub(super) fn create(path: &Path) -> Result<(Target, File), DownloadError> {
        let (directory, name) = open_destination(path)?;
        let file = anonymous_file()?;
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || metadata.nlink() != 0
            || metadata.dev() != directory.metadata()?.dev()
        {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "requires an anonymous stage on the destination volume",
            )
            .into());
        }
        let identity = (metadata.dev(), metadata.ino());
        Ok((
            Target {
                directory,
                name,
                identity,
            },
            file,
        ))
    }

    fn managed_parent(destination: &Destination) -> Result<(File, CString), DownloadError> {
        let directory = File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&destination.directory)?;
        require_local_apfs(&directory)?;
        if identity(&directory.metadata()?) != destination.identity
            || directory_path(&directory).as_ref() != Some(&destination.directory)
        {
            return Err(DownloadError::DestinationUnavailable);
        }
        let name = CString::new(destination.filename.as_bytes())
            .map_err(|_| DownloadError::DestinationUnavailable)?;
        if name.to_bytes().is_empty()
            || name.to_bytes().contains(&b'/')
            || matches!(name.to_bytes(), b"." | b"..")
        {
            return Err(DownloadError::DestinationUnavailable);
        }
        Ok((directory, name))
    }

    fn managed_directory(
        destination: &Destination,
        create: bool,
    ) -> Result<(File, CString, File), DownloadError> {
        let (directory, name) = managed_parent(destination)?;
        if create {
            let result =
                unsafe { libc::mkdirat(directory.as_raw_fd(), STAGING_DIRECTORY.as_ptr(), 0o700) };
            if result < 0 {
                let error = Error::last_os_error();
                if error.kind() != ErrorKind::AlreadyExists {
                    return Err(error.into());
                }
            }
        }
        let staging = open_private_directory(&directory)?;
        if create {
            directory.sync_all()?;
        }
        Ok((directory, name, staging))
    }

    fn random_token() -> Result<String, DownloadError> {
        let mut random = [0u8; 16];
        // getentropy writes at most the provided buffer length.
        if unsafe { libc::getentropy(random.as_mut_ptr().cast(), random.len()) } != 0 {
            return Err(Error::last_os_error().into());
        }
        Ok(format!("{:032x}", u128::from_be_bytes(random)))
    }

    fn open_private_directory(directory: &File) -> Result<File, DownloadError> {
        let staging = open_at(
            directory,
            STAGING_DIRECTORY,
            libc::O_RDONLY | libc::O_DIRECTORY,
            0,
        )?;
        let metadata = staging.metadata()?;
        if !private(&staging, &metadata) || metadata.dev() != directory.metadata()?.dev() {
            return Err(DownloadError::Readback);
        }
        Ok(staging)
    }

    fn stage_name(stage: &StageIdentity) -> Result<CString, DownloadError> {
        let token = stage
            .name
            .strip_suffix(".part")
            .ok_or(DownloadError::Readback)?;
        validate_token(token)?;
        CString::new(stage.name.as_bytes()).map_err(|_| DownloadError::Readback)
    }

    fn validate_token(token: &str) -> Result<(), DownloadError> {
        if token.len() != 32 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(DownloadError::Readback);
        }
        Ok(())
    }

    fn named_parts(
        directory: File,
        name: CString,
        staging: File,
        stage_name: CString,
        file: File,
    ) -> Result<(Target, File, Named), DownloadError> {
        let metadata = file.metadata()?;
        if !private(&file, &metadata)
            || !metadata.is_file()
            || metadata.nlink() != 1
            || metadata.dev() != directory.metadata()?.dev()
        {
            return Err(DownloadError::Readback);
        }
        let target = Target {
            directory,
            name,
            identity: (metadata.dev(), metadata.ino()),
        };
        let named = Named {
            directory: staging,
            name: stage_name,
        };
        Ok((target, file, named))
    }

    pub(super) fn create_named(
        destination: &Destination,
    ) -> Result<(Target, File, Named, StageIdentity), DownloadError> {
        let (directory, name, staging) = managed_directory(destination, true)?;
        let filename = format!("{}.part", random_token()?);
        let stage_name = CString::new(filename.as_bytes()).map_err(|_| DownloadError::Readback)?;
        let file = open_at(
            &staging,
            &stage_name,
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
            0o600,
        )?;
        let stage_id = StageIdentity {
            name: filename,
            file: identity(&file.metadata()?),
        };
        let (target, file, named) = named_parts(directory, name, staging, stage_name, file)?;
        Ok((target, file, named, stage_id))
    }

    pub(super) fn open_named(
        destination: &Destination,
        stage_id: &StageIdentity,
    ) -> Result<(Target, File, Named), DownloadError> {
        let (directory, name, staging) = managed_directory(destination, false)?;
        let stage_name = stage_name(stage_id)?;
        let file = open_at(&staging, &stage_name, libc::O_RDWR | libc::O_NONBLOCK, 0)?;
        if identity(&file.metadata()?) != stage_id.file {
            return Err(DownloadError::Readback);
        }
        named_parts(directory, name, staging, stage_name, file)
    }

    impl Named {
        pub(super) fn check(&self, file: &File) -> Result<(), DownloadError> {
            let entry = open_at(
                &self.directory,
                &self.name,
                libc::O_RDONLY | libc::O_NONBLOCK,
                0,
            )?;
            let metadata = entry.metadata()?;
            if !private(&entry, &metadata)
                || !metadata.is_file()
                || metadata.nlink() != 1
                || identity(&metadata) != identity(&file.metadata()?)
            {
                return Err(DownloadError::Readback);
            }
            Ok(())
        }

        pub(super) fn sync_directory(&self) -> Result<(), DownloadError> {
            self.directory.sync_all()?;
            Ok(())
        }

        pub(super) fn discard(&self, file: &File) -> Result<(), DownloadError> {
            self.check(file)?;
            if unsafe { libc::unlinkat(self.directory.as_raw_fd(), self.name.as_ptr(), 0) } != 0 {
                return Err(Error::last_os_error().into());
            }
            self.sync_directory()
        }
    }

    fn directory_path(directory: &File) -> Option<PathBuf> {
        let bound = directory.metadata().ok()?;
        if bound.nlink() == 0 {
            return None;
        }
        let mut bytes = [0u8; libc::PATH_MAX as usize];
        if unsafe { libc::fcntl(directory.as_raw_fd(), libc::F_GETPATH, bytes.as_mut_ptr()) } == -1
        {
            return None;
        }
        let path = PathBuf::from(OsStr::from_bytes(
            CStr::from_bytes_until_nul(&bytes).ok()?.to_bytes(),
        ));
        if !path.is_absolute() {
            return None;
        }
        let resolved = std::fs::symlink_metadata(&path).ok()?;
        (resolved.is_dir() && (resolved.dev(), resolved.ino()) == (bound.dev(), bound.ino()))
            .then_some(path)
    }

    impl Target {
        pub(super) fn publish(&self, file: &File, links: u64) -> Result<PathBuf, DownloadError> {
            let metadata = file.metadata()?;
            if (metadata.dev(), metadata.ino()) != self.identity || metadata.nlink() != links {
                return Err(DownloadError::Readback);
            }
            directory_path(&self.directory).ok_or(DownloadError::DestinationUnavailable)?;
            let result = unsafe {
                libc::fclonefileat(
                    file.as_raw_fd(),
                    self.directory.as_raw_fd(),
                    self.name.as_ptr(),
                    CLONE_NOFOLLOW_ANY,
                )
            };
            if result == 0 {
                let directory = directory_path(&self.directory)
                    .ok_or(DownloadError::PublishedPathUnavailable)?;
                return Ok(directory.join(OsStr::from_bytes(self.name.as_bytes())));
            }
            let error = Error::last_os_error();
            if error.kind() == ErrorKind::AlreadyExists || error.raw_os_error() == Some(libc::ELOOP)
            {
                return Err(DownloadError::DestinationExists);
            }
            Err(error.into())
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::*;
    pub(super) struct Target;
    pub(super) struct Named;
    pub(super) fn unchanged(
        before: &std::fs::Metadata,
        after: &std::fs::Metadata,
    ) -> Result<bool, DownloadError> {
        Ok(before.len() == after.len() && before.modified()? == after.modified()?)
    }
    pub(crate) fn bind_destination(_: &Path) -> Result<Destination, DownloadError> {
        Err(unsupported())
    }
    pub(crate) fn lock_store(_: &Path) -> Result<(PathBuf, File), crate::manager::ManagerError> {
        Err(unsupported().into())
    }
    pub(super) fn create_named(
        _: &Destination,
    ) -> Result<(Target, File, Named, StageIdentity), DownloadError> {
        Err(unsupported())
    }
    pub(super) fn open_named(
        _: &Destination,
        _: &StageIdentity,
    ) -> Result<(Target, File, Named), DownloadError> {
        Err(unsupported())
    }
    impl Named {
        pub(super) fn check(&self, _: &File) -> Result<(), DownloadError> {
            Err(unsupported())
        }
        pub(super) fn sync_directory(&self) -> Result<(), DownloadError> {
            Err(unsupported())
        }
        pub(super) fn discard(&self, _: &File) -> Result<(), DownloadError> {
            Err(unsupported())
        }
    }
    fn unsupported() -> DownloadError {
        std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "publication adapter unavailable on this platform",
        )
        .into()
    }
    pub(super) fn create(_: &Path) -> Result<(Target, File), DownloadError> {
        Err(unsupported())
    }
    pub(crate) struct Publication;
    impl Publication {
        pub(crate) fn open(
            _: &Destination,
            _: &PublicationIdentity,
        ) -> Result<Self, DownloadError> {
            Err(unsupported())
        }
        pub(crate) fn needs_publication(&self) -> Result<bool, DownloadError> {
            Err(unsupported())
        }
        pub(crate) fn publish(&self, _: u64, _: [u8; 32]) -> Result<(), DownloadError> {
            Err(unsupported())
        }
        pub(crate) fn verify_output(
            &mut self,
            _: u64,
            _: [u8; 32],
            _: bool,
        ) -> Result<PathBuf, DownloadError> {
            Err(unsupported())
        }
        pub(crate) fn output_path(&self, _: bool) -> Result<PathBuf, DownloadError> {
            Err(unsupported())
        }
        pub(crate) fn sync(&self) -> Result<(), DownloadError> {
            Err(unsupported())
        }
        pub(crate) fn sync_cleanup(&self) -> Result<(), DownloadError> {
            Err(unsupported())
        }
        pub(crate) fn remove_anchor(&self) -> Result<(), DownloadError> {
            Err(unsupported())
        }
        pub(crate) fn discard_prepared(&self) -> Result<(), DownloadError> {
            Err(unsupported())
        }
        pub(crate) fn anchor_missing(&self) -> Result<bool, DownloadError> {
            Err(unsupported())
        }
    }
    pub(crate) fn sync_staging(_: &Destination) -> Result<(), DownloadError> {
        Err(unsupported())
    }
    pub(crate) fn stage_absent(_: &Destination, _: &StageIdentity) -> Result<bool, DownloadError> {
        Err(unsupported())
    }
    impl Target {
        pub(super) fn prepare_publication(
            &self,
            _: &File,
            _: &Named,
            _: u64,
            _: [u8; 32],
        ) -> Result<(Publication, PublicationIdentity), DownloadError> {
            Err(unsupported())
        }
        pub(super) fn publish(&self, _: &File, _: u64) -> Result<PathBuf, DownloadError> {
            Err(unsupported())
        }
    }
}
