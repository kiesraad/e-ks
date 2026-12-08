//! The browser build: the political group section for one local user, with
//! no login, database or network.
//!
//! [`BrowserApp`] answers requests in-process. Its embedder (the service
//! worker in `web/`) passes every page request to [`BrowserApp::handle`] and
//! stores the [`Record`]s that come back; on its next start it hands them to
//! [`BrowserApp::start`] again, with the same secret. See
//! [`Journal`] for what the records hold.

use std::sync::Arc;

use axum::{
    Router,
    body::{Body, Bytes},
    extract::{Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use axum_extra::routing::TypedPath;
use http_body_util::BodyExt;
use parking_lot::Mutex;
use secrecy::{ExposeSecret, SecretString};
use tower::ServiceExt;

use super::common_router::{app_feature_router, apply_no_store, apply_security_headers};
use crate::{
    AppError, AppState, Config, ElectionConfig, Locale, PgStore, Session, StreamId, TokenValue,
    auth::csrf_guard::enforce_csrf,
    common::{self, LogoutPath},
    csrf_rejection_response, render_error_pages, render_session_error_pages,
    store::{Journal, MemoryStore, Record, StorePersistence},
    utils::{bag, sha256_hex},
};

/// The stream of the one local user.
const STREAM_ID: StreamId = StreamId(uuid::Uuid::from_u128(
    0x656b_732d_6272_6f77_7365_722d_7067_0001,
));

/// Journal key of the chosen interface language.
const LOCALE_KEY: &str = "locale";

/// The political group section, answering requests in-process.
pub struct BrowserApp {
    router: Router,
    journal: Journal,
}

/// What the local-session middleware needs.
#[derive(Clone)]
struct Local {
    state: AppState,
    election: ElectionConfig,
    journal: Journal,
    csrf_token: TokenValue,
    locale: Arc<Mutex<Locale>>,
}

impl BrowserApp {
    /// Start over the `records` kept from earlier runs (none on first use).
    ///
    /// `secret` encrypts the records and must be the one they were written
    /// under. `election` is the election this instance is for, as in
    /// `DEFAULT_ELECTION` (e.g. `EK27`, `PS27:prov1`).
    pub fn start(
        secret: &str,
        election: &str,
        records: impl IntoIterator<Item = Record>,
    ) -> Result<Self, AppError> {
        let secret = &SecretString::from(secret);
        let config = Config::for_browser(secret, election)?;
        let election = config
            .default_election
            .ok_or(AppError::InternalServerError)?;

        let journal = Journal::open(secret, records);
        // An unreadable language is not worth failing the start for; unreadable
        // events are reported per request (see `local_session`).
        let locale = journal
            .take::<String>(LOCALE_KEY)
            .ok()
            .flatten()
            .and_then(|locale| locale.parse().ok())
            .unwrap_or_default();

        let persistence = StorePersistence::Memory(MemoryStore::with_journal(journal.clone()));
        let local = Local {
            state: AppState::new_for_browser(config, persistence)?,
            election,
            journal: journal.clone(),
            // Derived, not random: a form rendered before the service worker
            // restarted must still submit after it.
            csrf_token: TokenValue(sha256_hex(
                format!("e-KS browser csrf:{}", secret.expose_secret()).as_bytes(),
            )),
            locale: Arc::new(Mutex::new(locale)),
        };

        Ok(Self {
            router: router(local),
            journal,
        })
    }

    /// Answer a request. The [`Reply::records`] must be stored before the
    /// response is shown: they are the only durable copy of what the request
    /// changed.
    pub async fn handle(
        &self,
        method: &str,
        uri: &str,
        headers: impl IntoIterator<Item = (String, String)>,
        body: Vec<u8>,
    ) -> Reply {
        let mut request = Request::builder().method(method).uri(uri);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let response = match request.body(Body::from(body)) {
            Ok(request) => match self.router.clone().oneshot(request).await {
                Ok(response) => response,
                Err(never) => match never {},
            },
            Err(_) => StatusCode::BAD_REQUEST.into_response(),
        };

        let (parts, body) = response.into_parts();
        let (status, body) = match body.collect().await {
            Ok(body) => (parts.status, body.to_bytes()),
            Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, Bytes::new()),
        };

        Reply {
            status: status.as_u16(),
            headers: parts
                .headers
                .iter()
                .filter_map(|(name, value)| {
                    Some((name.to_string(), value.to_str().ok()?.to_string()))
                })
                .collect(),
            body,
            records: self.journal.take_pending(),
        }
    }
}

/// The response to a request, and what the request changed.
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
    pub records: Vec<Record>,
}

