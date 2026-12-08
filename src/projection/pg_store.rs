//! [`PgStore`]: the store handle used by the app feature handlers, including
//! the CSB paper-corrections write target.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use jiff::Timestamp;
use tracing::warn;

use crate::{
    AppError, CsbAction, CsbStore, MAX_CANDIDATE_LISTS, MAX_CANDIDATES, MAX_NAME_AUTHORISATIONS,
    MAX_PERSONS, MAX_SUBSTITUTE_SUBMITTERS, PgEvent, PgStoreData, RateLimit, RateLimits,
    store::{Store, StoreData},
};

/// Store handle used by the app feature handlers: reads come from the
/// [`PgStoreData`] projection, writes dispatch [`PgEvent`]s to the write
/// target.
///
/// A political group session appends events to its own stream. A CSB session
/// correcting the paper documents gets every event wrapped in
/// [`CsbAction::PaperCorrectedUpdate`] and appended to the CSB stream instead,
/// so corrections land in that stream's `paper_corrected_data` projection and
/// the political group's own stream is never touched.
#[derive(Clone)]
pub struct PgStore {
    /// Projection served to reads; [`std::ops::Deref`] keeps `store.election`,
    /// `store.snapshot()` and the getters working unchanged.
    projection: Store<PgStoreData>,
    target: WriteTarget,
    /// Limits enforced on writes; `None` disables them (paper corrections).
    limits: Option<RateLimits>,
    /// The last event this handle has seen on its own stream. A write is
    /// refused when the stream moved past it, so a request never persists a
    /// decision made on a snapshot another request has since changed.
    /// Shared by the clones handed to one request's extractors.
    seen_event_id: Arc<AtomicUsize>,
}

#[derive(Clone)]
enum WriteTarget {
    /// Persist events on the projection's own stream.
    Own,
    /// Wrap events in [`CsbAction::PaperCorrectedUpdate`] and persist them on
    /// this CSB stream, which records the correcting committee member. The
    /// projection is a request-local snapshot of the stream's
    /// `paper_corrected_data`.
    PaperCorrections { store: CsbStore },
}

impl std::ops::Deref for PgStore {
    type Target = Store<PgStoreData>;

    fn deref(&self) -> &Self::Target {
        &self.projection
    }
}

impl PgStore {
    /// Wrap a store that persists app events on its own stream.
    pub fn own(store: Store<PgStoreData>) -> Self {
        let seen_event_id = store.snapshot().last_event_id();
        Self {
            projection: store,
            target: WriteTarget::Own,
            limits: Some(RateLimits::default()),
            seen_event_id: Arc::new(AtomicUsize::new(seen_event_id)),
        }
    }

    /// Enforce the configured (rather than the built-in default) limits on
    /// this handle's writes.
    pub fn with_limits(mut self, limits: RateLimits) -> Self {
        self.limits = Some(limits);
        self
    }

