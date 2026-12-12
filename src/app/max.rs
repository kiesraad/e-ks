//! Browser entry points for the MAX OIDC client.
use std::sync::Arc;

use auth_service::{
    AuthFailure, AuthState,
    saml::loa::{LevelOfAssurance, MINIMUM_LOA},
};
use axum::{
    Extension,
    extract::{Query, State, rejection::QueryRejection},
    http::HeaderMap,
    response::{IntoResponse, Redirect, Response},
};
use axum_extra::extract::{
    CookieJar,
    cookie::{Cookie, SameSite},
};
use max_auth_service::{Error, Flow, Identity, MaxClient};
use secrecy::ExposeSecret;
use serde::Deserialize;

use crate::{AppState, auth::session_extractor::user_agent_hash, structs::common::Bsn};

fn cookie_name(client: &MaxClient) -> &'static str {
    if client.secure_cookie() {
        "__Host-eks-max"
    } else {
        "eks-max"
    }
}

fn failure(error: Error) -> AuthFailure {
    tracing::warn!(%error, "MAX authentication failed");
    match error {
        Error::Unavailable => AuthFailure::Unavailable,
        _ => AuthFailure::Error,
    }
}

pub(super) async fn login(
    State(state): State<AppState>,
    Extension(client): Extension<Arc<MaxClient>>,
    jar: CookieJar,
    headers: HeaderMap,
) -> Response {
    let (url, flow) = match client.authorize().await {
        Ok(start) => start,
        Err(err) => {
            return state
                .on_authentication_failed(failure(err), jar, false)
                .await;
        }
    };
    state
        .pending_requests
        .register(flow.pending_id(&user_agent_hash(&headers)))
        .await;
    let cookie = Cookie::build((cookie_name(&client), flow.cookie()))
        .http_only(true)
        .secure(client.secure_cookie())
        .same_site(SameSite::Lax)
        .path("/")
        .max_age(time::Duration::minutes(15))
        .build();
    (jar.add(cookie), Redirect::to(url.as_str())).into_response()
}

#[derive(Deserialize)]
pub(super) struct Callback {
    state: Option<String>,
    code: Option<String>,
    error: Option<String>,
    iss: Option<String>,
}

fn accepted(identity: &Identity) -> bool {
    let bsn = identity.bsn.expose_secret();
    bsn.len() == 9
        && bsn.parse::<Bsn>().is_ok()
        && LevelOfAssurance::from_uri(&identity.loa_authn).is_some_and(|loa| loa >= MINIMUM_LOA)
}

pub(super) async fn callback(
    State(state): State<AppState>,
    Extension(client): Extension<Arc<MaxClient>>,
    jar: CookieJar,
    headers: HeaderMap,
    query: Result<Query<Callback>, QueryRejection>,
) -> Response {
    let Ok(Query(query)) = query else {
        return state
            .on_authentication_failed(AuthFailure::Error, jar, false)
            .await;
    };
    let cancelled = matches!(
        query.error.as_deref(),
        Some("access_denied" | "login_required")
    ) && query.code.is_none();
    // MAX can omit state on cancellation. Show the notice, but never let
    // an unbound callback consume a flow or invalidate a local session.
    if cancelled && query.state.is_none() {
        return state
            .on_authentication_failed(AuthFailure::Cancelled, jar, false)
            .await;
    }
    let name = cookie_name(&client);
    let flow = jar
        .get(name)
        .and_then(|cookie| Flow::from_callback(query.state.as_deref()?, cookie.value()));
    let Some(flow) = flow else {
        return state
            .on_authentication_failed(AuthFailure::Error, jar, false)
            .await;
    };
    if query
        .iss
        .as_deref()
        .is_some_and(|iss| iss != client.issuer())
        || !state
            .pending_requests
            .consume_if_pending(&flow.pending_id(&user_agent_hash(&headers)))
            .await
    {
        return state
            .on_authentication_failed(AuthFailure::Error, jar, false)
            .await;
    }
    let jar = jar.remove(
        Cookie::build((name, ""))
            .path("/")
            .secure(client.secure_cookie())
            .build(),
    );
    let outcome = match (query.code, query.error) {
        (Some(code), None) if !code.is_empty() => match client.authenticate(flow, &code).await {
            Ok(identity) if accepted(&identity) => {
                return state
                    .login_with_bsn(identity.bsn, None, jar, &headers)
                    .await;
            }
            Ok(_) => AuthFailure::Error,
            Err(err) => failure(err),
        },
        _ if cancelled => AuthFailure::Cancelled,
        _ => AuthFailure::Error,
    };
    state.on_authentication_failed(outcome, jar, true).await
}