fn router(local: Local) -> Router {
    let state = local.state.clone();

    let session_routes = common::browser_session_router()
        .merge(bag::router())
        .layer(middleware::from_fn(render_session_error_pages));

    let router = app_feature_router()
        .fallback(get(common::not_found))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            render_error_pages,
        ))
        .merge(session_routes)
        .layer(middleware::from_fn_with_state(local, local_session));

    apply_security_headers(apply_no_store(router)).with_state(state)
}

/// Gives every request the local user's session and store, and verifies the
/// CSRF token of mutating requests: the service worker answers cross-site
/// form posts like any other.
async fn local_session(State(local): State<Local>, request: Request, next: Next) -> Response {
    let state = &local.state;
    let locale = *local.locale.lock();

    // Made anew for every request, so the session never expires.
    let session = Session::for_browser(STREAM_ID, local.election, locale, local.csrf_token.clone());
    state.sessions.insert(session.clone()).await;

    let mut request = match enforce_csrf(request, &session).await {
        Ok(request) => request,
        Err(rejection) => return csrf_rejection_response(rejection, locale),
    };

    match state
        .store_for_stream(STREAM_ID, local.election, false)
        .await
    {
        Ok(store) => {
            let store = PgStore::own(store).with_limits(state.config.rate_limits);
            request.extensions_mut().insert(store);
        }
        // What is stored cannot be read (another key, or events of another
        // version): all that is left to do is erase it.
        Err(err) if request.uri().path() != LogoutPath::PATH => {
            tracing::error!(error = %err, "stored data is unreadable");
            return Redirect::to(LogoutPath::PATH).into_response();
        }
        Err(_) => {}
    }
    request.extensions_mut().insert(session);

    let response = next.run(request).await;
    local.keep_language().await;
    response
}

