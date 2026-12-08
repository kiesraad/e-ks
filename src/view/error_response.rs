//! The response an [`AppError`] becomes: its status code, with the content of
//! the error page attached as an [`ErrorPage`] extension.
//!
//! The page is not rendered here. Each web section has an error-page layer
//! (`render_error_pages` on the app routes, `render_csb_error_pages` on the
//! CSB routes) that takes the page off the response with
//! [`ErrorPage::take_from`] and renders it in its own layout, so the mapping
//! from error to status code and texts lives in one place.

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;
use tracing::{error, warn};

use crate::{AppError, Locale, trans};

/// Variants of error responses that can be sent to the client
#[derive(Serialize)]
enum ErrorResponseVariant {
    Unauthorised,
    BadRequest,
    Conflict,
    TooManyRequests,
    InternalServerError,
    ServiceUnavailable,
    NotFound,
}

impl ErrorResponseVariant {
    fn status_code(&self) -> StatusCode {
        match self {
            ErrorResponseVariant::NotFound => StatusCode::NOT_FOUND,
            ErrorResponseVariant::BadRequest => StatusCode::BAD_REQUEST,
            ErrorResponseVariant::Conflict => StatusCode::CONFLICT,
            ErrorResponseVariant::TooManyRequests => StatusCode::TOO_MANY_REQUESTS,
            ErrorResponseVariant::Unauthorised => StatusCode::UNAUTHORIZED,
            ErrorResponseVariant::InternalServerError => StatusCode::INTERNAL_SERVER_ERROR,
            ErrorResponseVariant::ServiceUnavailable => StatusCode::SERVICE_UNAVAILABLE,
        }
    }

    fn title(&self) -> &'static str {
        match self {
            ErrorResponseVariant::Unauthorised => "Unauthorised",
            ErrorResponseVariant::BadRequest => "Bad request",
            ErrorResponseVariant::Conflict => "Conflict",
            ErrorResponseVariant::TooManyRequests => "Too many requests",
            ErrorResponseVariant::InternalServerError => "Internal server error",
            ErrorResponseVariant::ServiceUnavailable => "Service unavailable",
            ErrorResponseVariant::NotFound => "Not found",
        }
    }
}

/// User-facing error texts. The locale is not known where an [`AppError`]
/// becomes a response, so these are translated at render time.
#[derive(Clone, Copy, Serialize)]
enum LocalisedMessage {
    Downloads,
    Events,
    Cap,
    Persons {
        max: usize,
    },
    CandidateLists {
        max: usize,
    },
    SubstituteSubmitters {
        max: usize,
    },
    NameAuthorisations {
        max: usize,
    },
    DuplicateCandidate,
    CandidateSetChanged,
    NotDownloadable,
    Conflict,
    /// A request axum's extractors could not parse.
    InvalidRequest,
}

impl LocalisedMessage {
    fn from_error(err: &AppError) -> Option<Self> {
        match err {
            AppError::TooManyDownloads { .. } => Some(Self::Downloads),
            AppError::TooManyEvents { .. } => Some(Self::Events),
            AppError::EventLimitReached { .. } => Some(Self::Cap),
            AppError::TooManyPersons { max } => Some(Self::Persons { max: *max }),
            AppError::TooManyCandidateLists { max } => Some(Self::CandidateLists { max: *max }),
            AppError::TooManySubstituteSubmitters { max } => {
                Some(Self::SubstituteSubmitters { max: *max })
            }
            AppError::TooManyNameAuthorisations { max } => {
                Some(Self::NameAuthorisations { max: *max })
            }
            AppError::DuplicateCandidate => Some(Self::DuplicateCandidate),
            AppError::CandidateSetChanged => Some(Self::CandidateSetChanged),
            AppError::NotDownloadable => Some(Self::NotDownloadable),
            AppError::Conflict => Some(Self::Conflict),
            AppError::MultipartFormError(_)
            | AppError::MultipartError(_)
            | AppError::FormRejection(_)
            | AppError::PathRejection(_)
            | AppError::JsonRejection(_)
            | AppError::QueryRejection(_) => Some(Self::InvalidRequest),
            _ => None,
        }
    }

