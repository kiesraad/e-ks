//! The browser build: the political group section for one local user, with
//! no login, database or network. The user picks an election as on the server.
//!
//! [`Browser`] answers requests in-process. Its embedder (the service worker
//! in `web/`) passes every page request to [`Browser::handle`] and does what
//! the [`Reply`] says; on its next start it hands the [`Record`]s it stored to
//! [`Browser::open`] again, with the same secret. See [`Journal`] for what the
//! records hold.

mod key;
mod state;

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

use self::state::BrowserState;
use super::common_router::{app_feature_router, apply_no_store, apply_security_headers};
use crate::{
    AppError, AppRequestState, Config, ElectionConfig, Locale, PgStore, Session, StreamId,
    TokenValue,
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

/// Journal key of the chosen interface language and election.
const CHOICES_KEY: &str = "choices";
/// Journal key of a record that only shows the secret is the right one.
const CHECK_KEY: &str = "check";

/// The routes that work before an election is chosen.
const SESSION_PATHS: [&str; 3] = [
    SelectElectionPath::PATH,
    SwitchLanguagePath::PATH,
    LogoutPath::PATH,
];

/// The browser build, answering every request: with the political group section
/// once it has the secret of what is stored, with the key pages until then.
pub struct Browser(Access);

enum Access {
    /// The application, and the secret its records are encrypted under.
    Open(BrowserApp, String),
    /// No tab has the secret of these records (none on the first visit).
    Locked(Vec<Record>),
    /// What is stored cannot be read, even with this secret (if any).
    Unreadable(Option<String>),
}

/// The response to a request, and what the embedder has to do before showing
/// it: erase everything stored if `erase`, store the `records` (the only
/// durable copy of what the request changed), and have the tabs keep `secret`,
/// or forget theirs when there is none.
#[derive(Default)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
    pub records: Vec<Record>,
    pub secret: Option<String>,
    pub erase: bool,
}

impl Browser {
    /// Start over the `records` kept from earlier runs, `None` when they
    /// cannot be read. Also returns why the records of this `secret` are
    /// unreadable, for the embedder to log.
    pub async fn open(
        secret: Option<String>,
        records: Option<Vec<Record>>,
    ) -> (Self, Option<AppError>) {
        let access = match (secret, records) {
            (_, None) => Access::Unreadable(None),
            (Some(secret), Some(records)) if is_secret_of(&secret, &records) => {
                match BrowserApp::start(&secret, records).await {
                    Ok(app) => Access::Open(app, secret),
                    Err(err) => return (Self(Access::Unreadable(Some(secret))), Some(err)),
                }
            }
            (_, Some(records)) => Access::Locked(records),
        };
        (Self(access), None)
    }

    pub async fn handle(
        &self,
        method: &str,
        uri: &str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> Reply {
        match &self.0 {
            Access::Open(app, secret) => {
                let reply = app.handle(method, uri, headers, body).await;
                // How the application logs out: nobody keeps the secret.
                let logout = reply
                    .headers
                    .iter()
                    .any(|(name, _)| name == "clear-site-data");
                Reply {
                    secret: (!logout).then(|| secret.clone()),
                    ..reply
                }
            }
            Access::Locked(records) => key::answer(Some(records), method, &headers, &body),
            Access::Unreadable(secret) => {
                let mut reply = key::answer(None, method, &headers, &body);
                if !reply.erase {
                    // Without it the next start asks for the key again.
                    reply.secret.clone_from(secret);
                }
                reply
            }
        }
    }
}

/// Whether `records` were written under `secret`.
fn is_secret_of(secret: &str, records: &[Record]) -> bool {
    let check = records.iter().filter(|(key, _)| key == CHECK_KEY).cloned();
    Journal::open(&SecretString::from(secret), check)
        .take::<bool>(CHECK_KEY)
        .is_ok()
}

/// The political group section, answering requests in-process.
struct BrowserApp {
    router: Router,
    journal: Journal,
}

/// What the local-session middleware needs.
#[derive(Clone)]
struct Local {
    state: BrowserState,
    journal: Journal,
    csrf_token: TokenValue,
    /// What the user chose, also kept in the journal.
    choices: Arc<Mutex<(Locale, Option<ElectionConfig>)>>,
}

impl BrowserApp {
    /// Load everything the `records` hold. Fails when any of it cannot be
    /// read, as with events of another version.
    async fn start(secret: &str, records: Vec<Record>) -> Result<Self, AppError> {
        let secret = &SecretString::from(secret);
        let config = Config::for_browser(secret)?;

        let journal = Journal::open(secret, records);
        if journal.take::<bool>(CHECK_KEY)?.is_none() {
            journal.put(CHECK_KEY.to_string(), &true)?;
        }
        // An unreadable choice is not worth failing the start for.
        let (locale, election) = journal
            .take::<(String, Option<String>)>(CHOICES_KEY)
            .ok()
            .flatten()
            .unwrap_or_default();
        let election = election.and_then(|id| ElectionConfig::from_stable_id(&id));

        let elections = journal.elections(STREAM_ID);
        let persistence = StorePersistence::Memory(MemoryStore::with_journal(journal.clone()));
        let state = BrowserState::new(config, persistence);
        for election in elections {
            state.store_for_stream(STREAM_ID, election, false).await?;
        }

        let local = Local {
            state,
            journal: journal.clone(),
            // Derived, not random: a form rendered before the service worker
            // restarted must still submit after it.
            csrf_token: TokenValue(sha256_hex(
                format!("e-KS browser csrf:{}", secret.expose_secret()).as_bytes(),
            )),
            choices: Arc::new(Mutex::new((locale.parse().unwrap_or_default(), election))),
        };

        Ok(Self {
            router: router(local),
            journal,
        })
    }