impl Local {
    /// The language switch writes to the session store: keep its choice for
    /// the next request, and in the journal for the next start.
    async fn keep_language(&self) {
        let Ok(Some(session)) = self.state.sessions.get(Session::BROWSER_TOKEN).await else {
            return;
        };
        let changed = std::mem::replace(&mut *self.locale.lock(), session.locale) != session.locale;
        if changed
            && let Err(err) = self
                .journal
                .put(LOCALE_KEY.to_string(), &session.locale.to_string())
        {
            tracing::error!(error = %err, "failed to record the chosen language");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Texts of the erase page, by interface language.
    const DUTCH_ERASE: &str = "Gegevens wissen";
    const DUTCH: &str = ">Afmelden<";
    const ENGLISH: &str = ">Sign out<";

    const SECRET: &str = "browser-test-secret-of-32-characters";

    fn start(records: Vec<Record>) -> BrowserApp {
        BrowserApp::start(SECRET, "EK27", records).expect("browser app")
    }

    async fn get(app: &BrowserApp, path: &str) -> (u16, String, Vec<Record>) {
        send(app, "GET", path, "").await
    }

    async fn send(
        app: &BrowserApp,
        method: &str,
        path: &str,
        form: &str,
    ) -> (u16, String, Vec<Record>) {
        let content_type = (
            "content-type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        );
        let reply = app
            .handle(method, path, [content_type], form.as_bytes().to_vec())
            .await;
        let body = String::from_utf8_lossy(&reply.body).into_owned();
        (reply.status, body, reply.records)
    }

    /// The CSRF token as the pages render it.
    fn csrf_token(page: &str) -> &str {
        let marker = r#"name="csrf_token" value=""#;
        let start = page.find(marker).expect("csrf field") + marker.len();
        &page[start..start + page[start..].find('"').expect("closing quote")]
    }

    #[tokio::test]
    async fn serves_the_index_without_a_login() {
        let (status, page, _) = get(&start(Vec::new()), "/").await;

        assert_eq!(status, 200);
        assert!(page.contains(DUTCH), "{page}");
    }

    /// Switch the language and write one event (closing the download
    /// warning); returns the CSRF token and the records all of that wrote.
    async fn use_app(app: &BrowserApp) -> (String, Vec<Record>) {
        let (_, page, mut records) = get(app, "/").await;
        let token = csrf_token(&page).to_string();

        for (path, field) in [("/language", "lang=en&"), ("/hide-download-warning", "")] {
            let form = format!("{field}csrf_token={token}");
            let (status, _, written) = send(app, "POST", path, &form).await;
            assert_eq!(status, 303, "{path}");
            assert!(!written.is_empty(), "{path}");
            records.extend(written);
        }

        (token, records)
    }

    /// What a request wrote comes back as records, and a restart that is
    /// handed those records continues where it left off: with its event, the
    /// language chosen, and the CSRF token old pages still carry.
    #[tokio::test]
    async fn a_restart_restores_what_the_records_hold() {
        let app = start(Vec::new());
        assert_eq!(get(&app, "/audit-log/1").await.0, 404);
        let (token, records) = use_app(&app).await;

        let restarted = start(records);
        let (status, page, _) = get(&restarted, "/audit-log/1").await;

        assert_eq!(status, 200);
        assert!(page.contains(ENGLISH), "{page}");
        assert_eq!(csrf_token(&page), token);
    }

    #[tokio::test]
    async fn refuses_a_post_without_the_csrf_token() {
        let app = start(Vec::new());

        let (status, _, records) = send(&app, "POST", "/language", "lang=en").await;

        assert_eq!(status, 400);
        assert!(records.is_empty());
        let (_, page, _) = get(&app, "/").await;
        assert!(page.contains(DUTCH));
    }

    /// Erasing asks first, and the confirmed (CSRF-checked) post tells the
    /// embedder to wipe its storage.
    #[tokio::test]
    async fn erasing_the_data_asks_first() {
        let app = start(Vec::new());
        let (status, page, _) = get(&app, "/logout").await;
        assert_eq!(status, 200);
        assert!(page.contains(DUTCH_ERASE), "{page}");

        let form = format!("csrf_token={}", csrf_token(&page));
        let content_type = (
            "content-type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        );
        let reply = app
            .handle("POST", "/logout", [content_type], form.into_bytes())
            .await;

        assert_eq!(reply.status, 303);
        assert!(
            reply
                .headers
                .iter()
                .any(|(name, _)| name == "clear-site-data")
        );

        let (status, _, _) = send(&app, "POST", "/logout", "").await;
        assert_eq!(status, 400);
    }

    /// Records of another secret cannot be read: every page then leads to
    /// the one that erases them.
    #[tokio::test]
    async fn unreadable_records_lead_to_the_erase_page() {
        let (_, records) = use_app(&start(Vec::new())).await;

        let other = "another-browser-secret-of-32-chars!";
        let app = BrowserApp::start(other, "EK27", records).expect("browser app");

        assert_eq!(get(&app, "/").await.0, 303);
        let (status, page, _) = get(&app, "/logout").await;
        assert_eq!(status, 200);
        assert!(page.contains(DUTCH_ERASE), "{page}");
    }
}