    /// Build a paper-corrections handle over a loaded CSB store: reads serve a
    /// snapshot of its `paper_corrected_data`, writes go to the CSB stream,
    /// recorded as triggered by the store's committee member.
    pub fn paper_corrections(csb_store: CsbStore) -> Self {
        let projection = Store::new_temp(
            csb_store.stream_id,
            csb_store.election,
            Arc::clone(&csb_store.snapshot().paper_corrected_data),
        );

        Self {
            projection,
            target: WriteTarget::PaperCorrections { store: csb_store },
            // Recording what was handed in on paper must not be cut off.
            limits: None,
            // Unused: writes go to the CSB stream.
            seen_event_id: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Persist an event on the write target and apply it to the projection.
    /// Refused with [`AppError::Conflict`] when another request changed the
    /// data since this handle last saw it.
    pub async fn update(&self, event: PgEvent) -> Result<(), AppError> {
        match &self.target {
            WriteTarget::Own => {
                let expected = self.seen_event_id.load(Ordering::Acquire);
                self.check_rate_limits(&event)?;
                self.check_collection_limits(&event)?;
                self.projection.update_if_unchanged(event, expected).await?;
                self.seen_event_id.store(expected + 1, Ordering::Release);
                Ok(())
            }
            WriteTarget::PaperCorrections { store: csb_store } => {
                // Only land on the paper corrected data the handler saw.
                let seen = self.projection.snapshot().last_event_id();
                let recorded = csb_store
                    .update_when(|data| {
                        (data.paper_corrected_data.last_event_id() == seen)
                            .then(|| CsbAction::PaperCorrectedUpdate(Box::new(event.clone())))
                    })
                    .await?;
                if !recorded {
                    return Err(AppError::Conflict);
                }

                // Refresh the snapshot so reads later in this request observe
                // the correction.
                self.projection
                    .replace(Arc::clone(&csb_store.snapshot().paper_corrected_data));

                Ok(())
            }
        }
    }

    /// The limits a `DownloadFile` event would be held to, for checking before
    /// the documents are generated.
    pub fn check_download_limit(&self) -> Result<(), AppError> {
        // Only the variant matters to the limits, not the file it names.
        self.check_rate_limits(&PgEvent::DownloadFile {
            file_name: String::new(),
            download_path: String::new(),
        })
    }

    /// Refuse the write when one of the configured [`RateLimits`] is reached,
    /// counted from the stream's own event log.
    ///
    /// Every event counts, session events (login/logout) included, but those
    /// are exempt from the absolute cap so a capped stream can still log in.
    fn check_rate_limits(&self, event: &PgEvent) -> Result<(), AppError> {
        let is_download = matches!(event, PgEvent::DownloadFile { .. });
        let is_session = matches!(event, PgEvent::Login | PgEvent::Logout);

        let Some(RateLimits {
            downloads,
            events: event_limit,
            events_total,
        }) = self.limits
        else {
            return Ok(());
        };

        let data = self.projection.snapshot();
        let events = &data.events;
        let now = Timestamp::now();

        if !is_session && events_total > 0 && events.len() >= events_total {
            return Err(self.limit_hit(
                "events_total",
                AppError::EventLimitReached { max: events_total },
            ));
        }

        // Events are appended in order, so the window is a tail of the log.
        let in_window = |limit: &RateLimit| {
            let start = limit.window_start(now);
            &events[events.partition_point(|event| event.created_at <= start)..]
        };

        if event_limit.is_reached(in_window(&event_limit).len()) {
            return Err(self.limit_hit(
                "events",
                AppError::TooManyEvents {
                    max: event_limit.max,
                    window: event_limit.window,
                },
            ));
        }

        if is_download {
            let count = in_window(&downloads)
                .iter()
                .filter(|event| matches!(event.payload, PgEvent::DownloadFile { .. }))
                .count();
            if downloads.is_reached(count) {
                return Err(self.limit_hit(
                    "downloads",
                    AppError::TooManyDownloads {
                        max: downloads.max,
                        window: downloads.window,
                    },
                ));
            }
        }

        Ok(())
    }

    /// Refuse a write that would take the stream past [`MAX_PERSONS`],
    /// [`MAX_CANDIDATE_LISTS`], [`MAX_SUBSTITUTE_SUBMITTERS`] or
    /// [`MAX_NAME_AUTHORISATIONS`]. Only events
    /// that insert count, so a stream already over a cap stays editable. Like
    /// [`Self::candidate_limit`] this guards a political group's own data only:
    /// paper corrections record what was handed in.
    fn check_collection_limits(&self, event: &PgEvent) -> Result<(), AppError> {
        let data = self.projection.snapshot();
        let created = event.created_person_count();
        if created > 0 && data.get_person_count() + created > MAX_PERSONS {
            return Err(self.limit_hit("persons", AppError::TooManyPersons { max: MAX_PERSONS }));
        }
        if matches!(event, PgEvent::CreateCandidateList(_))
            && data.get_candidate_lists().len() >= MAX_CANDIDATE_LISTS
        {
            return Err(self.limit_hit(
                "candidate_lists",
                AppError::TooManyCandidateLists {
                    max: MAX_CANDIDATE_LISTS,
                },
            ));
        }
        if matches!(event, PgEvent::CreateSubstituteSubmitter(_))
            && data.get_substitute_submitters().len() >= MAX_SUBSTITUTE_SUBMITTERS
        {
            return Err(self.limit_hit(
                "substitute_submitters",
                AppError::TooManySubstituteSubmitters {
                    max: MAX_SUBSTITUTE_SUBMITTERS,
                },
            ));
        }
        if matches!(event, PgEvent::CreateNameAuthorisation(_))
            && data.get_name_authorisations().len() >= MAX_NAME_AUTHORISATIONS
        {
            return Err(self.limit_hit(
                "name_authorisations",
                AppError::TooManyNameAuthorisations {
                    max: MAX_NAME_AUTHORISATIONS,
                },
            ));
        }
        Ok(())
    }

    /// Emit the monitoring marker for a refused write and pass the error on.
    /// Alerting matches on `event = "rate_limit.hit"`.
    fn limit_hit(&self, limit: &'static str, err: AppError) -> AppError {
        warn!(
            event = "rate_limit.hit",
            limit,
            stream_id = %self.projection.stream_id,
            "rate limit hit"
        );
        err
    }

    /// Hard cap on the number of candidates a single list may hold.
    ///
    /// Paper corrections record the list exactly as it was handed in on paper,
    /// so an over-long list has to be enterable there: the surplus candidates
    /// are scratched later, they are not kept out of the data. The cap only
    /// applies to a political group entering its own data.
    pub fn candidate_limit(&self) -> usize {
        match &self.target {
            WriteTarget::Own => MAX_CANDIDATES,
            WriteTarget::PaperCorrections { .. } => usize::MAX,
        }
    }

    /// The CSB stream receiving paper corrections, when this handle is in
    /// paper-corrections mode.
    pub fn paper_corrections_stream_id(&self) -> Option<crate::StreamId> {
        match &self.target {
            WriteTarget::Own => None,
            WriteTarget::PaperCorrections {
                store: csb_store, ..
            } => Some(csb_store.stream_id),
        }
    }

    /// The imported snapshot the paper corrections were applied on top of,
    /// when this handle is in paper-corrections mode. Serves as the base
    /// state for audit-log replays, since the correction events alone do not
    /// reconstruct the imported entities.
    pub fn imported_snapshot(&self) -> Option<Arc<PgStoreData>> {
        match &self.target {
            WriteTarget::Own => None,
            WriteTarget::PaperCorrections {
                store: csb_store, ..
            } => Some(Arc::clone(&csb_store.snapshot().imported_data)),
        }
    }
}

#[cfg(all(test, feature = "database"))]
impl PgStore {
    pub async fn new_with_pool_for_stream(
        pool: sqlx::PgPool,
        stream_id: crate::StreamId,
        election: crate::ElectionConfig,
        master: &crate::crypto::MasterKey,
    ) -> Result<Self, AppError> {
        Ok(Self::own(
            Store::new_with_pool_for_stream(pool, stream_id, election, master).await?,
        ))
    }
}

#[cfg(test)]
impl PgStore {
    pub fn new_for_test() -> Self {
        Self::new_for_test_with_election(crate::ElectionConfig::EK27)
    }

    pub fn new_for_test_with_election(election: crate::ElectionConfig) -> Self {
        use crate::StreamId;

        let data = PgStoreData::from_events([crate::PgEvent::UpdatePoliticalGroup(
            crate::test_utils::sample_political_group(),
        )]);

        Self::own(Store::new_temp(StreamId::new(), election, Arc::new(data)))
    }
}

#[cfg(test)]
mod tests {
    use jiff::SignedDuration;

    use super::*;
    use crate::{
        store::StoreEvent,
        structs::{candidate_lists::CandidateListId, persons::PersonId},
    };

    /// Two requests validate against the same snapshot; only the first may
    /// write, the second sees the stream has moved.
    #[tokio::test]
    async fn a_write_on_a_changed_stream_is_refused() -> Result<(), AppError> {
        use crate::test_utils::sample_person;

        let first = PgStore::new_for_test();
        let second = PgStore::own(first.projection.clone());

        sample_person(PersonId::new()).create(&first).await?;

        let err = sample_person(PersonId::new())
            .create(&second)
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Conflict));
        assert_eq!(first.snapshot().get_persons().len(), 1);

        // the handle that wrote keeps writing, a fresh handle sees the new state
        sample_person(PersonId::new()).create(&first).await?;
        sample_person(PersonId::new())
            .create(&PgStore::own(first.projection.clone()))
            .await?;
        assert_eq!(first.snapshot().get_persons().len(), 3);

        Ok(())
    }

