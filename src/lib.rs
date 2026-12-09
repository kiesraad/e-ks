//! Application architecture overview and core types.
//!
//! This application uses event sourcing (see `https://en.wikipedia.org/wiki/Event_sourcing`)
//! with Axum for HTTP routing and Askama for HTML templates.
//!
//! For a more detailed technical overview, see `docs/code-architecture.md`
//! (`https://github.com/kiesraad/e-KS/blob/main/docs/code-architecture.md`).
//!
//! **Persistence configuration**
//! - `STORAGE_URL` selects the persistence backend used by [`PgStore`].
//! - Supported scheme `memory:` disables persistence (in-memory only).
//! - Supported scheme `postgres://` or `postgresql://` uses PostgreSQL (requires the `database` feature).
//! - Default (dev) is `postgres://eks@localhost/eks` (see [`Config`]).
//!
//! **Core structs and relationships**
//! - [`AppState`]: application state container shared by request handlers. Owns config,
//!   a `StoreRegistry<PgStoreData>` for per-stream data, and the
//!   [`SessionStore`] for active sessions.
//! - [`PgStoreData`]: the domain projection for a single stream. It is the
//!   in-memory state updated by [`PgEvent`] through `StoreData::apply`.
//! - `Store<D>`: generic event-sourced store wrapper around type parameter `D`
//!   implementing `StoreData`. It owns
//!   a persistence backend (database/memory) and a shared data handle.
//! - [`PgStore`]: the handle the PG handlers use: reads from a `Store<PgStoreData>`,
//!   writes to the political group's stream, or to the CSB stream in
//!   paper-corrections mode.
//! - `StoreRegistry<D>`: cache/registry that creates and reuses `Store<D>` instances
//!   per stream ID (scoped to BSN + election).
//! - [`PgEvent`]: domain event enum driving updates to [`PgStoreData`].
//!
//! **Event integrity & confidentiality**
//! - Event payloads are encrypted at rest (AES-256-GCM, a random key per stream,
//!   wrapped by a master key) for the database backend; see `crypto`.
//! - Persisted events form a hash chain: each event hashes the previous event's
//!   hash plus its own metadata and stored body, making tampering detectable.
//! - Generated PDFs/exports embed the current event ID and chain hash (shown in
//!   the PDF footer), so a document can be tied back to the exact event it was
//!   rendered from.
//!
//! **Directory layout (high level)**
//! - `src/pg/`: political group section domain modules (candidates, candidate_lists,
//!   persons, etc), plus the HTML error-page renderer.
//! - `src/csb/`: central voting bureau section (import, pre-submission, examination, monitoring).
//! - `src/structs/`: shared domain model structs used by both `pg` and `csb`.
//! - `src/app/`: [`AppState`], the top-level route wiring (see [`router`]), the
//!   auth-service login/logout hooks, and the HTTP middleware that needs
//!   [`AppState`] (session/store, health, proxy, eks_key, dev login).
//! - `src/auth/`: authentication, the session model, and session storage (see [`Session`], [`SessionStore`]).
//! - `src/core/`: shared configuration, logging, server setup, and core helpers (see [`Config`], [`logging`], [`server`]).
//! - `src/store/`: generic event store, persistence, and registry logic.
//! - `src/projection/`: the projections on that store ([`PgStoreData`],
//!   `CsbStoreData`, `CsbMainStoreData`) and their handles ([`PgStore`], `CsbStore`).
//!
//! **PG module layout (per-domain)**
//! Most `src/pg/<domain>/` modules follow a similar structure:
//! - `pages/`: request handlers, typed paths, and routing glue for HTML flows.
//! - `forms/`: form structs, validation, and submission handling helpers.
//! - `extractors/`: custom request extractors and helper types for handlers.
//! - `structs/`: domain model types used only by this section; shared ones live
//!   in `src/structs/<domain>/` and are re-exported from the domain's `mod.rs`.
//! - `components/`: shared UI/template fragments used across pages.
//! - `mod.rs`: re-exports and module-level wiring.
//!
//! This layout keeps domain-specific routing and UI close to each other while
//! sharing generic infrastructure via `core`, `auth`, `app`, and `store`.

// The browser build mounts only the political group section; what it shares
// with the committee section stays compiled but is partly unused there.
#![cfg_attr(web, allow(dead_code, unused_imports))]

