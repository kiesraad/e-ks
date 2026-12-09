//! The router state of the browser build: stores in memory, one local user.

use crate::{
    AppError, AppRequestState, Config, CsbMainStoreData, CsbMainStream, CsbStoreData, CsbStream,
    ElectionConfig, IdDeriver, PgStoreData, Scope, SessionStore, StreamId,
    crypto::MasterKey,
    projection::CSB_MAIN_STREAM_ID,
    store::{Store, StorePersistence, StoreRegistry},
};
#[cfg(not(web))]
use crate::{PendingRequestStore, structs::brp::BrpClient};

/// What the political group section needs of [`AppRequestState`]. The committee
/// registries only complete that contract: no route here reaches them.
#[derive(Clone)]
pub(super) struct BrowserState {
    config: &'static Config,
    sessions: SessionStore,
    id_deriver: IdDeriver,
    stores: StoreRegistry<PgStoreData>,
    csb_stores: StoreRegistry<CsbStoreData>,
    pre_submission_stores: StoreRegistry<CsbStoreData>,
    csb_main_stores: StoreRegistry<CsbMainStoreData>,
}

impl BrowserState {
    pub(super) fn new(config: Config, persistence: StorePersistence) -> Self {
        let master = MasterKey::new(&config.master_encryption_key);
        Self {
            sessions: SessionStore::default(),
            id_deriver: IdDeriver::new(&config.id_derivation_key),
            stores: StoreRegistry::with_persistence(persistence.clone(), master.clone()),
            csb_stores: StoreRegistry::with_persistence(persistence.clone(), master.clone()),
            pre_submission_stores: StoreRegistry::with_persistence_in_scope(
                persistence.clone(),
                master.clone(),
                Scope::PreSubmittedToCsb,
            ),
            csb_main_stores: StoreRegistry::with_persistence(persistence, master),
            config: Box::leak(Box::new(config)),
        }
    }
}

impl AppRequestState for BrowserState {
    fn config(&self) -> &'static Config {
        self.config
    }

    fn sessions(&self) -> &SessionStore {
        &self.sessions
    }

    fn id_deriver(&self) -> &IdDeriver {
        &self.id_deriver
    }

    #[cfg(not(web))]
    fn pending_requests(&self) -> &PendingRequestStore {
        unreachable!("the browser build has no login")
    }

    fn csb_store_registry(&self) -> &StoreRegistry<CsbStoreData> {
        &self.csb_stores
    }

    fn pre_submission_store_registry(&self) -> &StoreRegistry<CsbStoreData> {
        &self.pre_submission_stores
    }

    fn store_registry(&self) -> &StoreRegistry<PgStoreData> {
        &self.stores
    }

    fn csb_main_store_registry(&self) -> &StoreRegistry<CsbMainStoreData> {
        &self.csb_main_stores
    }

    #[cfg(not(web))]
    fn brp_client(&self) -> &BrpClient {
        unreachable!("the browser build has no BRP lookups")
    }

    async fn csb_store_for_stream(
        &self,
        stream_id: StreamId,
        election: ElectionConfig,
    ) -> Result<CsbStream, AppError> {
        self.csb_stores.get_or_create(stream_id, election).await
    }

    async fn csb_main_store(&self, election: ElectionConfig) -> Result<CsbMainStream, AppError> {
        self.csb_main_stores
            .get_or_create(CSB_MAIN_STREAM_ID, election)
            .await
    }

    async fn store_for_stream(
        &self,
        stream_id: StreamId,
        election: ElectionConfig,
        _load_fixtures: bool,
    ) -> Result<Store<PgStoreData>, AppError> {
        self.stores.get_or_create(stream_id, election).await
    }

    async fn existing_elections_for_stream(
        &self,
        stream_id: StreamId,
    ) -> Result<Vec<ElectionConfig>, AppError> {
        self.stores.elections_for_stream(stream_id).await
    }
}
