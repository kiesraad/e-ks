//! The browser build: the political group section for one local user, with
//! no login, database or network. The user picks an election as on the server.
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
    common::{self, LogoutPath, SelectElectionPath, SwitchLanguagePath},
    csrf_rejection_response, render_error_pages, render_session_error_pages,
    store::{Journal, MemoryStore, Record, StorePersistence},
    utils::{bag, sha256_hex},
};

/// The stream of the one local user.
const STREAM_ID: StreamId = StreamId(uuid::Uuid::from_u128(
    0x656b_732d_6272_6f77_7365_722d_7067_0001,
));

/// Journal keys of the chosen interface language and election.
const LOCALE_KEY: &str = "locale";
const ELECTION_KEY: &str = "election";
/// Journal key of a record that only shows the secret is the right one.
const CHECK_KEY: &str = "check";

/// The routes that work before an election is chosen.
const SESSION_PATHS: [&str; 3] = [
    SelectElectionPath::PATH,
    SwitchLanguagePath::PATH,
    LogoutPath::PATH,
];

/// The political group section, answering requests in-process.
pub struct BrowserApp {
    router: Router,
    journal: Journal,
}

/// What the local-session middleware needs.
#[derive(Clone)]
struct Local {
    state: AppState,
    journal: Journal,
    csrf_token: TokenValue,
    /// What the user chose, also kept in the journal.
    choices: Arc<Mutex<(Locale, Option<ElectionConfig>)>>,
}

