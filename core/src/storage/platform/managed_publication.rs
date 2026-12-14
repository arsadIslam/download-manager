use super::*;

const RENAME_NOFOLLOW_ANY: u32 = 0x0000_0010;

pub(crate) struct Publication {
    directory: File,
    staging: File,
    destination: CString,
    anchor: CString,
    ready: CString,
    identity: [u8; 16],
    birth: [u8; 16],
    verified: Option<std::fs::Metadata>,
}

fn birth(metadata: &std::fs::Metadata) -> Result<[u8; 16], DownloadError> {
    let created = metadata
        .created()?
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| DownloadError::Readback)?;
    Ok(created.as_nanos().to_be_bytes())
}

pub(in super::super) fn unchanged(
    before: &std::fs::Metadata,
    after: &std::fs::Metadata,
) -> Result<bool, DownloadError> {
    Ok(before.len() == after.len()
        && before.modified()? == after.modified()?
        && before.ctime() == after.ctime()
        && before.ctime_nsec() == after.ctime_nsec())
}

fn names(token: &str) -> Result<(CString, CString), DownloadError> {
    validate_token(token)?;
    let name =
        |suffix| CString::new(format!("{token}.{suffix}")).map_err(|_| DownloadError::Readback);
    Ok((name("anchor")?, name("ready")?))
}

fn optional_entry(directory: &File, name: &CStr) -> Result<Option<File>, DownloadError> {
    match open_at(directory, name, libc::O_RDONLY | libc::O_NONBLOCK, 0) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn unlink(directory: &File, name: &CStr) -> Result<(), DownloadError> {
    // The parent descriptor and NUL-terminated basename remain live for the call.
    if unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) } != 0 {
        return Err(Error::last_os_error().into());
    }
    Ok(())
}

fn sync_file(file: &File) -> Result<(), DownloadError> {
    file.sync_all()?;
    // This fcntl command takes no pointer and operates on a live regular-file descriptor.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_FULLFSYNC, 0) } == -1 {
        let error = Error::last_os_error();
        if !matches!(error.raw_os_error(), Some(libc::ENOTSUP | libc::EINVAL)) {
            return Err(error.into());
        }
    }
    Ok(())
}

pub(crate) fn stage_absent(
    destination: &Destination,
    stage: &StageIdentity,
) -> Result<bool, DownloadError> {
    let (directory, _) = managed_parent(destination)?;
    let staging = open_private_directory(&directory)?;
    Ok(optional_entry(&staging, &stage_name(stage)?)?.is_none())
}

pub(crate) fn sync_staging(destination: &Destination) -> Result<(), DownloadError> {
    let (directory, _) = managed_parent(destination)?;
    open_private_directory(&directory)?.sync_all()?;
    Ok(())
}

impl Target {
    pub(in super::super) fn prepare_publication(
        &self,
        stage: &File,
        named: &Named,
        length: u64,
        digest: [u8; 32],
    ) -> Result<(Publication, PublicationIdentity), DownloadError> {
        let directory =
            directory_path(&self.directory).ok_or(DownloadError::DestinationUnavailable)?;
        let target = self.directory.try_clone()?;
        let directory_birth = birth(&target.metadata()?)?;
        let staging = open_private_directory(&target)?;
        if identity(&staging.metadata()?) != identity(&named.directory.metadata()?) {
            return Err(DownloadError::Readback);
        }

        let token = random_token()?;
        let (anchor, ready) = names(&token)?;
        // Clone the already verified descriptor exclusively into the private directory.
        // The descriptors and single-component C string remain live for the syscall.
        if unsafe {
            libc::fclonefileat(
                stage.as_raw_fd(),
                staging.as_raw_fd(),
                anchor.as_ptr(),
                CLONE_NOFOLLOW_ANY,
            )
        } != 0
        {
            return Err(Error::last_os_error().into());
        }
        let mut file = optional_entry(&staging, &anchor)?.ok_or(DownloadError::Readback)?;
        let metadata = file.metadata()?;
        let clone_identity = identity(&metadata);
        let clone_birth = birth(&metadata)?;
        if clone_identity == identity(&stage.metadata()?)
            || !private(&file, &metadata)
            || !metadata.is_file()
            || metadata.nlink() != 1
        {
            return Err(DownloadError::Readback);
        }
        let publication = Publication {
            directory: target,
            staging,
            destination: self.name.clone(),
            anchor,
            ready,
            identity: clone_identity,
            birth: clone_birth,
            verified: None,
        };
        let mut prepare = || -> Result<(), DownloadError> {
            verify_exact(&mut file, length, digest)?;
            // A second private name gives rename a source while retaining the identity anchor.
            // linkat with flags zero never follows a source symlink or replaces an entry.
            if unsafe {
                libc::linkat(
                    publication.staging.as_raw_fd(),
                    publication.anchor.as_ptr(),
                    publication.staging.as_raw_fd(),
                    publication.ready.as_ptr(),
                    0,
                )
            } != 0
            {
                return Err(Error::last_os_error().into());
            }
            publication
                .owned(&publication.ready)?
                .ok_or(DownloadError::Readback)?;
            sync_file(&file)?;
            publication.sync_cleanup()
        };
        if let Err(error) = prepare() {
            let _ = publication.discard_prepared();
            return Err(error);
        }
        Ok((
            publication,
            PublicationIdentity {
                directory,
                token,
                file: clone_identity,
                file_birth: clone_birth,
                directory_birth,
            },
        ))
    }
}