    async fn handle(
        &self,
        method: &str,
        uri: &str,
        headers: Vec<(String, String)>,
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
            ..Reply::default()
        }
    }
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
    state.sessions().insert(session.clone()).await;

    let mut request = match enforce_csrf(request, &session).await {
        Ok(request) => request,
        Err(rejection) => return csrf_rejection_response(rejection, locale),
    };

    let path = request.uri().path();
    let store = match election {
        Some(election) => match state.store_for_stream(STREAM_ID, election, false).await {
            Ok(store) => Some(store),
            Err(err) => return err.into_response(),
        },
        None if !SESSION_PATHS.contains(&path) => {
            return Redirect::to(SelectElectionPath::PATH).into_response();
        }
        None => None,
    };
    if let Some(store) = store {
        let store = PgStore::own(store).with_limits(state.config().rate_limits);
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
        let Ok(Some(session)) = self.state.sessions().get(Session::BROWSER_TOKEN).await else {
            return;
        };
        let chosen = (session.locale, session.user.election());
        if std::mem::replace(&mut *self.choices.lock(), chosen) == chosen {
            return;
        }
        let record = (
            chosen.0.as_str(),
            chosen.1.map(|election| election.stable_id()),
        );
        if let Err(err) = self.journal.put(CHOICES_KEY.to_string(), &record) {
            tracing::error!(error = %err, "failed to record the choices");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DUTCH: &str = ">Afmelden<";
    const ENGLISH: &str = ">Sign out<";

    const SECRET: &str = "browser-test-secret-of-32-characters";

    async fn start(records: Vec<Record>) -> Browser {
        Browser::open(Some(SECRET.to_string()), Some(records))
            .await
            .0
    }

    async fn get(app: &Browser, path: &str) -> (u16, String, Vec<Record>) {
        send(app, "GET", path, "").await
    }

    async fn send(
        app: &Browser,
        method: &str,
        path: &str,
        form: &str,
    ) -> (u16, String, Vec<Record>) {
        let reply = reply(app, method, path, form).await;
        let body = String::from_utf8_lossy(&reply.body).into_owned();
        (reply.status, body, reply.records)
    }

    async fn reply(app: &Browser, method: &str, path: &str, form: &str) -> Reply {
        let content_type = (
            "content-type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        );
        app.handle(method, path, vec![content_type], form.as_bytes().to_vec())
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
    async fn post_all(app: &Browser, forms: &[(&str, &str)]) -> (String, Vec<Record>) {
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
    async fn use_app(app: &Browser) -> (String, Vec<Record>) {
        let forms = [
            ("/select-election", "election=EK27&"),
            ("/language", "lang=en&"),
            ("/hide-download-warning", ""),
        ];
        post_all(app, &forms).await
    }

    #[tokio::test]
    async fn asks_for_the_election_first() {
        let app = start(Vec::new()).await;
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
        let (token, records) = use_app(&start(Vec::new()).await).await;

        let restarted = start(records).await;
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
        let (_, records) = post_all(&start(Vec::new()).await, &forms).await;

        let (status, page, _) = get(&start(records).await, "/switch-election").await;

        assert_eq!(status, 200);
        assert_eq!(page.matches(r#"<tr class=""#).count(), 2, "{page}");
    }

    #[tokio::test]
    async fn refuses_a_post_without_the_csrf_token() {
        let app = start(Vec::new()).await;

        let (status, _, records) = send(&app, "POST", "/language", "lang=en").await;

        assert_eq!(status, 400);
        // The first reply carries the check record, whatever the request was.
        assert!(records.iter().all(|(key, _)| key == CHECK_KEY));
        let (_, page, _) = get(&app, "/select-election").await;
        assert!(page.contains(DUTCH));
    }

    fn drops_the_key(reply: &Reply) -> bool {
        reply.status == 303 && reply.secret.is_none() && !reply.erase
    }

    /// Only the CSRF-checked logout has the tabs forget the secret.
    #[tokio::test]
    async fn logging_out_drops_the_key() {
        let app = start(Vec::new()).await;
        let (_, page, _) = get(&app, "/select-election").await;

        let form = format!("csrf_token={}", csrf_token(&page));
        assert!(drops_the_key(&reply(&app, "POST", "/logout", &form).await));

        let refused = reply(&app, "POST", "/logout", "").await;
        assert_eq!(refused.status, 400);
        assert_eq!(refused.secret.as_deref(), Some(SECRET));
    }

    #[tokio::test]
    async fn another_secret_asks_for_the_key() {
        let (_, records) = use_app(&start(Vec::new()).await).await;
        let other = "another-browser-secret-of-32-chars!".to_string();

        let (app, _) = Browser::open(Some(other), Some(records)).await;

        assert!(get(&app, "/").await.1.contains(r#"id="locked""#));
    }

    /// Events that cannot be read (here: moved to another key) leave one page,
    /// on which the user can only start over. The tabs keep the secret: the
    /// next start would ask for the key otherwise.
    #[tokio::test]
    async fn unreadable_events_can_only_be_erased() {
        let (_, mut records) = use_app(&start(Vec::new()).await).await;
        let check = records[0].1.clone();
        for (key, value) in &mut records {
            if key.starts_with("event/") {
                value.clone_from(&check);
            }
        }

        let (app, err) = Browser::open(Some(SECRET.to_string()), Some(records)).await;
        let shown = reply(&app, "GET", "/", "").await;

        assert!(err.is_some());
        assert_eq!(shown.secret.as_deref(), Some(SECRET));
        assert!(!shown.erase);
        assert!(String::from_utf8_lossy(&shown.body).contains(r#"id="broken""#));
    }
}