impl BrowserApp {
    /// Start over the `records` kept from earlier runs (none on first use).
    ///
    /// `secret` encrypts the records. Fails when it is not the one they were
    /// written under.
    pub fn start(
        secret: &str,
        records: impl IntoIterator<Item = Record>,
    ) -> Result<Self, AppError> {
        let secret = &SecretString::from(secret);
        let config = Config::for_browser(secret)?;

        let journal = Journal::open(secret, records);
        if journal.take::<bool>(CHECK_KEY)?.is_none() {
            journal.put(CHECK_KEY.to_string(), &true)?;
        }
        // An unreadable choice is not worth failing the start for; unreadable
        // events are reported per request (see `local_session`).
        let choice = |key| journal.take::<String>(key).ok().flatten();
        let locale = choice(LOCALE_KEY)
            .and_then(|locale| locale.parse().ok())
            .unwrap_or_default();
        let election = choice(ELECTION_KEY).and_then(|id| ElectionConfig::from_stable_id(&id));

        let persistence = StorePersistence::Memory(MemoryStore::with_journal(journal.clone()));
        let local = Local {
            state: AppState::new_for_browser(config, persistence)?,
            journal: journal.clone(),
            // Derived, not random: a form rendered before the service worker
            // restarted must still submit after it.
            csrf_token: TokenValue(sha256_hex(
                format!("e-KS browser csrf:{}", secret.expose_secret()).as_bytes(),
            )),
            choices: Arc::new(Mutex::new((locale, election))),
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
    let (locale, election) = *local.choices.lock();

    // Made anew for every request, so the session never expires.
    let session = Session::for_browser(STREAM_ID, election, locale, local.csrf_token.clone());
    state.sessions.insert(session.clone()).await;

    let mut request = match enforce_csrf(request, &session).await {
        Ok(request) => request,
        Err(rejection) => return csrf_rejection_response(rejection, locale),
    };

    let path = request.uri().path();
    let store = match election {
        Some(election) => match state.store_for_stream(STREAM_ID, election, false).await {
            Ok(store) => Some(store),
            // What is stored cannot be read (events of another version): all
            // that is left to do is log out and erase it.
            Err(err) if path != LogoutPath::PATH => {
                tracing::error!(error = %err, "stored data is unreadable");
                return common::unreadable_data(&session);
            }
            Err(_) => None,
        },
        None if !SESSION_PATHS.contains(&path) => {
            return Redirect::to(SelectElectionPath::PATH).into_response();
        }
        None => None,
    };
    if let Some(store) = store {
        let store = PgStore::own(store).with_limits(state.config.rate_limits);
        request.extensions_mut().insert(store);
    }
    request.extensions_mut().insert(session);

    let response = next.run(request).await;
    local.keep_choices().await;
    response
}

impl Local {
    /// The language and election pages write to the session store: keep their
    /// choices for the next request, and in the journal for the next start.
    async fn keep_choices(&self) {
        let Ok(Some(session)) = self.state.sessions.get(Session::BROWSER_TOKEN).await else {
            return;
        };
        let chosen = (session.locale, session.user.election());
        let kept = std::mem::replace(&mut *self.choices.lock(), chosen);
        let changed = [
            (
                LOCALE_KEY,
                (kept.0 != chosen.0).then(|| chosen.0.to_string()),
            ),
            (
                ELECTION_KEY,
                chosen
                    .1
                    .filter(|_| kept.1 != chosen.1)
                    .map(|e| e.stable_id()),
            ),
        ];
        for (key, value) in changed {
            if let Some(value) = value
                && let Err(err) = self.journal.put(key.to_string(), &value)
            {
                tracing::error!(error = %err, key, "failed to record a choice");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DUTCH: &str = ">Afmelden<";
    const ENGLISH: &str = ">Sign out<";

    const SECRET: &str = "browser-test-secret-of-32-characters";

    fn start(records: Vec<Record>) -> BrowserApp {
        BrowserApp::start(SECRET, records).expect("browser app")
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
        let reply = reply(app, method, path, form).await;
        let body = String::from_utf8_lossy(&reply.body).into_owned();
        (reply.status, body, reply.records)
    }

    async fn reply(app: &BrowserApp, method: &str, path: &str, form: &str) -> Reply {
        let content_type = (
            "content-type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        );
        app.handle(method, path, [content_type], form.as_bytes().to_vec())
            .await
    }

    /// The CSRF token as the pages render it.
    fn csrf_token(page: &str) -> &str {
        let marker = r#"name="csrf_token" value=""#;
        let start = page.find(marker).expect("csrf field") + marker.len();
        &page[start..start + page[start..].find('"').expect("closing quote")]
    }

    /// Post each `(path, fields)` form; returns the CSRF token and the
    /// records all of that wrote.
    async fn post_all(app: &BrowserApp, forms: &[(&str, &str)]) -> (String, Vec<Record>) {
        let (_, page, mut records) = get(app, "/select-election").await;
        let token = csrf_token(&page).to_string();

        for (path, fields) in forms {
            let form = format!("{fields}csrf_token={token}");
            let (status, _, written) = send(app, "POST", path, &form).await;
            assert_eq!(status, 303, "{path}");
            assert!(!written.is_empty(), "{path}");
            records.extend(written);
        }

        (token, records)
    }

    /// Choose an election, switch the language and write one event (closing
    /// the download warning).
    async fn use_app(app: &BrowserApp) -> (String, Vec<Record>) {
        let forms = [
            ("/select-election", "election=EK27&"),
            ("/language", "lang=en&"),
            ("/hide-download-warning", ""),
        ];
        post_all(app, &forms).await
    }

    #[tokio::test]
    async fn asks_for_the_election_first() {
        let app = start(Vec::new());
        assert_eq!(get(&app, "/").await.0, 303);
        let (status, page, _) = get(&app, "/select-election").await;
        assert_eq!(status, 200);
        assert!(page.contains(DUTCH), "{page}");

        post_all(&app, &[("/select-election", "election=EK27&")]).await;

        assert_eq!(get(&app, "/").await.0, 200);
    }

    /// What a request wrote comes back as records, and a restart that is
    /// handed those records continues where it left off: with its event, the
    /// election and language chosen, and the CSRF token old pages still carry.
    #[tokio::test]
    async fn a_restart_restores_what_the_records_hold() {
        let (token, records) = use_app(&start(Vec::new())).await;

        let restarted = start(records);
        let (status, page, _) = get(&restarted, "/audit-log/1").await;

        assert_eq!(status, 200);
        assert!(page.contains(ENGLISH), "{page}");
        assert_eq!(csrf_token(&page), token);
    }

    /// An election that was not opened since the restart is still listed as
    /// one to continue with.
    #[tokio::test]
    async fn a_restart_lists_the_elections_with_data() {
        let forms = [
            ("/select-election", "election=EK27&"),
            ("/hide-download-warning", ""),
            ("/switch-election", "election=PS27&domain_province=prov1&"),
            ("/hide-download-warning", ""),
        ];
        let (_, records) = post_all(&start(Vec::new()), &forms).await;

        let (status, page, _) = get(&start(records), "/switch-election").await;

        assert_eq!(status, 200);
        assert_eq!(page.matches(r#"<tr class=""#).count(), 2, "{page}");
    }

    #[tokio::test]
    async fn refuses_a_post_without_the_csrf_token() {
        let app = start(Vec::new());

        let (status, _, records) = send(&app, "POST", "/language", "lang=en").await;

        assert_eq!(status, 400);
        // The first reply carries the check record, whatever the request was.
        assert!(records.iter().all(|(key, _)| key == CHECK_KEY));
        let (_, page, _) = get(&app, "/select-election").await;
        assert!(page.contains(DUTCH));
    }

    fn drops_the_key(reply: &Reply) -> bool {
        reply.status == 303
            && reply
                .headers
                .iter()
                .any(|(name, _)| name == "clear-site-data")
    }

    /// The CSRF-checked logout tells the embedder to forget the key.
    #[tokio::test]
    async fn logging_out_drops_the_key() {
        let app = start(Vec::new());
        let (_, page, _) = get(&app, "/select-election").await;

        let form = format!("csrf_token={}", csrf_token(&page));
        assert!(drops_the_key(&reply(&app, "POST", "/logout", &form).await));

        let (status, _, _) = send(&app, "POST", "/logout", "").await;
        assert_eq!(status, 400);
    }

    #[tokio::test]
    async fn another_secret_is_refused() {
        let (_, records) = use_app(&start(Vec::new())).await;

        let other = "another-browser-secret-of-32-chars!";

        assert!(BrowserApp::start(other, records).is_err());
    }

    /// Events that cannot be read (here: moved to another key) leave one
    /// page, from which the user can only log out.
    #[tokio::test]
    async fn unreadable_events_leave_only_the_logout() {
        let (token, mut records) = use_app(&start(Vec::new())).await;
        let check = records[0].1.clone();
        for (key, value) in &mut records {
            if key.starts_with("event/") {
                value.clone_from(&check);
            }
        }

        let app = start(records);
        let (status, page, _) = get(&app, "/").await;

        assert_eq!(status, 200);
        assert!(page.contains("Data cannot be read"), "{page}");
        let form = format!("csrf_token={token}");
        assert!(drops_the_key(&reply(&app, "POST", "/logout", &form).await));
    }
}