    /// A store holding `count` events that all happened `age` ago.
    fn store_with_events(limits: RateLimits, count: usize, age: SignedDuration) -> PgStore {
        let store = PgStore::new_for_test();
        let created_at = Timestamp::now() - age;

        for event_id in 1..=count {
            store.write().apply(StoreEvent::new_at(
                event_id,
                PgEvent::DeletePerson {
                    person_id: PersonId::new(),
                },
                created_at,
            ));
        }

        // a handle that has seen the seeded events
        PgStore::own(store.projection).with_limits(limits)
    }

    fn download_event() -> PgEvent {
        PgEvent::DownloadFile {
            file_name: "documents.zip".to_string(),
            download_path: "/generate/nl".to_string(),
        }
    }

    fn data_event() -> PgEvent {
        PgEvent::DeleteCandidateList(CandidateListId::new())
    }

    /// The absolute cap stops data writes, but not session events or reads
    /// (nothing in this module gates reads): a political group whose stream is
    /// capped can still log in and look at its data.
    #[tokio::test]
    async fn absolute_event_cap_stops_data_writes_but_not_sessions_or_reads() {
        let limits = RateLimits::new_for_test(0, 0, 3, SignedDuration::from_mins(1));
        let store = store_with_events(limits, 3, SignedDuration::from_hours(24 * 30));

        let err = store
            .update(data_event())
            .await
            .expect_err("cap must be enforced");
        assert!(
            matches!(err, AppError::EventLimitReached { max: 3 }),
            "got {err:?}"
        );

        store.update(PgEvent::Login).await.expect("login is exempt");
        store
            .update(PgEvent::Logout)
            .await
            .expect("logout is exempt");

        // Reads never pass through the limit check, so the stream stays
        // viewable while the cap is in force.
        assert_eq!(
            store.snapshot().get_political_group().appellation,
            crate::test_utils::sample_political_group().appellation
        );
    }

