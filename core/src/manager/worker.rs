use super::store::{Checkpoint, Headers, Stored};
use super::{Event, Key, ManagerConfig, ManagerError, Message, Outcome, Stop};
use crate::{DownloadError, download, http, storage::Stage};
use reqwest::Response;
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::{Arc, Mutex, mpsc::Sender};
use std::task::Poll;
use std::time::{Duration, Instant};
use tokio::runtime::Builder;
use tokio::sync::watch;

#[derive(Clone, Default)]
pub(super) enum Source {
    #[default]
    Http,
    #[cfg(all(test, target_os = "macos"))]
    Fixture(super::tests::Fixture),
    #[cfg(all(test, target_os = "macos"))]
    Script(super::tests::Script),
}

#[cfg(all(test, target_os = "macos"))]
impl Source {
    pub(super) fn reach(&self, phase: super::tests::Phase) {
        match self {
            Self::Http => (),
            Self::Fixture(fixture) => fixture.reach(phase),
            Self::Script(script) => script.reach(phase),
        }
    }

    pub(super) fn fails(&self, phase: super::tests::Phase) -> bool {
        matches!(self, Self::Fixture(fixture) if fixture.fails(phase))
    }
}

#[derive(Clone, Copy)]
pub(super) struct Progress {
    pub received: u64,
    pub written: u64,
    pub since: Instant,
}

pub(super) struct Worker {
    pub config: ManagerConfig,
    pub job: Stored,
    pub key: Key,
    pub sender: Sender<Message>,
    pub stop: watch::Receiver<Stop>,
    pub progress: Arc<Mutex<Option<Progress>>>,
    pub source: Source,
}

impl Worker {
    fn event(&self, event: Event) -> Result<bool, ManagerError> {
        let (reply, result) = std::sync::mpsc::sync_channel(1);
        self.sender
            .send(Message::Worker(self.key, event, reply))
            .map_err(|_| ManagerError::Closed)?;
        result.recv().map_err(|_| ManagerError::Closed)?
    }

    pub fn run(mut self) -> Outcome {
        let outcome = self.transfer();
        match outcome {
            Ok(outcome) => outcome,
            Err(error) => Outcome::Failed(error.category()),
        }
    }

    fn transfer(&mut self) -> Result<Outcome, ManagerError> {
        let runtime = Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(DownloadError::from)?;
        let mut stage = if self.job.stage.is_some() {
            match super::restore_stage(&self.job) {
                Ok(stage) => stage,
                Err(_) => return Ok(Outcome::Failed("staging_changed")),
            }
        } else {
            let (stage, id) = Stage::create_managed(&self.job.destination)?;
            if let Err(error) = self.event(Event::Stage(id, stage.digest())) {
                let _ = stage.discard();
                return Err(error);
            }
            stage
        };
        let outcome = self.transfer_stage(&runtime, &mut stage);
        if outcome.is_err() && *self.stop.borrow() == Stop::Cancel {
            stage.discard()?;
            return Ok(Outcome::Cancelled);
        }
        outcome
    }