#[cfg(feature = "acme")]
mod acme;
mod app;
mod auth;
mod core;
#[cfg(not(web))]
mod csb;
mod error;
mod form;
mod pg;
mod projection;
mod store;
mod structs;
mod utils;
mod view;

#[cfg(not(web))]
pub use app::router;

// `pub` because the `pdf_diff` development tool renders the PDF models (from
// their example inputs) through this module.
pub mod models;

#[cfg(feature = "fixtures")]
mod fixtures;

// The crate's public API is exactly what the binaries need; everything
// else is re-exported `pub(crate)` so the flat `crate::X` import style keeps
// working internally without growing the external interface.
#[cfg(feature = "acme")]
pub use acme::{create_acme_account, parse_acme_account_credentials, start_acme_renewal};
#[cfg(not(web))]
pub use app::AppState;
pub use app::browser;
pub use auth::session_store::run_session_sweeper;
#[cfg(not(web))]
pub use core::server;
pub use core::{Config, CsbIpAllowList, ProxyProtocolPeers, logging};
pub use error::AppError;
pub use store::{run_db_prober, run_store_cache_sweeper};

#[cfg(feature = "acme")]
pub(crate) use acme::AcmeStore;
#[cfg(feature = "acme")]
pub(crate) use core::AcmeConfig;

#[cfg(not(web))]
pub(crate) use app::middleware::{
    csb_ip_allow_list_middleware, csb_store_middleware, db_gate_middleware, eks_key_middleware,
    health_router, lb_health_router, session_middleware, store_middleware,
};
pub(crate) use pg::{
    audit_log, candidate_lists, candidates, common, csrf_rejection_response, finalise,
    list_designation, list_submitters, name_authorisations, persons, political_groups,
    render_error_pages, render_session_error_pages, substitute_list_submitters,
};
pub(crate) use projection::{
    AppRequestState, CsbAction, CsbMainAction, CsbMainStore, CsbMainStoreData, CsbMainStream,
    CsbStore, CsbStoreData, CsbStream, PgEvent, PgStore, PgStoreData,
};
pub use projection::{CsbEvent, CsbMainEvent};

#[cfg(all(not(feature = "memory-serve"), not(web)))]
pub(crate) use app::middleware::proxy_handler;
// `pub` because the `eks` binary's tests reference `eks::SESSION_COOKIE_NAME`.
#[cfg(not(web))]
pub(crate) use auth::pending_request_store::PendingRequestStore;
pub use auth::session_extractor::SESSION_COOKIE_NAME;
pub(crate) use auth::{
    csb_user::{CsbUser, HasCsbUser},
    derive_id::IdDeriver,
    session::{Session, SessionExpiry},
    session_store::SessionStore,
    session_user::SessionUser,
};
#[cfg(feature = "tls")]
pub(crate) use core::TlsConfig;
#[cfg(not(web))]
pub(crate) use core::http_trace;
pub(crate) use core::{
    AnyLocale, CredentialId, CsbUsername, CsbWebauthnConfig, ElectionConfig, ElectionType,
    ElectoralDistrict, HtmlTemplate, Locale, LocaleValues, Province, RateLimit, RateLimits, Scope,
    WaterCouncil,
    constants::{
        self, MAX_CANDIDATE_LISTS, MAX_CANDIDATES, MAX_NAME_AUTHORISATIONS, MAX_PERSONS,
        MAX_SUBSTITUTE_SUBMITTERS,
    },
    translate,
};
#[cfg(not(web))]
pub(crate) use csb::CsbContext;
pub(crate) use error::AppResponse;
pub(crate) use form::{Form, Json, Query, ReorderPayload, SwitchElectionForm, TokenValue};
pub(crate) use store::{DbHealth, Event};
pub(crate) use utils::{
    OptionAsStrExt, OptionStringExt, Overlay, QueryParamState, abbreviate_str, overlay_active,
    pagination, redirect_success, redirect_to_referer, success_alert_requested, transparent_string,
};
// Askama resolves custom filters from the enclosing module scope, so template
// modules do `use crate::filters`.
pub(crate) use view::{Context, ErrorPage, SessionPageValues, filters};

#[cfg(test)]
mod test_support;
#[cfg(test)]
pub(crate) use test_support::{brp_stub, test_utils};

pub(crate) use store::{EventHashPrefix, StreamId, crypto};