    /// Below the cap, writes go through.
    #[tokio::test]
    async fn absolute_event_cap_allows_writes_below_the_maximum() {
        let limits = RateLimits::new_for_test(0, 0, 4, SignedDuration::from_mins(1));
        let store = store_with_events(limits, 3, SignedDuration::from_hours(24 * 30));

        store.update(data_event()).await.expect("below the cap");
    }

    /// The sliding window counts every event, and only the recent ones.
    #[tokio::test]
    async fn event_window_limit_blocks_a_burst_and_expires() {
        let limits = RateLimits::new_for_test(0, 2, 0, SignedDuration::from_mins(1));

        let recent = store_with_events(limits, 2, SignedDuration::from_secs(30));
        let err = recent
            .update(data_event())
            .await
            .expect_err("window limit must be enforced");
        assert!(
            matches!(
                err,
                AppError::TooManyEvents { max: 2, window } if window == SignedDuration::from_mins(1)
            ),
            "got {err:?}"
        );

        let expired = store_with_events(limits, 2, SignedDuration::from_secs(61));
        expired
            .update(data_event())
            .await
            .expect("events outside the window no longer count");
    }

    /// The download limit only counts (and only blocks) downloads: other
    /// changes keep working while it is in force.
    #[tokio::test]
    async fn download_limit_blocks_only_downloads() {
        let limits = RateLimits::new_for_test(2, 0, 0, SignedDuration::from_mins(1));
        let store = store_with_events(limits, 0, SignedDuration::ZERO);

        store.update(download_event()).await.expect("first");
        store.update(download_event()).await.expect("second");

        let err = store
            .update(download_event())
            .await
            .expect_err("download limit must be enforced");
        assert!(
            matches!(err, AppError::TooManyDownloads { max: 2, .. }),
            "got {err:?}"
        );

        store
            .update(data_event())
            .await
            .expect("other changes are unaffected");
    }

    /// Paper corrections are recorded by the committee on the CSB stream and
    /// are not rate limited.
    #[tokio::test]
    async fn paper_corrections_are_not_rate_limited() -> Result<(), AppError> {
        let store = crate::test_utils::paper_corrections_store().await?;

        for _ in 0..5 {
            store.update(download_event()).await?;
        }

        Ok(())
    }

    /// Only another paper correction makes a paper-corrections handle stale.
    #[tokio::test]
    async fn a_stale_paper_correction_is_refused() -> Result<(), AppError> {
        let csb_store = crate::CsbStore::new_for_test();
        csb_store.update(CsbAction::import_for_test_in(&[])).await?;
        let ours = csb_store.paper_corrections();
        let theirs = csb_store.paper_corrections();

        csb_store.update(CsbAction::SetFinished(true)).await?;
        ours.update(data_event()).await?;
        ours.update(data_event()).await?;

        let err = theirs.update(data_event()).await.unwrap_err();
        assert!(matches!(err, AppError::Conflict), "got {err:?}");
        assert_eq!(csb_store.snapshot().last_event_id(), 4);

        Ok(())
    }

