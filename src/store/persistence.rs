//! Persistence backends for the event store.

use jiff::Timestamp;
use serde::{Serialize, de::DeserializeOwned};
use std::sync::Arc;

#[cfg(feature = "database")]
use crate::crypto::{StreamKey, WrappedKey};
use crate::{AppError, ElectionConfig, Scope, StreamId, crypto::MasterKey, utils::StorageScheme};

use super::{
    Store, StoreData, StoreEvent, StreamMeta, chain_hash, encoding,
    memory::{self, MemoryStore},
    store_handle::StoreBackend,
};

#[cfg(feature = "database")]
use super::database::{self, load_from_database, update_in_database};

/// Everything a backend records when a stream is first created. Backends
/// store `encrypted_key` as-is; wrapping and unwrapping stay in this module.
#[cfg(feature = "database")]
pub(crate) struct NewStream {
    pub stream_id: StreamId,
    pub election: ElectionConfig,
    pub scope: Scope,
    /// Fresh stream key, wrapped by the master key.
    pub encrypted_key: WrappedKey,
}

#[cfg(feature = "database")]
impl NewStream {
    /// Generate and wrap a fresh stream key for a stream to be created.
    fn generate(
        stream_id: StreamId,
        election: ElectionConfig,
        scope: Scope,
        master: &MasterKey,
    ) -> Result<Self, AppError> {
        let encrypted_key = master.wrap_key(&StreamKey::generate(), stream_id, election)?;
        Ok(Self {
            stream_id,
            election,
            scope,
            encrypted_key,
        })
    }
}

/// Persistence backend selection for a store.
#[derive(Clone, Debug)]
pub enum StorePersistence {
    /// PostgreSQL-backed persistence using a shared connection pool.
    #[cfg(feature = "database")]
    Database(sqlx::PgPool),
    /// In-memory only (no durable persistence). Carries a shared index of stream
    /// scopes and event hashes so lookups resolve like the other backends.
    Memory(MemoryStore),
}

impl StorePersistence {
    /// Build a persistence backend from a storage URL.
    pub fn from_storage_url(storage_url: &str) -> Result<Self, AppError> {
        match StorageScheme::parse(storage_url)? {
            StorageScheme::Memory => Ok(StorePersistence::Memory(MemoryStore::default())),
            StorageScheme::Postgres => {
                #[cfg(feature = "database")]
                {
                    let pool = sqlx::PgPool::connect_lazy(storage_url)?;
                    Ok(StorePersistence::Database(pool))
                }
                #[cfg(not(feature = "database"))]
                {
                    Err(crate::utils::database_disabled_error())
                }
            }
        }
    }

    /// Initialize the selected persistence backend (migrations, etc).
    pub async fn init(&self) -> Result<(), AppError> {
        match self {
            #[cfg(feature = "database")]
            StorePersistence::Database(pool) => {
                #[cfg(feature = "migrations")]
                if let Err(err) = database::migrate(pool).await {
                    tracing::warn!(
                        "initial database migration failed; \
                         starting anyway and retrying in the background: {err}"
                    );
                }
                let _ = pool;
            }
            StorePersistence::Memory(_) => {}
        }

        Ok(())
    }

    /// Ensure the stream exists (recording `scope` on first creation) and
    /// resolve this persistence target into a [`StoreBackend`]. The database
    /// backend gets the stream's cipher, unwrapped with `master`; the
    /// in-memory backend has none.
    pub(crate) async fn into_backend_for_stream(
        self,
        stream_id: StreamId,
        election: ElectionConfig,
        scope: Scope,
        master: &MasterKey,
    ) -> Result<StoreBackend, AppError> {
        #[cfg(not(feature = "database"))]
        let _ = master;

        match self {
            #[cfg(feature = "database")]
            StorePersistence::Database(pool) => {
                let new = NewStream::generate(stream_id, election, scope, master)?;
                // An existing stream keeps the key it was created with, so
                // unwrap the stored key, not the generated one.
                let wrapped = database::ensure_stream(&pool, &new).await?;
                let cipher = master.unwrap_key(&wrapped, stream_id, election)?.cipher();
                Ok(StoreBackend::Database {
                    pool,
                    cipher: Box::new(cipher),
                })
            }
            StorePersistence::Memory(store) => {
                memory::ensure_stream(&store, stream_id, election, scope);
                Ok(StoreBackend::Memory { store })
            }
        }
    }