    /// The pages with a translated title; bad requests keep the variant title.
    fn title(self, locale: Locale) -> Option<String> {
        match self {
            Self::Downloads | Self::Events | Self::Cap => {
                Some(trans!("common.rate_limit.title", locale))
            }
            Self::Persons { .. } => Some(trans!("common.rate_limit.persons_title", locale)),
            Self::CandidateLists { .. } => {
                Some(trans!("common.rate_limit.candidate_lists_title", locale))
            }
            Self::SubstituteSubmitters { .. } => Some(trans!(
                "common.rate_limit.substitute_submitters_title",
                locale
            )),
            Self::NameAuthorisations { .. } => Some(trans!(
                "common.rate_limit.name_authorisations_title",
                locale
            )),
            Self::Conflict => Some(trans!("common.request_error.conflict_title", locale)),
            Self::InvalidRequest => Some(trans!("common.request_error.invalid_title", locale)),
            Self::DuplicateCandidate | Self::CandidateSetChanged | Self::NotDownloadable => None,
        }
    }

    fn message(self, locale: Locale) -> String {
        match self {
            Self::Downloads => trans!("common.rate_limit.downloads_message", locale),
            Self::Events => trans!("common.rate_limit.events_message", locale),
            Self::Cap => trans!("common.rate_limit.cap_message", locale),
            Self::Persons { max } => trans!("common.rate_limit.persons_message", locale, max),
            Self::CandidateLists { max } => {
                trans!("common.rate_limit.candidate_lists_message", locale, max)
            }
            Self::SubstituteSubmitters { max } => trans!(
                "common.rate_limit.substitute_submitters_message",
                locale,
                max
            ),
            Self::NameAuthorisations { max } => {
                trans!("common.rate_limit.name_authorisations_message", locale, max)
            }
            Self::Conflict => trans!("common.request_error.conflict_message", locale),
            Self::InvalidRequest => trans!("common.request_error.invalid_message", locale),
            Self::DuplicateCandidate => {
                trans!("candidate_list.errors.duplicate_candidate", locale)
            }
            Self::CandidateSetChanged => {
                trans!("candidate_list.errors.candidate_set_changed", locale)
            }
            Self::NotDownloadable => trans!("finalise.print.errors_warning", locale),
        }
    }
}

/// Struct representing an error response to be sent to the client
#[derive(Serialize)]
pub struct ErrorResponse {
    error: ErrorResponseVariant,
    message: String,
    /// Set for errors whose texts are translated at render time.
    localised: Option<LocalisedMessage>,
}

/// The content of an error page. Carried on the response as an extension
/// until a section's error-page layer renders it in that section's layout.
#[derive(Clone)]
pub struct ErrorPage {
    pub status_code: StatusCode,
    pub title: String,
    pub message: String,
    /// Set for errors whose texts are translated at render time.
    localised: Option<LocalisedMessage>,
}

impl ErrorPage {
    /// Swap in the localised texts where they exist; other errors keep their
    /// English text.
    fn localise(mut self, locale: Locale) -> Self {
        if let Some(localised) = self.localised {
            if let Some(title) = localised.title(locale) {
                self.title = title;
            }
            self.message = localised.message(locale);
        }
        self
    }

    /// Remove the error page an [`ErrorResponse`] attached to `response`, if
    /// any, with its texts localised for `locale`.
    pub fn take_from(response: &mut Response, locale: Locale) -> Option<Self> {
        let page = response.extensions_mut().remove::<Self>()?;
        Some(page.localise(locale))
    }
}

/// Convert ErrorResponse into an HTTP response
impl IntoResponse for ErrorResponse {
    fn into_response(self) -> Response {
        let ErrorResponse {
            error,
            message,
            localised,
        } = self;
        let status_code = error.status_code();

        let page = ErrorPage {
            status_code,
            title: error.title().to_string(),
            message,
            localised,
        };

        let mut response = status_code.into_response();
        response.extensions_mut().insert(page);
        response
    }
}

/// Convert AppError into an HTTP response, via the ErrorResponse struct
impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        ErrorResponse::from_app_error(&self).into_response()
    }
}

/// Convert AppError into ErrorResponse, the AppError contains more information
/// that should not be exposed to the client, but should be logged at this point.
impl From<AppError> for ErrorResponse {
    fn from(err: AppError) -> Self {
        ErrorResponse::from_app_error(&err)
    }
}

