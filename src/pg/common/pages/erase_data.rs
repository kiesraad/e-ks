//! `/logout` in the browser build: there is no session to end, so it erases
//! what the browser stored instead.

use askama::Template;
use axum::{
    http::HeaderName,
    response::{IntoResponse, Redirect, Response},
};

use super::super::paths::{LogoutPath, PgIndexPath};
use crate::{Context, HtmlTemplate, Session, SessionPageValues, filters};

#[derive(Template)]
#[template(path = "pg/common/pages/erase_data.html")]
struct EraseDataTemplate;

/// GET `/logout`: asks before erasing.
pub async fn erase_data(_: LogoutPath, session: Session) -> Response {
    HtmlTemplate(EraseDataTemplate, SessionPageValues::new(&session)).into_response()
}

/// POST `/logout`: the service worker erases its records and key when a
/// response carries `Clear-Site-Data` (see `web/www/sw.js`). The local-session
/// middleware has already verified the CSRF token.
pub async fn erase_data_submit(_: LogoutPath) -> Response {
    (
        [(
            HeaderName::from_static("clear-site-data"),
            "\"cookies\", \"storage\"",
        )],
        Redirect::to(&PgIndexPath.to_string()),
    )
        .into_response()
}