#[cfg(test)]
mod tests {
    use axum::{
        body::Body,
        http::{Request, StatusCode, header},
    };
    use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD as B64};
    use max_auth_service::Settings;
    use tower::ServiceExt;

    use super::*;
    use crate::{
        Config, Session, auth::session_extractor::SESSION_COOKIE_NAME, core::AuthProvider, router,
    };

    #[test]
    fn only_a_valid_bsn_and_sufficient_assurance_can_start_a_session() {
        let identity = |bsn: &str, loa: &str| Identity {
            bsn: bsn.into(),
            loa_authn: loa.into(),
        };
        let low = "http://eidas.europa.eu/LoA/low";
        assert!(accepted(&identity("999991772", low)));
        assert!(!accepted(&identity("999991773", low)));
        assert!(!accepted(&identity("other", low)));
        assert!(!accepted(&identity(
            "999991772",
            "http://eID.logius.nl/LoA/basic"
        )));
        assert!(!accepted(&identity("999991772", "unknown")));
    }

    async fn max_state() -> AppState {
        let mut config = Config::new_test();
        config.auth = Some(AuthProvider::Max(Settings {
            issuer: "https://max.example".into(),
            base_url: "https://eks.example".into(),
            client_id: "eks".into(),
            private_key: "auth-service/fixtures/dv-encryption-1-key.pem".into(),
            ca_cert: None,
        }));
        AppState::new_with_config(config).await.expect("MAX state")
    }

    #[tokio::test]
    async fn max_does_not_exempt_saml_logout_or_login_from_csrf() {
        let state = max_state().await;
        let app = router::create(state.clone()).with_state(state);
        for path in ["/saml/sp/logout", "/login"] {
            let req = Request::post(path)
                .header("sec-fetch-site", "cross-site")
                .body(Body::empty())
                .expect("request");
            let response = app.clone().oneshot(req).await.expect("response");
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
    }

    #[tokio::test]
    async fn only_a_bound_pending_callback_can_end_an_existing_session() {
        let state = max_state().await;
        let app = router::create(state.clone()).with_state(state.clone());
        let session = Session::new_test();
        let token = session.token_string();
        state.sessions.insert(session).await;
        let id = B64.encode([1; 32]);
        let cookie = format!("{}.{}", B64.encode([2; 32]), B64.encode([3; 32]));
        let flow = Flow::from_callback(&id, &cookie).expect("flow");
        state
            .pending_requests
            .register(flow.pending_id(&user_agent_hash(&HeaderMap::new())))
            .await;

        let request = |state: &str| {
            Request::get(format!("/oidc/callback?state={state}&error=access_denied"))
                .header(
                    header::COOKIE,
                    format!("__Host-eks-max={cookie}; {SESSION_COOKIE_NAME}={token}"),
                )
                .body(Body::empty())
                .expect("request")
        };

        let wrong = app
            .clone()
            .oneshot(request(&B64.encode([4; 32])))
            .await
            .expect("wrong state");
        assert!(!wrong.headers().contains_key(header::SET_COOKIE));
        assert!(state.sessions.get(&token).await.expect("session").is_some());

        let valid = app
            .clone()
            .oneshot(request(&id))
            .await
            .expect("valid cancellation");
        assert_eq!(valid.status(), StatusCode::SEE_OTHER);
        assert!(
            valid.headers()[header::LOCATION]
                .to_str()
                .expect("location")
                .starts_with("/login?")
        );
        assert!(state.sessions.get(&token).await.expect("session").is_none());
        let replay = app.oneshot(request(&id)).await.expect("replay");
        assert!(!replay.headers().contains_key(header::SET_COOKIE));
        assert!(!replay.headers().contains_key(header::LOCATION));
    }
}
