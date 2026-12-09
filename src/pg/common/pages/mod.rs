use axum::{
    Router,
    response::{IntoResponse, Response},
};
use axum_extra::routing::RouterExt;
#[cfg(not(web))]
use {
    auth_service::{AuthServiceState, AuthState},
    axum::{extract::FromRef, routing::get},
    axum_extra::routing::TypedPath,
};

#[cfg(not(web))]
use super::paths::{LoggedOutPath, LoginStartPath, LogoutPath};
use super::paths::{SelectElectionPath, SwitchElectionPath};

#[cfg(not(web))]
mod auth;
mod browser_logout;
mod hide_download_warning;
mod index;
mod not_found;
mod robots;
mod select_election;
#[cfg(not(web))]
mod session_expiry;
mod switch_election;
mod switch_locale;
mod well_known;

use crate::AppRequestState;

#[cfg(not(web))]
pub use auth::auth_failure_response;
pub use browser_logout::unreadable_data;
pub use not_found::not_found;

/// Where the political group pages send a committee session. The browser
/// build has no committee section, and so no such session.
fn committee_home() -> Response {
    #[cfg(not(web))]
    return axum::response::Redirect::to(&crate::csb::index::CsbIndexPath {}.to_string())
        .into_response();
    #[cfg(web)]
    crate::AppError::Unauthorised.into_response()
}

pub fn router<S: AppRequestState>() -> Router<S> {
    Router::new()
        .typed_get(index::index)
        .typed_post(hide_download_warning::hide_download_warning)
        .typed_get(switch_election::switch_election::<S>)
        .typed_post(switch_election::switch_election_submit::<S>)
}

/// The session-only routes of the browser build, which has no login or
/// session expiry; its `/logout` makes the browser forget the key.
pub fn browser_session_router<S: AppRequestState>() -> Router<S> {
    Router::new()
        .typed_post(switch_locale::switch_language::<S>)
        .typed_get(select_election::select_election::<S>)
        .typed_post(select_election::select_election_submit::<S>)
        .typed_post(browser_logout::logout_submit)
}

/// Routes that need a session but NOT the store middleware.
///
/// `/select-election` must be reachable before a stream is chosen, and
/// `/language`, `/session` and `/logout` must be reachable by every session,
/// including committee (CSB) sessions, which `store_middleware` redirects away
/// from app routes. Living behind the session middleware gives the logout and
/// session-extend POSTs the same CSRF and user-agent checks as every other
/// mutating route.
#[cfg(not(web))]
pub fn session_only_router<S>() -> Router<S>
where
    S: AppRequestState + AuthState,
    AuthServiceState: FromRef<S>,
{
    Router::new()
        .typed_post(switch_locale::switch_language::<S>)
        .typed_get(select_election::select_election::<S>)
        .typed_post(select_election::select_election_submit::<S>)
        .typed_get(session_expiry::session_expiry)
        .typed_post(session_expiry::extend_session)
        .typed_get(auth::logout)
        .typed_post(auth::logout_submit::<S>)
}

/// Routes that need no session and no database: `/robots.txt` must always
/// answer crawlers, and RFC 9116 requires `/.well-known/security.txt` to be
/// retrievable anonymously. They stay behind the `eks-key` gate like every
/// other route, since that gate only ensures requests come through our CDN.
pub fn always_public_router<S: AppRequestState>() -> Router<S> {
    Router::new().typed_get(robots::robots_txt).nest(
        "/.well-known",
        Router::new().typed_get(well_known::security_txt),
    )
}

/// Routes mounted outside the session middleware (no session required):
/// - `/login`: GET shows the DigiD start page, POST starts SAML SSO. No CSRF
///   token pre-session; the fetch-metadata layer blocks cross-site POSTs.
/// - `/logged-out`: the post-logout confirmation (TVS T7, also the SLO
///   landing), reached once the session is gone.
#[cfg(not(web))]
pub fn public_router<S>() -> Router<S>
where
    S: AppRequestState + AuthState,
    AuthServiceState: FromRef<S>,
{
    Router::new()
        .route(
            LoginStartPath::PATH,
            get(auth::login_start).post(auth_service::handle_login::<S>),
        )
        .typed_get(auth::logged_out)
}

#[cfg(test)]
mod prefix_guard {
    use axum_extra::routing::TypedPath;

    use crate::{
        candidate_lists::CandidateListsPath, list_designation::ListDesignationUpdatePath,
        persons::PersonsPath, view::DOWNLOAD_WARNING_PREFIXES,
    };

    /// The view layer spells these prefixes out as string constants; this
    /// keeps the two in sync.
    #[test]
    fn download_warning_prefixes_match_typed_paths() {
        assert_eq!(
            DOWNLOAD_WARNING_PREFIXES,
            [
                ListDesignationUpdatePath::PATH,
                CandidateListsPath::PATH,
                PersonsPath::PATH,
            ]
        );
    }
}