impl Publication {
    pub(crate) fn open(
        destination: &Destination,
        intent: &PublicationIdentity,
    ) -> Result<Self, DownloadError> {
        let mut destination = destination.clone();
        destination.directory = intent.directory.clone();
        let (directory, destination) = managed_parent(&destination)?;
        if birth(&directory.metadata()?)? != intent.directory_birth {
            return Err(DownloadError::DestinationUnavailable);
        }
        let staging = open_private_directory(&directory)?;
        let (anchor, ready) = names(&intent.token)?;
        Ok(Self {
            directory,
            staging,
            destination,
            anchor,
            ready,
            identity: intent.file,
            birth: intent.file_birth,
            verified: None,
        })
    }

    fn check_namespace(&self) -> Result<(), DownloadError> {
        let current = open_private_directory(&self.directory)?;
        if identity(&current.metadata()?) != identity(&self.staging.metadata()?) {
            return Err(DownloadError::Readback);
        }
        Ok(())
    }

    fn owned(&self, name: &CStr) -> Result<Option<File>, DownloadError> {
        self.check_namespace()?;
        let Some(file) = optional_entry(&self.staging, name)? else {
            return Ok(None);
        };
        self.check_identity(&file)?;
        Ok(Some(file))
    }

    fn check_identity(&self, file: &File) -> Result<(), DownloadError> {
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || !private(file, &metadata)
            || identity(&metadata) != self.identity
            || birth(&metadata)? != self.birth
        {
            return Err(DownloadError::Readback);
        }
        Ok(())
    }

    pub(crate) fn anchor_missing(&self) -> Result<bool, DownloadError> {
        Ok(self.owned(&self.anchor)?.is_none())
    }

    pub(crate) fn needs_publication(&self) -> Result<bool, DownloadError> {
        let anchor = self.owned(&self.anchor)?.ok_or(DownloadError::Readback)?;
        if self.owned(&self.ready)?.is_none() {
            return Ok(false);
        }
        if anchor.metadata()?.nlink() != 2 {
            return Err(DownloadError::Readback);
        }
        Ok(true)
    }

    pub(crate) fn publish(&self, length: u64, digest: [u8; 32]) -> Result<(), DownloadError> {
        let mut ready = self.owned(&self.ready)?.ok_or(DownloadError::Readback)?;
        let verified = verify_exact(&mut ready, length, digest)?;
        let current = self.owned(&self.ready)?.ok_or(DownloadError::Readback)?;
        if !unchanged(&verified, &current.metadata()?)? || !self.needs_publication()? {
            return Err(DownloadError::Readback);
        }
        directory_path(&self.directory).ok_or(DownloadError::DestinationUnavailable)?;
        // The source resides in the checked, exclusively managed namespace. No external
        // directory path is traversed and the kernel rejects existing targets and symlinks.
        let result = unsafe {
            libc::renameatx_np(
                self.staging.as_raw_fd(),
                self.ready.as_ptr(),
                self.directory.as_raw_fd(),
                self.destination.as_ptr(),
                libc::RENAME_EXCL | RENAME_NOFOLLOW_ANY,
            )
        };
        if result != 0 {
            let error = Error::last_os_error();
            if error.kind() == ErrorKind::AlreadyExists || error.raw_os_error() == Some(libc::ELOOP)
            {
                return Err(DownloadError::DestinationExists);
            }
            return Err(error.into());
        }
        Ok(())
    }

    fn output(&self, require_anchor: bool) -> Result<File, DownloadError> {
        if self.owned(&self.ready)?.is_some() {
            return Err(DownloadError::Readback);
        }
        let anchor = self.owned(&self.anchor)?;
        if require_anchor && anchor.is_none() {
            return Err(DownloadError::Readback);
        }
        let entry = optional_entry(&self.directory, &self.destination)?
            .ok_or(DownloadError::PublishedPathUnavailable)?;
        self.check_identity(&entry)?;
        let links = if anchor.is_some() { 2 } else { 1 };
        if entry.metadata()?.nlink() != links {
            return Err(DownloadError::Readback);
        }
        Ok(entry)
    }

    pub(crate) fn verify_output(
        &mut self,
        length: u64,
        digest: [u8; 32],
        require_anchor: bool,
    ) -> Result<PathBuf, DownloadError> {
        let mut file = self.output(require_anchor)?;
        self.verified = Some(verify_exact(&mut file, length, digest)?);
        self.output_path(require_anchor)
    }

    pub(crate) fn output_path(&self, require_anchor: bool) -> Result<PathBuf, DownloadError> {
        let before = self.verified.as_ref().ok_or(DownloadError::Readback)?;
        let after = self.output(require_anchor)?.metadata()?;
        if !unchanged(before, &after)? {
            return Err(DownloadError::Readback);
        }
        let directory =
            directory_path(&self.directory).ok_or(DownloadError::PublishedPathUnavailable)?;
        Ok(directory.join(OsStr::from_bytes(self.destination.as_bytes())))
    }

    pub(crate) fn sync(&self) -> Result<(), DownloadError> {
        let anchor = self.owned(&self.anchor)?.ok_or(DownloadError::Readback)?;
        sync_file(&anchor)?;
        self.directory.sync_all()?;
        self.sync_cleanup()
    }

    pub(crate) fn sync_cleanup(&self) -> Result<(), DownloadError> {
        self.check_namespace()?;
        self.staging.sync_all()?;
        Ok(())
    }

    pub(crate) fn remove_anchor(&self) -> Result<(), DownloadError> {
        if self.owned(&self.anchor)?.is_some() {
            unlink(&self.staging, &self.anchor)?;
        }
        self.sync_cleanup()
    }

    pub(crate) fn discard_prepared(&self) -> Result<(), DownloadError> {
        if self.owned(&self.ready)?.is_some() {
            unlink(&self.staging, &self.ready)?;
        }
        self.remove_anchor()
    }
}