impl ErrorResponse {
    fn from_app_error(err: &AppError) -> Self {
        // Infrastructure failures (database unreachable, broken schema) become a
        // 503 so clients and proxies can retry, regardless of which variant
        // carried the failure. Everything else maps per-variant in `build`.
        let response = if err.is_infrastructure_failure() {
            Self::service_unavailable()
        } else {
            Self::build(err)
        };
        log_app_error(err, &response);
        response
    }

    /// The temporary-outage response shared by every infrastructure failure.
    fn service_unavailable() -> Self {
        ErrorResponse {
            error: ErrorResponseVariant::ServiceUnavailable,
            message: "The service is temporarily unavailable. Please try again shortly."
                .to_string(),
            localised: None,
        }
    }

    fn build(err: &AppError) -> Self {
        use ErrorResponseVariant::*;

        let (error, message) = match err {
            AppError::NotFound(msg) => (NotFound, msg.to_string()),
            AppError::GenericNotFound => (NotFound, "Page not found".to_string()),
            AppError::Unauthorised => (
                Unauthorised,
                "You are not authorised to perform this action.".to_string(),
            ),
            AppError::MultipartFormError(_)
            | AppError::MultipartError(_)
            | AppError::FormRejection(_)
            | AppError::PathRejection(_)
            | AppError::JsonRejection(_)
            | AppError::QueryRejection(_) => invalid_request(),
            AppError::UserError(_)
            | AppError::TooManyCandidates { .. }
            | AppError::TooManyPersons { .. }
            | AppError::TooManyCandidateLists { .. }
            | AppError::TooManySubstituteSubmitters { .. }
            | AppError::TooManyNameAuthorisations { .. }
            | AppError::DuplicateCandidate
            | AppError::CandidateSetChanged
            | AppError::NotDownloadable
            | AppError::AmbiguousHash => (BadRequest, err.to_string()),
            AppError::Conflict => (Conflict, err.to_string()),
            AppError::TooManyDownloads { .. }
            | AppError::TooManyEvents { .. }
            | AppError::EventLimitReached { .. } => LocalisedMessage::from_error(err)
                .map_or_else(internal, |limit| {
                    (TooManyRequests, limit.message(Locale::En))
                }),
            AppError::EmlError(err) => (BadRequest, format!("EML error: {err}")),
            AppError::IncompleteData(err) => (
                BadRequest,
                format!("Missing data when generating PDF: {err}"),
            ),
            #[cfg(feature = "database")]
            AppError::DatabaseError(_) => internal(),
            #[cfg(feature = "acme")]
            AppError::AcmeError(_) => internal(),
            #[cfg(not(web))]
            AppError::UpstreamError(_) | AppError::AuthError(_) => internal(),
            AppError::InternalServerError
            | AppError::IntegrityViolation
            | AppError::ConfigLoadError(_)
            | AppError::PdfError(_)
            | AppError::DocxError(_)
            | AppError::MarkdownError(_)
            | AppError::TemplateError(_)
            | AppError::IoError(_)
            | AppError::EventDecodeError(_)
            | AppError::BrpError(_) => internal(),
        };

        ErrorResponse {
            error,
            message,
            localised: LocalisedMessage::from_error(err),
        }
    }
}

fn invalid_request() -> (ErrorResponseVariant, String) {
    (
        ErrorResponseVariant::BadRequest,
        LocalisedMessage::InvalidRequest.message(Locale::En),
    )
}

fn internal() -> (ErrorResponseVariant, String) {
    (
        ErrorResponseVariant::InternalServerError,
        "An internal server error occurred.".to_string(),
    )
}

/// Emit a single tracing event for an error response.
fn log_app_error(err: &AppError, response: &ErrorResponse) {
    match response.error {
        ErrorResponseVariant::InternalServerError | ErrorResponseVariant::ServiceUnavailable => {
            error!(error = ?err, "5xx error");
        }
        ErrorResponseVariant::BadRequest
        | ErrorResponseVariant::Conflict
        | ErrorResponseVariant::TooManyRequests
        | ErrorResponseVariant::Unauthorised
        | ErrorResponseVariant::NotFound => log_client_error(err),
    }
}