    fn transfer_stage(
        &mut self,
        runtime: &tokio::runtime::Runtime,
        stage: &mut Stage,
    ) -> Result<Outcome, ManagerError> {
        use super::resume::{self, RangeResponse, Representation};
        let offset = self.job.snapshot.durable_bytes;
        let mut point = Checkpoint {
            received: offset,
            written: offset,
            digest: stage.digest(),
        };
        let mut config = self.config.transfer.clone();
        config.trusted_length = self.job.trusted_length;
        config.trusted_sha256 = self.job.trusted_digest;
        if let Some(stopped) = self.honor_stop(stage, point)? {
            return Ok(stopped);
        }
        if self.job.complete {
            let headers = Headers {
                url: self
                    .job
                    .effective_url
                    .clone()
                    .unwrap_or_else(|| self.job.source.clone()),
                expected: self.job.snapshot.expected_length,
                etag: self.job.etag.clone(),
                last_modified: None,
            };
            if !self.event(Event::Headers(headers))? {
                return self.stop_stage(stage, point);
            }
            return self.finish(stage, point, &config);
        }
        let original = http::parse_url(&self.job.source)?;
        let mut representation = if offset > 0 {
            match (
                self.job.context.as_deref(),
                self.job
                    .effective_url
                    .as_deref()
                    .and_then(|url| http::parse_url(url).ok()),
                self.job.etag.as_deref().and_then(resume::strong_tag),
            ) {
                (Some(resume::CONTEXT), Some(url), Some(tag)) => Some(Representation {
                    url,
                    tag,
                    total: self.job.snapshot.expected_length,
                }),
                _ => return Ok(Outcome::Restart),
            }
        } else {
            None
        };
        let mut since = None;
        loop {
            if let Some(stopped) = self.honor_stop(stage, point)? {
                return Ok(stopped);
            }
            let range = representation
                .as_ref()
                .map(|identity| (point.written, identity.tag.clone()));
            let url = representation
                .as_ref()
                .map_or_else(|| original.clone(), |identity| identity.url.clone());
            let source = &self.source;
            let response = runtime.block_on(interrupt(&mut self.stop, async {
                match source {
                    Source::Http => http::request_part(url, &config, range).await,
                    #[cfg(all(test, target_os = "macos"))]
                    Source::Fixture(fixture) => {
                        fixture.response().await.map_err(http::NetworkFailure::from)
                    }
                    #[cfg(all(test, target_os = "macos"))]
                    Source::Script(script) => script.response(url, range).await,
                }
            }));
            let mut response = match response {
                None => return self.stop_stage(stage, point),
                Some(Ok(response)) => response,
                Some(Err(failure)) if failure.transient => {
                    return Ok(retry_outcome(failure.error, None));
                }
                Some(Err(failure)) => return Err(failure.error.into()),
            };
            let status = response.status().as_u16();
            if super::retry::retry_status(status) {
                let hint = http::single(response.headers(), reqwest::header::RETRY_AFTER)
                    .ok()
                    .flatten()
                    .map(str::to_owned);
                return Ok(retry_outcome(DownloadError::Status(status), hint));
            }
            let (body_end, total) = if let Some(identity) = representation.as_mut() {
                match resume::validate(
                    &response,
                    identity,
                    point.written,
                    config.max_bytes,
                    config.trusted_length,
                )? {
                    RangeResponse::Restart => return Ok(Outcome::Restart),
                    RangeResponse::Part { end, total } => {
                        identity.total = Some(total);
                        (Some(end), Some(total))
                    }
                }
            } else {
                let total = download::response_length(&response, &config)?;
                (total, total)
            };
            if !self.event(Event::Headers(Headers {
                url: response.url().to_string(),
                expected: total,
                etag: response
                    .headers()
                    .get(reqwest::header::ETAG)
                    .map(|value| value.as_bytes().to_vec()),
                last_modified: response
                    .headers()
                    .get(reqwest::header::LAST_MODIFIED)
                    .map(|value| value.as_bytes().to_vec()),
            }))? {
                return self.stop_stage(stage, point);
            }
            let since = *since.get_or_insert_with(Instant::now);
            let outcome =
                self.read_body(runtime, &mut response, stage, &mut point, body_end, since)?;
            if let Some(outcome) = outcome {
                return Ok(outcome);
            }
            if body_end.is_some_and(|end| end != point.written) {
                return Err(DownloadError::Length.into());
            }
            if total.is_none_or(|total| point.written == total) {
                return self.finish(stage, point, &config);
            }
            self.sync_checkpoint(stage, point, false)?;
        }
    }

    fn read_body(
        &mut self,
        runtime: &tokio::runtime::Runtime,
        response: &mut Response,
        stage: &mut Stage,
        point: &mut Checkpoint,
        end: Option<u64>,
        since: Instant,
    ) -> Result<Option<Outcome>, ManagerError> {
        let mut last = Instant::now();
        let mut durable = point.written;
        self.progress(*point, since);
        let mut read_budget = self.config.transfer.no_progress_timeout;
        loop {
            if let Some(stopped) = self.honor_stop(stage, *point)? {
                return Ok(Some(stopped));
            }
            let dirty = point.written > durable;
            let tick = self
                .config
                .checkpoint_interval
                .saturating_sub(last.elapsed());
            if dirty && (point.written - durable >= self.config.checkpoint_bytes || tick.is_zero())
            {
                self.sync_checkpoint(stage, *point, false)?;
                durable = point.written;
                last = Instant::now();
            }
            let checkpoint_due = point.written > durable && tick < read_budget;
            let budget = if checkpoint_due { tick } else { read_budget };
            let read_start = Instant::now();
            let body = runtime.block_on(read_or_stop(&mut self.stop, response, budget));
            let Some(body) = body else {
                return self.stop_stage(stage, *point).map(Some);
            };
            match body {
                Err(failure)
                    if checkpoint_due && matches!(failure.error, DownloadError::BodyTimeout) =>
                {
                    read_budget = read_budget.saturating_sub(read_start.elapsed());
                    self.sync_checkpoint(stage, *point, false)?;
                    durable = point.written;
                    last = Instant::now();
                }
                Err(failure) if failure.transient => {
                    self.sync_checkpoint(stage, *point, false)?;
                    return Ok(Some(retry_outcome(failure.error, None)));
                }
                Err(failure) => return Err(failure.error.into()),
                Ok(None) => return Ok(None),
                Ok(Some(bytes)) => {
                    let bytes = bytes.as_ref();
                    point.received = point
                        .received
                        .checked_add(u64::try_from(bytes.len()).map_err(|_| DownloadError::Limit)?)
                        .ok_or(DownloadError::Limit)?;
                    self.progress(*point, since);
                    download::enforce_length(point.received, self.config.transfer.max_bytes, end)?;
                    stage.write(bytes)?;
                    point.written = point.received;
                    self.progress(*point, since);
                    read_budget = self.config.transfer.no_progress_timeout;
                    #[cfg(all(test, target_os = "macos"))]
                    self.source.reach(super::tests::Phase::Wrote);
                }
            }
        }
    }