    /// A refused write emits the monitoring marker.
    #[tracing_test::traced_test]
    #[tokio::test]
    async fn a_limit_hit_logs_a_monitoring_marker() {
        let limits = RateLimits::new_for_test(0, 1, 0, SignedDuration::from_mins(1));
        let store = store_with_events(limits, 1, SignedDuration::from_secs(1));

        store.update(data_event()).await.expect_err("limit hit");

        assert!(logs_contain("rate_limit.hit"));
        assert!(logs_contain("limit=\"events\""));
    }

    /// A store built by the middleware carries the configured limits.
    #[tokio::test]
    async fn with_limits_overrides_the_defaults() {
        let limits = RateLimits::new_for_test(0, 1, 0, SignedDuration::from_mins(1));
        let store = PgStore::new_for_test().with_limits(limits);

        store.update(data_event()).await.expect("first");
        assert!(store.update(data_event()).await.is_err());
    }

    /// The hard maximum guards a political group's own data; paper
    /// corrections must be able to record an over-long list as handed in.
    #[tokio::test]
    async fn candidate_limit_is_lifted_while_correcting() -> Result<(), AppError> {
        assert_eq!(PgStore::new_for_test().candidate_limit(), MAX_CANDIDATES);
        assert_eq!(
            crate::test_utils::paper_corrections_store()
                .await?
                .candidate_limit(),
            usize::MAX
        );

        Ok(())
    }

    /// Lists and substitute submitters are capped at the write boundary; only
    /// inserts count, so a stream at a cap stays editable.
    #[tokio::test]
    async fn collection_caps_refuse_further_inserts() -> Result<(), AppError> {
        use crate::structs::{
            candidate_lists::CandidateList,
            list_submitters::{ListSubmitter, ListSubmitterId},
        };

        let store = PgStore::new_for_test();
        let list = || CandidateList {
            id: CandidateListId::new(),
            ..Default::default()
        };
        for _ in 0..MAX_CANDIDATE_LISTS {
            list().create(&store).await?;
        }
        let err = list().create(&store).await.unwrap_err();
        assert!(
            matches!(
                err,
                AppError::TooManyCandidateLists {
                    max: MAX_CANDIDATE_LISTS
                }
            ),
            "got {err:?}"
        );

        let substitute = || ListSubmitter {
            id: ListSubmitterId::new(),
            ..Default::default()
        };
        for _ in 0..MAX_SUBSTITUTE_SUBMITTERS {
            substitute().create_substitute(&store).await?;
        }
        let err = substitute().create_substitute(&store).await.unwrap_err();
        assert!(
            matches!(
                err,
                AppError::TooManySubstituteSubmitters {
                    max: MAX_SUBSTITUTE_SUBMITTERS
                }
            ),
            "got {err:?}"
        );

        store
            .update(data_event())
            .await
            .expect("other changes are unaffected");
        Ok(())
    }

    #[tokio::test]
    async fn name_authorisation_cap_refuses_only_inserts() -> Result<(), AppError> {
        use crate::{
            structs::name_authorisations::NameAuthorisationId,
            test_utils::sample_name_authorisation,
        };

        let store = PgStore::new_for_test();
        let first = sample_name_authorisation(NameAuthorisationId::new());
        first.create(&store).await?;
        for _ in 1..MAX_NAME_AUTHORISATIONS {
            sample_name_authorisation(NameAuthorisationId::new())
                .create(&store)
                .await?;
        }

        let extra = sample_name_authorisation(NameAuthorisationId::new());
        let err = extra.create(&store).await.unwrap_err();
        assert!(matches!(
            err,
            AppError::TooManyNameAuthorisations {
                max: MAX_NAME_AUTHORISATIONS
            }
        ));
        assert_eq!(
            store.snapshot().get_name_authorisations().len(),
            MAX_NAME_AUTHORISATIONS
        );

        first.update(&store).await?;
        first.delete(&store).await?;
        extra.create(&store).await?;
        Ok(())
    }

    #[tokio::test]
    async fn name_authorisation_cap_is_lifted_while_correcting() -> Result<(), AppError> {
        use crate::{
            structs::name_authorisations::NameAuthorisationId,
            test_utils::{paper_corrections_store, sample_name_authorisation},
        };

        let store = paper_corrections_store().await?;
        for _ in 0..=MAX_NAME_AUTHORISATIONS {
            sample_name_authorisation(NameAuthorisationId::new())
                .create(&store)
                .await?;
        }
        assert!(store.snapshot().get_name_authorisations().len() > MAX_NAME_AUTHORISATIONS);
        Ok(())
    }
}
