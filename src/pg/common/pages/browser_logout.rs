//! `/logout` in the browser build: there is no session to end, so the browser
//! forgets the key of its stored data instead. The next page asks for it.

use axum::{
    http::HeaderName,
    response::{IntoResponse, Redirect, Response},
};

use super::super::paths::{LogoutPath, PgIndexPath};

/// POST `/logout`: the browser forgets the key when a response carries
/// `Clear-Site-Data` (see `crate::browser`). The local-session middleware has
/// already verified the CSRF token.
pub async fn logout_submit(_: LogoutPath) -> Response {
    (
        [(HeaderName::from_static("clear-site-data"), "\"cookies\"")],
        Redirect::to(&PgIndexPath.to_string()),
    )
        .into_response()
}