    fn finish(
        &self,
        stage: &mut Stage,
        point: Checkpoint,
        config: &crate::DownloadConfig,
    ) -> Result<Outcome, ManagerError> {
        if !self.sync_checkpoint(stage, point, true)? {
            return self.stop_stage(stage, point);
        }
        let verified = stage.verify(point.written, config.trusted_sha256)?;
        #[cfg(all(test, target_os = "macos"))]
        self.source.reach(super::tests::Phase::BeforeGrant);
        let (mut publication, identity) = stage.prepare_publication(point.written, verified)?;
        #[cfg(all(test, target_os = "macos"))]
        self.source.reach(super::tests::Phase::Prepared);
        if !self.event(Event::Verified(verified, identity))? {
            publication.discard_prepared()?;
            return self.stop_stage(stage, point);
        }
        #[cfg(all(test, target_os = "macos"))]
        self.source.reach(super::tests::Phase::AfterGrant);
        publication.publish(point.written, verified)?;
        #[cfg(all(test, target_os = "macos"))]
        self.source.reach(super::tests::Phase::AfterPublish);
        publication.verify_output(point.written, verified, true)?;
        #[cfg(all(test, target_os = "macos"))]
        if self.source.fails(super::tests::Phase::PublicationSync) {
            return Ok(Outcome::PublicationPending);
        }
        if publication.sync().is_err() {
            return Ok(Outcome::PublicationPending);
        }
        Ok(Outcome::Published(Box::new(
            super::publication::Published {
                output: publication,
                stage_version: stage.take_verified_metadata()?,
            },
        )))
    }

    fn progress(&self, point: Checkpoint, since: Instant) {
        if let Ok(mut progress) = self.progress.lock() {
            *progress = Some(Progress {
                received: point.received,
                written: point.written,
                since,
            });
        }
    }

    fn sync_checkpoint(
        &self,
        stage: &mut Stage,
        mut point: Checkpoint,
        complete: bool,
    ) -> Result<bool, ManagerError> {
        point.digest = stage.checkpoint()?;
        let accepted = self.event(Event::Checkpoint(point, complete))?;
        #[cfg(all(test, target_os = "macos"))]
        self.source.reach(super::tests::Phase::Checkpointed);
        Ok(accepted)
    }

    fn honor_stop(
        &self,
        stage: &mut Stage,
        point: Checkpoint,
    ) -> Result<Option<Outcome>, ManagerError> {
        if *self.stop.borrow() == Stop::Continue {
            return Ok(None);
        }
        Ok(Some(self.stop_stage(stage, point)?))
    }

    fn stop_stage(&self, stage: &mut Stage, point: Checkpoint) -> Result<Outcome, ManagerError> {
        if *self.stop.borrow() == Stop::Cancel {
            stage.discard()?;
            return Ok(Outcome::Cancelled);
        }
        self.sync_checkpoint(stage, point, false)?;
        Ok(Outcome::Paused)
    }
}

async fn read_or_stop(
    stop: &mut watch::Receiver<Stop>,
    response: &mut Response,
    budget: Duration,
) -> Option<Result<Option<impl AsRef<[u8]> + Send + use<>>, http::NetworkFailure>> {
    interrupt(stop, download::next_chunk_classified(response, budget)).await
}

fn retry_outcome(error: DownloadError, hint: Option<String>) -> Outcome {
    Outcome::Retry(ManagerError::from(error).category(), hint)
}

async fn interrupt<F: Future>(stop: &mut watch::Receiver<Stop>, work: F) -> Option<F::Output> {
    if *stop.borrow_and_update() != Stop::Continue {
        return None;
    }
    let mut change = pin!(stop.changed());
    let mut work = pin!(work);
    poll_fn(|context| {
        if change.as_mut().poll(context).is_ready() {
            Poll::Ready(None)
        } else {
            work.as_mut().poll(context).map(Some)
        }
    })
    .await
}