    /// List every `(stream_id, election)` stream with the given scope.
    ///
    /// The database backend reads each stream's recorded scope. The in-memory
    /// backend tracks each stream's scope in its shared index and lists the
    /// non-empty streams matching `scope`.
    pub async fn streams_by_scope(
        &self,
        scope: Scope,
    ) -> Result<Vec<(StreamId, ElectionConfig)>, AppError> {
        match self {
            #[cfg(feature = "database")]
            StorePersistence::Database(pool) => {
                super::database::streams_by_scope(pool, scope).await
            }
            StorePersistence::Memory(store) => Ok(memory::streams_by_scope(store, scope)),
        }
    }

    /// List [`StreamMeta`] for every stream with the given scope, reading only
    /// each backend's index. The in-memory backend keeps no timestamps.
    pub async fn stream_metadata_by_scope(
        &self,
        scope: Scope,
    ) -> Result<Vec<StreamMeta>, AppError> {
        match self {
            #[cfg(feature = "database")]
            StorePersistence::Database(pool) => {
                super::database::stream_metadata_by_scope(pool, scope).await
            }
            StorePersistence::Memory(store) => Ok(memory::stream_metadata_by_scope(store, scope)),
        }
    }

    /// List the elections under the given stream that have persisted events.
    pub async fn elections_for_stream(
        &self,
        stream_id: StreamId,
    ) -> Result<Vec<ElectionConfig>, AppError> {
        match self {
            #[cfg(feature = "database")]
            StorePersistence::Database(pool) => {
                super::database::elections_for_stream(pool, stream_id).await
            }
            StorePersistence::Memory(store) => Ok(memory::elections_for_stream(store, stream_id)),
        }
    }

    /// Locate the political-group event whose chain hash begins with
    /// `hash_prefix`, returning its `(stream_id, election, event_id)`.
    ///
    /// The database backend indexes events by hash and restricts the lookup to
    /// political-group streams. The in-memory backend scans its shared index,
    /// likewise restricted to political-group streams.
    pub async fn find_event_by_hash_prefix(
        &self,
        hash_prefix: &[u8],
    ) -> Result<Option<(StreamId, ElectionConfig, usize)>, AppError> {
        match self {
            #[cfg(feature = "database")]
            StorePersistence::Database(pool) => {
                database::find_event_by_hash_prefix(pool, hash_prefix).await
            }
            StorePersistence::Memory(store) => {
                memory::find_event_by_hash_prefix(store, hash_prefix)
            }
        }
    }

    /// Verify the persistence backend is reachable. For the database backend
    /// this acquires a connection and runs `SELECT 1`; the in-memory backend is
    /// always reachable.
    pub async fn health_check(&self) -> Result<(), AppError> {
        match self {
            #[cfg(feature = "database")]
            StorePersistence::Database(pool) => {
                sqlx::query("SELECT 1").execute(pool).await?;
                Ok(())
            }
            StorePersistence::Memory(_) => Ok(()),
        }
    }

