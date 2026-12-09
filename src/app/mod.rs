//! Composition root: the application state, the top-level route wiring, and the
//! HTTP middleware that injects state into requests.
#[cfg(not(web))]
mod auth;
pub mod browser;
mod common_router;
#[cfg(not(web))]
pub mod middleware;
#[cfg(not(web))]
pub mod router;
#[cfg(not(web))]
mod state;

#[cfg(not(web))]
pub use state::AppState;
