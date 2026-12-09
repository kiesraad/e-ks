//! `/logout` in the browser build: there is no session to end, so the browser
//! forgets the key of its stored data instead. The next page asks for it.

use askama::Template;
use axum::{
    http::HeaderName,
    response::{IntoResponse, Redirect, Response},
};

use super::super::paths::{LogoutPath, PgIndexPath};
use crate::{Context, HtmlTemplate, Session, SessionPageValues, filters};

#[derive(Template)]
#[template(path = "pg/common/pages/unreadable_data.html")]
struct UnreadableDataTemplate;

/// Shown in place of every page when the stored data cannot be read, as with
/// events of another version: all that is left to do is log out and erase it.
pub fn unreadable_data(session: &Session) -> Response {
    HtmlTemplate(UnreadableDataTemplate, SessionPageValues::new(session)).into_response()
}

/// POST `/logout`: the service worker drops the key when a response carries
/// `Clear-Site-Data` (see `web/www/sw.js`). The local-session middleware has
/// already verified the CSRF token.
pub async fn logout_submit(_: LogoutPath) -> Response {
    (
        [(HeaderName::from_static("clear-site-data"), "\"cookies\"")],
        Redirect::to(&PgIndexPath.to_string()),
    )
        .into_response()
}