    pub async fn migrate(&self) -> Result<(), AppError> {
        match self {
            #[cfg(feature = "database")]
            StorePersistence::Database(_pool) => {
                #[cfg(feature = "migrations")]
                database::migrate(_pool).await?;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Verify the persistence backend is ready to serve: reachable with its
    /// schema present.
    pub async fn verify_ready(&self) -> Result<(), AppError> {
        match self {
            #[cfg(feature = "database")]
            StorePersistence::Database(pool) => database::verify_schema(pool).await,
            other => other.health_check().await,
        }
    }
}

impl<D> Store<D>
where
    D: StoreData,
{
    /// Create a new store for a stream using an already-initialized persistence
    /// backend. Scope and wrapped key are recorded on first creation.
    pub async fn new_for_stream_with_persistence(
        persistence: StorePersistence,
        stream_id: StreamId,
        election: ElectionConfig,
        master: &MasterKey,
    ) -> Result<Self, AppError> {
        Self::new_for_stream_in_scope(persistence, stream_id, election, D::scope(), master).await
    }

    /// As [`Self::new_for_stream_with_persistence`], recording `scope` instead
    /// of the projection's own.
    pub async fn new_for_stream_in_scope(
        persistence: StorePersistence,
        stream_id: StreamId,
        election: ElectionConfig,
        scope: Scope,
        master: &MasterKey,
    ) -> Result<Self, AppError> {
        let backend = persistence
            .into_backend_for_stream(stream_id, election, scope, master)
            .await?;

        Ok(Store {
            stream_id,
            election,
            backend,
            data: Arc::new(parking_lot::RwLock::new(Arc::default())),
        })
    }

    #[cfg(feature = "database")]
    /// Create a new store backed by the provided database pool for a (stream, election).
    pub async fn new_with_pool_for_stream(
        pool: sqlx::PgPool,
        stream_id: StreamId,
        election: ElectionConfig,
        master: &MasterKey,
    ) -> Result<Self, AppError> {
        let persistence = StorePersistence::Database(pool);
        persistence.init().await?;
        Self::new_for_stream_with_persistence(persistence, stream_id, election, master).await
    }
}

/// Attempts before [`Store::update_when`] gives up on a stream that keeps
/// moving under it; beyond this the caller fails closed rather than spin.
const UPDATE_WHEN_ATTEMPTS: usize = 3;

impl<D> Store<D>
where
    D: StoreData,
    D::Event: Serialize + DeserializeOwned,
{
    /// Load and replay persisted events into the in-memory store.
    pub async fn load(&self) -> Result<(), AppError> {
        match &self.backend {
            #[cfg(feature = "database")]
            StoreBackend::Database { pool, cipher } => {
                load_from_database(self, pool, cipher).await?;
            }
            // The in-memory projection is the only copy of the events, so there
            // is nothing to replay back into it, unless a journal kept them.
            StoreBackend::Memory { store } => {
                if let Some(journal) = store.journal() {
                    let mut data = self.data.write();
                    for event in journal.take_events(self.stream_id, self.election)? {
                        let (id, hash) = (event.event_id, event.hash);
                        memory::record_event(store, self.stream_id, self.election, id, hash);
                        Arc::make_mut(&mut data).apply(event);
                    }
                }
            }
        }

        Ok(())
    }

    /// Persist an event and apply it to the in-memory store.
    pub async fn update(&self, event: D::Event) -> Result<(), AppError> {
        self.append(event, None).await
    }

    /// [`Self::update`], refused with [`AppError::Conflict`] when the stream
    /// moved past `expected_last_event_id` since the caller read it.
    pub async fn update_if_unchanged(
        &self,
        event: D::Event,
        expected_last_event_id: usize,
    ) -> Result<(), AppError> {
        self.append(event, Some(expected_last_event_id)).await
    }

    /// Append the event `decide` derives from the projection, as one step
    /// with that decision: the append is refused when the stream moved since
    /// the snapshot `decide` saw, and the decision is then made again on the
    /// fresh projection, up to [`UPDATE_WHEN_ATTEMPTS`] times. `Ok(false)`
    /// means `decide` declined or the stream kept moving.
    pub async fn update_when(
        &self,
        mut decide: impl FnMut(&D) -> Option<D::Event>,
    ) -> Result<bool, AppError> {
        for _ in 0..UPDATE_WHEN_ATTEMPTS {
            let data = self.snapshot();
            let Some(event) = decide(&data) else {
                return Ok(false);
            };
            // A refused append has already caught the projection up.
            match self.append(event, Some(data.last_event_id())).await {
                Ok(()) => return Ok(true),
                Err(AppError::Conflict) => continue,
                Err(err) => return Err(err),
            }
        }
        tracing::warn!(stream_id = %self.stream_id, "event not recorded: stream kept changing");
        Ok(false)
    }

    async fn append(&self, event: D::Event, expected: Option<usize>) -> Result<(), AppError> {
        match &self.backend {
            #[cfg(feature = "database")]
            StoreBackend::Database { pool, cipher } => {
                update_in_database(self, pool, cipher, event, expected).await
            }
            StoreBackend::Memory { store } => {
                let mut data = self.data.write();
                super::check_expected_event_id(expected, data.last_event_id())?;
                let event_id = data.last_event_id() + 1;
                let created_at = Timestamp::now();
                let prev_hash = data.last_event_hash();
                // Nothing is persisted, so the chain hash is over the plain encoding.
                let body = encoding::encode(&event)?;
                let hash = chain_hash(&prev_hash, event_id, created_at, &body);
                // Record the hash in the shared index so cross-stream lookups
                // (by scope, by hash prefix) resolve like the other backends.
                memory::record_event(store, self.stream_id, self.election, event_id, hash);
                let event = StoreEvent {
                    event_id,
                    payload: event,
                    created_at,
                    hash,
                };
                if let Some(journal) = store.journal() {
                    journal.put_event(self.stream_id, self.election, &event)?;
                }
                Arc::make_mut(&mut data).apply(event);

                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Scope;

    const TEST_ELECTION: ElectionConfig = ElectionConfig::EK27;

    #[test]
    fn from_storage_url_accepts_memory() {
        let persistence = StorePersistence::from_storage_url("memory://").unwrap();

        assert!(matches!(persistence, StorePersistence::Memory(_)));
    }

    /// The file backend is gone; a stale `local://` must fail loudly.
    #[test]
    fn from_storage_url_rejects_local() {
        let err = StorePersistence::from_storage_url("local:///var/lib/eks").unwrap_err();
        assert!(matches!(err, AppError::ConfigLoadError(_)));
    }

    #[test]
    fn from_storage_url_rejects_invalid_url() {
        let err = StorePersistence::from_storage_url("not a url").unwrap_err();
        match err {
            AppError::ConfigLoadError(_) => {}
            _ => panic!("expected config load error"),
        }
    }

    #[test]
    fn from_storage_url_rejects_unsupported_scheme() {
        let err = StorePersistence::from_storage_url("s3://bucket/key").unwrap_err();
        match err {
            AppError::ConfigLoadError(_) => {}
            _ => panic!("expected config load error"),
        }
    }

    #[derive(Default, Clone)]
    struct TestData {
        events: Vec<StoreEvent<usize>>,
        applied: Vec<usize>,
    }

    impl StoreData for TestData {
        type Event = usize;

        fn apply(&mut self, event: StoreEvent<Self::Event>) {
            self.applied.push(event.payload);
            self.events.push(event);
        }

        fn events(&self) -> &[StoreEvent<Self::Event>] {
            &self.events
        }

        fn scope() -> Scope {
            Scope::PoliticalGroup
        }
    }

    fn test_store() -> Store<TestData> {
        Store::new_temp(StreamId::new(), TEST_ELECTION, Arc::default())
    }

    #[tokio::test]
    async fn update_in_memory_increments_event_id() -> Result<(), AppError> {
        let store = test_store();

        store.update(10).await?;
        store.update(11).await?;

        let data = store.snapshot();
        assert_eq!(data.last_event_id(), 2);
        assert_eq!(data.applied, vec![10, 11]);

        Ok(())
    }

    /// A journal makes the in-memory backend durable: a new process that is
    /// handed the journal's records replays the stream as it was.
    #[tokio::test]
    async fn journal_restores_a_memory_stream_after_a_restart() -> Result<(), AppError> {
        use crate::store::{Journal, MemoryStore};

        let secret = secrecy::SecretString::from("journal-secret");
        let master = MasterKey::new(&secret);
        let stream_id = StreamId::new();
        let open = |journal: &Journal| {
            Store::<TestData>::new_for_stream_with_persistence(
                StorePersistence::Memory(MemoryStore::with_journal(journal.clone())),
                stream_id,
                TEST_ELECTION,
                &master,
            )
        };

        let journal = Journal::open(&secret, []);
        let store = open(&journal).await?;
        store.update(10).await?;
        store.update(11).await?;
        let last_hash = store.snapshot().last_event_hash();

        let journal = Journal::open(&secret, journal.take_pending());
        let restarted = open(&journal).await?;
        restarted.load().await?;
        // A second load finds nothing left to replay.
        restarted.load().await?;

        let data = restarted.snapshot();
        assert_eq!(data.applied, vec![10, 11]);
        assert_eq!(data.last_event_hash(), last_hash);
        // The restored stream is listed, and appends where it left off.
        let persistence = StorePersistence::Memory(match &restarted.backend {
            StoreBackend::Memory { store } => store.clone(),
            #[cfg(feature = "database")]
            StoreBackend::Database { .. } => unreachable!("memory store"),
        });
        assert_eq!(
            persistence.elections_for_stream(stream_id).await?,
            vec![TEST_ELECTION]
        );
        restarted.update(12).await?;
        assert_eq!(restarted.snapshot().last_event_id(), 3);
        assert_eq!(journal.take_pending().len(), 1);

        Ok(())
    }

    /// The decision is made on the projection the event lands on: a stream
    /// that moved after the snapshot gets the decision made again on the new
    /// one, and a declined decision leaves the stream untouched.
    #[tokio::test]
    async fn update_when_decides_on_the_projection_it_appends_to() -> Result<(), AppError> {
        let store = test_store();
        store.update(10).await?;

        let mut seen = Vec::new();
        let recorded = store
            .update_when(|data| {
                seen.push(data.last_event_id());
                if seen.len() == 1 {
                    // Another writer lands between the snapshot and the append.
                    store.write().apply(StoreEvent {
                        event_id: 2,
                        payload: 20,
                        created_at: Timestamp::now(),
                        hash: super::super::GENESIS_HASH,
                    });
                }
                Some(data.last_event_id() * 100)
            })
            .await?;
        assert!(recorded);
        assert_eq!(seen, vec![1, 2]);
        assert_eq!(store.snapshot().applied, vec![10, 20, 200]);

        let declined = store.update_when(|_| None).await?;
        assert!(!declined);
        assert_eq!(store.snapshot().last_event_id(), 3);

        Ok(())
    }

    #[cfg(feature = "database")]
    mod database {
        use super::*;
        use secrecy::SecretString;
        use sqlx::PgPool;

        fn test_master() -> MasterKey {
            MasterKey::new(&SecretString::from("test-secret"))
        }

        /// Database persistence over the test pool, schema in place.
        async fn persistence(pool: PgPool) -> Result<StorePersistence, AppError> {
            #[cfg(feature = "migrations")]
            crate::store::database::migrate(&pool).await?;
            Ok(StorePersistence::Database(pool))
        }

        async fn open(
            persistence: &StorePersistence,
            stream_id: StreamId,
            master: &MasterKey,
        ) -> Result<Store<TestData>, AppError> {
            Store::new_for_stream_with_persistence(
                persistence.clone(),
                stream_id,
                TEST_ELECTION,
                master,
            )
            .await
        }

        #[cfg_attr(not(feature = "db-tests"), ignore = "requires database")]
        #[sqlx::test(migrations = false)]
        async fn correct_key_loads_persisted_events(pool: PgPool) -> Result<(), AppError> {
            let persistence = persistence(pool).await?;
            let master = test_master();
            let stream_id = StreamId::new();

            let store = open(&persistence, stream_id, &master).await?;
            store.update(10).await?;
            store.update(20).await?;

            let fresh = open(&persistence, stream_id, &master).await?;
            fresh.load().await?;

            let data = fresh.snapshot();
            assert_eq!(data.last_event_id(), 2);
            assert_eq!(data.applied, vec![10, 20]);

            Ok(())
        }

        #[cfg_attr(not(feature = "db-tests"), ignore = "requires database")]
        #[sqlx::test(migrations = false)]
        async fn stream_metadata_by_scope_reports_counts_and_timestamps(
            pool: PgPool,
        ) -> Result<(), AppError> {
            let persistence = persistence(pool).await?;
            let stream_id = StreamId::new();

            let store = open(&persistence, stream_id, &test_master()).await?;
            store.update(10).await?;
            store.update(20).await?;

            let meta = persistence
                .stream_metadata_by_scope(Scope::PoliticalGroup)
                .await?;
            assert_eq!(meta.len(), 1);
            let entry = &meta[0];
            assert_eq!(entry.stream_id, stream_id);
            assert_eq!(entry.event_count, 2);
            let created = entry.created_at.expect("created timestamp");
            let last = entry.last_event_at.expect("last timestamp");
            assert!(created <= last);

            assert!(
                persistence
                    .stream_metadata_by_scope(Scope::CentralElectoralCommittee)
                    .await?
                    .is_empty()
            );

            Ok(())
        }

        #[cfg_attr(not(feature = "db-tests"), ignore = "requires database")]
        #[sqlx::test(migrations = false)]
        async fn wrong_secret_cannot_unwrap_stream_key(pool: PgPool) -> Result<(), AppError> {
            let persistence = persistence(pool).await?;
            let stream_id = StreamId::new();

            let store = open(&persistence, stream_id, &test_master()).await?;
            store.update(10).await?;

            let wrong_master = MasterKey::new(&SecretString::from("wrong-secret"));
            let Err(err) = open(&persistence, stream_id, &wrong_master).await else {
                panic!("store construction must fail with the wrong secret");
            };
            assert!(matches!(err, AppError::EventDecodeError(_)));

            Ok(())
        }

        #[cfg_attr(not(feature = "db-tests"), ignore = "requires database")]
        #[sqlx::test(migrations = false)]
        async fn events_copied_from_another_stream_cannot_be_read(
            pool: PgPool,
        ) -> Result<(), AppError> {
            let persistence = persistence(pool.clone()).await?;
            let master = test_master();
            let (stream_a, stream_b) = (StreamId::new(), StreamId::new());

            open(&persistence, stream_a, &master)
                .await?
                .update(42)
                .await?;
            let store_b = open(&persistence, stream_b, &master).await?;

            // stream_b has its own key, so stream_a's ciphertext must not decrypt.
            sqlx::query(
                "INSERT INTO events (stream_id, election, event_id, created_at, hash, payload)
                 SELECT $1, election, event_id, created_at, hash, payload
                 FROM events WHERE stream_id = $2",
            )
            .bind(stream_b.uuid())
            .bind(stream_a.uuid())
            .execute(&pool)
            .await?;

            let err = store_b
                .load()
                .await
                .expect_err("events encrypted with another stream's key must not load");
            assert!(matches!(err, AppError::EventDecodeError(_)));
            assert!(store_b.snapshot().applied.is_empty());

            Ok(())
        }

        #[cfg_attr(not(feature = "db-tests"), ignore = "requires database")]
        #[sqlx::test(migrations = false)]
        async fn transplanted_key_cannot_be_unwrapped(pool: PgPool) -> Result<(), AppError> {
            let persistence = persistence(pool.clone()).await?;
            let master = test_master();
            let (stream_a, stream_b) = (StreamId::new(), StreamId::new());

            open(&persistence, stream_a, &master).await?;

            // The wrap AAD binds the key to stream_a, so it must not unwrap for stream_b.
            sqlx::query(
                "INSERT INTO streams (stream_id, election, last_event_id, scope, encrypted_key)
                 SELECT $1, election, 0, scope, encrypted_key
                 FROM streams WHERE stream_id = $2",
            )
            .bind(stream_b.uuid())
            .bind(stream_a.uuid())
            .execute(&pool)
            .await?;

            let Err(err) = open(&persistence, stream_b, &master).await else {
                panic!("a transplanted key must not unwrap");
            };
            assert!(matches!(err, AppError::EventDecodeError(_)));

            Ok(())
        }

        #[cfg_attr(not(feature = "db-tests"), ignore = "requires database")]
        #[sqlx::test(migrations = false)]
        async fn ensure_stream_keeps_the_first_key(pool: PgPool) -> Result<(), AppError> {
            persistence(pool.clone()).await?;
            let master = test_master();
            let stream_id = StreamId::new();
            let new =
                || NewStream::generate(stream_id, TEST_ELECTION, Scope::PoliticalGroup, &master);

            let first = crate::store::database::ensure_stream(&pool, &new()?).await?;
            let second = crate::store::database::ensure_stream(&pool, &new()?).await?;

            // The second call returns the stored key, not its own fresh one.
            assert_eq!(first, second);

            Ok(())
        }
    }
}
