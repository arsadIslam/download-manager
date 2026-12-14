use super::{DownloadState, Key, Result, Store, Stored, worker::Source};
use crate::DownloadError;
use crate::storage::{Publication, Stage, stage_absent};
use std::fs::Metadata;

pub(super) struct Published {
    pub output: Publication,
    pub stage_version: Metadata,
}

pub(super) fn uncertain(store: &mut Store, key: Key) -> Result<()> {
    store.settled(
        key,
        DownloadState::Finalizing,
        DownloadState::Failed,
        Some("publication_uncertain"),
        None,
        false,
    )
}

pub(super) fn complete(
    store: &mut Store,
    job: &Stored,
    publication: Publication,
    stage_version: Option<&Metadata>,
    source: &Source,
) -> Result<()> {
    let key = Key::from(&job.snapshot);
    #[cfg(all(test, target_os = "macos"))]
    source.reach(super::tests::Phase::BeforeCompleted);
    let Ok(path) = publication.output_path(true) else {
        return uncertain(store, key);
    };
    store.complete(key, &path)?;
    #[cfg(all(test, target_os = "macos"))]
    source.reach(super::tests::Phase::AfterCompleted);
    let completed = store.get(key.id)?;
    cleanup(store, &completed, publication, stage_version, source)
}

pub(super) fn recover(store: &mut Store, job: &Stored, source: &Source) -> Result<()> {
    let key = Key::from(&job.snapshot);
    let (Some(intent), Some(digest), Some(stage)) = (&job.intent, job.verified, &job.stage) else {
        return uncertain(store, key);
    };
    let mut destination = job.destination.clone();
    destination.directory = intent.directory.clone();
    let length = job.snapshot.durable_bytes;
    let adopt = || -> std::result::Result<Publication, DownloadError> {
        let mut publication = Publication::open(&destination, intent)?;
        if publication.needs_publication()? {
            Stage::validate_exact(&destination, stage, length, digest)?;
            publication.publish(length, digest)?;
            #[cfg(all(test, target_os = "macos"))]
            source.reach(super::tests::Phase::RecoveryPublished);
        }
        publication.verify_output(length, digest, true)?;
        Ok(publication)
    };
    let Ok(publication) = adopt() else {
        return uncertain(store, key);
    };
    #[cfg(all(test, target_os = "macos"))]
    if source.fails(super::tests::Phase::PublicationSync) {
        return store.publication_warning(key, "publication_sync_pending");
    }
    if publication.sync().is_err() {
        return store.publication_warning(key, "publication_sync_pending");
    }
    complete(store, job, publication, None, source)
}

pub(super) fn recover_cleanup(store: &mut Store, job: &Stored, source: &Source) -> Result<()> {
    let inspect = || -> std::result::Result<Publication, DownloadError> {
        let intent = job.intent.as_ref().ok_or(DownloadError::Readback)?;
        let digest = job.verified.ok_or(DownloadError::Readback)?;
        let mut publication = Publication::open(&job.destination, intent)?;
        let require_anchor = !publication.anchor_missing()?;
        publication.verify_output(job.snapshot.durable_bytes, digest, require_anchor)?;
        Ok(publication)
    };
    let Ok(publication) = inspect() else {
        return store
            .publication_warning(Key::from(&job.snapshot), "publication_cleanup_uncertain");
    };
    cleanup(store, job, publication, None, source)
}

fn cleanup(
    store: &mut Store,
    job: &Stored,
    publication: Publication,
    stage_version: Option<&Metadata>,
    _source: &Source,
) -> Result<()> {
    let key = Key::from(&job.snapshot);
    let clean = || -> std::result::Result<(), DownloadError> {
        let intent = job.intent.as_ref().ok_or(DownloadError::Readback)?;
        let stage = job.stage.as_ref().ok_or(DownloadError::Readback)?;
        let digest = job.verified.ok_or(DownloadError::Readback)?;
        let mut destination = job.destination.clone();
        destination.directory = intent.directory.clone();
        let anchor_missing = publication.anchor_missing()?;
        let stage_present = !stage_absent(&destination, stage)?;
        // Without the anchor there is no authorization to remove an existing stage.
        if anchor_missing && stage_present {
            return Err(DownloadError::Readback);
        }
        let check_output = || {
            if publication.output_path(!anchor_missing)? != job.snapshot.destination {
                return Err(DownloadError::PublishedPathUnavailable);
            }
            Ok(())
        };
        if stage_present {
            Stage::discard_exact(
                &destination,
                stage,
                job.snapshot.durable_bytes,
                digest,
                stage_version,
                check_output,
            )?;
        }
        #[cfg(all(test, target_os = "macos"))]
        _source.reach(super::tests::Phase::RecoveryCleanedStage);
        check_output()?;
        publication.remove_anchor()?;
        #[cfg(all(test, target_os = "macos"))]
        _source.reach(super::tests::Phase::CleanupRemovedAnchor);
        Ok(())
    };
    if clean().is_err() {
        return store.publication_warning(key, "publication_cleanup_uncertain");
    }
    store.publication_cleaned(key)
}
