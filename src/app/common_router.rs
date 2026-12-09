//! Router pieces shared by the server ([`super::router`]) and the browser
//! build ([`super::browser`]): the political group feature routes and the
//! response headers every page gets.

use axum::{
    Router,
    http::{HeaderName, HeaderValue, header},
};
use tower_http::set_header::SetResponseHeaderLayer;

use crate::{
    AppRequestState, audit_log, candidate_lists, candidates, common, finalise, list_designation,
    list_submitters, name_authorisations, persons, political_groups, substitute_list_submitters,
};

/// The political group feature routes (everything that sits behind the session
/// and store middleware).
pub(super) fn app_feature_router<S: AppRequestState>() -> Router<S> {
    Router::new()
        .merge(audit_log::router())
        .merge(candidates::router())
        .merge(candidate_lists::router())
        .merge(common::router())
        .merge(list_designation::router())
        .merge(list_submitters::router())
        .merge(name_authorisations::router())
        .merge(persons::router())
        .merge(political_groups::router())
        .merge(finalise::router())
        .merge(substitute_list_submitters::router())
}

/// Deny every powerful browser feature but WebAuthn assertions, which the
/// CSB security-key login needs. Creation stays denied: keys are enrolled
/// outside the browser. The names are the union of the directives listed on MDN
/// (<https://developer.mozilla.org/en-US/docs/Web/HTTP/Reference/Headers/Permissions-Policy>)
/// and in the W3C feature registry
/// (<https://github.com/w3c/webappsec-permissions-policy/blob/main/features.md>),
/// minus names current browsers dropped or never shipped: Chrome logs a console
/// warning per unknown name. `bluetooth` and `web-share` still warn on Linux
/// but are live elsewhere; `ambient-light-sensor` is live behind a flag.
const PERMISSIONS_POLICY: &str = concat!(
    "accelerometer=(), ambient-light-sensor=(), autoplay=(), bluetooth=(), camera=(), ",
    "captured-surface-control=(), clipboard-read=(), clipboard-write=(), compute-pressure=(), ",
    "deferred-fetch=(), deferred-fetch-minimal=(), digital-credentials-get=(), ",
    "display-capture=(), encrypted-media=(), fullscreen=(), gamepad=(), geolocation=(), ",
    "gyroscope=(), hid=(), identity-credentials-get=(), idle-detection=(), keyboard-map=(), ",
    "local-fonts=(), magnetometer=(), microphone=(), midi=(), otp-credentials=(), payment=(), ",
    "picture-in-picture=(), private-state-token-issuance=(), ",
    "private-state-token-redemption=(), publickey-credentials-create=(), ",
    "publickey-credentials-get=(self), screen-wake-lock=(), serial=(), speaker-selection=(), ",
    "storage-access=(), sync-xhr=(), unload=(), usb=(), web-share=(), window-management=(), ",
    "xr-spatial-tracking=()",
);

/// Fetch directives `default-src 'none'` already covers are spelled out anyway,
/// so a change to a browser's fallback chain cannot widen the policy. Trusted
/// Types is enforced because the bundle assigns to no injection sink.
///
/// `form-action 'self'` holds for every page but one: the SAML auto-submit
/// page POSTs to the IdP endpoint from the verified RD metadata, so it sets
/// its own policy (`auth_service::bindings::http_post::autosubmit_csp`) that
/// widens `form-action` by exactly that URL.
pub(super) const CONTENT_SECURITY_POLICY: &str = concat!(
    "default-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'; ",
    "script-src 'self'; style-src 'self'; img-src 'self'; font-src 'self'; connect-src 'self'; ",
    "object-src 'none'; media-src 'none'; frame-src 'none'; child-src 'none'; ",
    "worker-src 'none'; manifest-src 'none'; ",
    "require-trusted-types-for 'script'; trusted-types 'none'",
);

/// Static security response headers shared by every response. HSTS is added
/// separately on the TLS listener (see `core::server`), only over https.
pub(super) fn apply_security_headers<S: AppRequestState>(mut router: Router<S>) -> Router<S> {
    let headers: [(HeaderName, &'static str); 9] = [
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        // Not `no-referrer`: the language switch and the download-warning
        // dismissal navigate back to the referring page.
        (header::REFERRER_POLICY, "same-origin"),
        (
            HeaderName::from_static("cross-origin-opener-policy"),
            "same-origin",
        ),
        (
            HeaderName::from_static("cross-origin-resource-policy"),
            "same-origin",
        ),
        // Every subresource is same-origin, so requiring an opt-in from
        // cross-origin ones costs nothing.
        (
            HeaderName::from_static("cross-origin-embedder-policy"),
            "require-corp",
        ),
        (
            HeaderName::from_static("x-permitted-cross-domain-policies"),
            "none",
        ),
        (HeaderName::from_static("origin-agent-cluster"), "?1"),
        (
            HeaderName::from_static("permissions-policy"),
            PERMISSIONS_POLICY,
        ),
    ];

    for (name, value) in headers {
        // `overriding`, not `if_not_present`: no handler may weaken these.
        router = router.layer(SetResponseHeaderLayer::overriding(
            name,
            HeaderValue::from_static(value),
        ));
    }

    router.layer(SetResponseHeaderLayer::if_not_present(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CONTENT_SECURITY_POLICY),
    ))
}

/// `Cache-Control: no-store` for every dynamic response: pages carry personal
/// data and must reach neither a shared cache nor a browser's disk cache.
/// `if_not_present`, so the download handlers keep their own value.
pub(super) fn apply_no_store<S: AppRequestState>(router: Router<S>) -> Router<S> {
    router.layer(SetResponseHeaderLayer::if_not_present(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    ))
}