/// Warn about a 4xx error without echoing request input into the log.
fn log_client_error(err: &AppError) {
    if message_is_safe_to_log(err) {
        warn!(error = ?err, "4xx error");
    } else {
        warn!(kind = client_error_kind(err), "4xx error");
    }
}

/// The nested variant names of an error, e.g.
/// `FormRejection::FailedToDeserializeForm`. Debug of inner extractor errors
/// can echo request input, so the walk stops at the first non-identifier.
fn client_error_kind(err: &AppError) -> String {
    let dbg = format!("{err:?}");
    let mut kinds: Vec<&str> = dbg
        .split('(')
        .take_while(|part| part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .collect();
    kinds.dedup();
    kinds.join("::")
}

/// Return `true` when the user-facing `ErrorResponse.message` for this
/// variant is a constant or developer-authored string and can be safely
/// included in the log event. For variants where the message is built from
/// the inner extractor/validation error (which can echo request input),
/// this returns `false`.
fn message_is_safe_to_log(err: &AppError) -> bool {
    matches!(
        err,
        AppError::Unauthorised
            | AppError::GenericNotFound
            | AppError::UserError(_)
            | AppError::NotFound(_)
            | AppError::IncompleteData(_)
            | AppError::TooManyDownloads { .. }
            | AppError::TooManyEvents { .. }
            | AppError::EventLimitReached { .. }
            | AppError::TooManyPersons { .. }
            | AppError::TooManyCandidateLists { .. }
            | AppError::TooManySubstituteSubmitters { .. }
            | AppError::TooManyNameAuthorisations { .. }
            | AppError::DuplicateCandidate
            | AppError::CandidateSetChanged
            | AppError::NotDownloadable
            | AppError::Conflict
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AppError, Form};
    use axum::{
        body::Body,
        extract::{
            FromRequest, Multipart, Path, Request,
            rejection::{JsonRejection, MissingJsonContentType},
        },
        http::StatusCode,
        response::IntoResponse,
    };

    /// Both rate-limit errors become a 429 whose page is translated with the
    /// locale of the layer that takes it.
    #[test]
    fn rate_limit_errors_map_to_too_many_requests() {
        let cases = [
            (
                AppError::TooManyDownloads {
                    max: 20,
                    window: jiff::SignedDuration::from_hours(1),
                },
                Locale::En,
                "Too many downloads",
            ),
            (
                AppError::EventLimitReached { max: 20_000 },
                Locale::En,
                "You can still view everything you entered",
            ),
            (
                AppError::TooManyEvents {
                    max: 20,
                    window: jiff::SignedDuration::from_hours(1),
                },
                Locale::Nl,
                "Te veel wijzigingen",
            ),
            (
                AppError::EventLimitReached { max: 20_000 },
                Locale::Nl,
                "Te veel verzoeken",
            ),
        ];

        for (error, locale, expected) in cases {
            let mut response = error.into_response();

            assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);

            let page = ErrorPage::take_from(&mut response, locale).expect("error page");
            assert_eq!(page.status_code, StatusCode::TOO_MANY_REQUESTS);
            let texts = format!("{} {}", page.title, page.message);
            assert!(texts.contains(expected), "{texts}");
        }
    }

    /// Bad-request errors with a translation keep the variant title and get
    /// the message in the layer's locale.
    #[test]
    fn localised_bad_requests_are_translated() {
        let cases = [
            (
                AppError::DuplicateCandidate,
                Locale::Nl,
                "Een persoon kan maar één keer op een kandidatenlijst staan.",
            ),
            (
                AppError::CandidateSetChanged,
                Locale::En,
                "Reordering can only change the order of the current candidates.",
            ),
            (
                AppError::NotDownloadable,
                Locale::Nl,
                "Voordat u de documenten kunt printen, moet u eerst alle fouten in stap 1 oplossen.",
            ),
        ];

        for (error, locale, expected) in cases {
            let mut response = error.into_response();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);

            let page = ErrorPage::take_from(&mut response, locale).expect("error page");
            assert_eq!(page.title, "Bad request");
            assert_eq!(page.message, expected);
        }
    }

    #[tokio::test]
    async fn rejections_are_generic_on_the_page_and_specific_in_the_log() {
        #[derive(Debug, serde::Deserialize)]
        struct Switch {
            #[allow(dead_code)]
            lang: Locale,
        }
        let error = Form::<Switch>::from_request(
            Request::builder()
                .method("POST")
                .uri("/language")
                .header("Content-Type", "application/x-www-form-urlencoded")
                .body(Body::from("lang=bogus"))
                .unwrap(),
            &(),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("bogus"), "{error}");

        assert_eq!(
            client_error_kind(&error),
            "FormRejection::FailedToDeserializeFormBody"
        );

        let mut response = error.into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let page = ErrorPage::take_from(&mut response, Locale::Nl).expect("error page");
        assert_eq!(page.title, "Ongeldig verzoek");
        assert!(!page.message.contains("bogus"), "{}", page.message);
    }

    #[test]
    fn conflict_is_a_translated_409() {
        let mut response = AppError::Conflict.into_response();
        assert_eq!(response.status(), StatusCode::CONFLICT);

        let page = ErrorPage::take_from(&mut response, Locale::Nl).expect("error page");
        assert_eq!(page.title, "Gegevens gewijzigd");
        assert!(page.message.contains("opnieuw"), "{}", page.message);
    }

    /// Taking the page removes it, so it is rendered by one layer only, and a
    /// response that carries no page yields none.
    #[test]
    fn take_from_removes_the_page() {
        let mut response = AppError::GenericNotFound.into_response();
        assert!(ErrorPage::take_from(&mut response, Locale::En).is_some());
        assert!(ErrorPage::take_from(&mut response, Locale::En).is_none());

        let mut response = "fine".into_response();
        assert!(ErrorPage::take_from(&mut response, Locale::En).is_none());
    }

    fn get_multipart_error_request() -> Request<Body> {
        let body = "--boundary\r\n\
                Content-Disposition: form-data; name=\"fiel";

        Request::builder()
            .method("POST")
            .uri("/upload")
            .header("Content-Type", "multipart/form-data; boundary=boundary")
            .body(Body::from(body))
            .unwrap()
    }

    fn get_multipart_rejection_request() -> Request<Body> {
        Request::builder()
            .method("POST")
            .uri("/upload")
            .body(Body::from("not multipart"))
            .unwrap()
    }

    #[tokio::test]
    async fn app_error_variants_convert_to_error_response() {
        let form_rejection = Form::<bool>::from_request(
            Request::builder()
                .uri("/save")
                .body(Body::from("incorrect"))
                .unwrap(),
            &(),
        )
        .await
        .unwrap_err();
        let json_rejection: JsonRejection = MissingJsonContentType::default().into();
        let multipart_rejection = Multipart::from_request(get_multipart_rejection_request(), &())
            .await
            .unwrap_err();
        let mut multipart_form_result = Multipart::from_request(get_multipart_error_request(), &())
            .await
            .unwrap();
        let multipart_error = multipart_form_result.next_field().await.unwrap_err();
        let path_rejection = Path::<i32>::from_request(
            Request::builder()
                .uri("/not-a-number")
                .body(Body::empty())
                .unwrap(),
            &(),
        )
        .await
        .unwrap_err();

        let errors = vec![
            AppError::Unauthorised,
            AppError::InternalServerError,
            AppError::GenericNotFound,
            AppError::NotFound("missing".to_string()),
            AppError::from(askama::Error::Fmt),
            AppError::from(multipart_rejection),
            AppError::from(multipart_error),
            form_rejection,
            AppError::from(json_rejection),
            AppError::from(path_rejection),
            AppError::ConfigLoadError("bad".to_string()),
            AppError::IoError(std::io::Error::other("oh nooo")),
            #[cfg(feature = "database")]
            AppError::from(sqlx::Error::RowNotFound),
        ];

        for error in errors {
            let message = error.to_string();

            assert!(!message.is_empty());

            let mut response = ErrorResponse::from(error).into_response();
            let page = ErrorPage::take_from(&mut response, Locale::En).expect("error page");

            // The page and the response agree on the status, and every
            // variant carries texts to show.
            assert_eq!(page.status_code, response.status());
            assert!(!page.title.is_empty());
            assert!(!page.message.is_empty());
        }
    }
}
