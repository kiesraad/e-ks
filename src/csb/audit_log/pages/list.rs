use std::str::FromStr;

use askama::Template;
use axum::{extract::State, response::IntoResponse};

use validate::Validate;

use crate::{
    AppError, AppRequestState, Context, CsbContext, CsbMainStore, Event, HtmlTemplate, Locale,
    Query, StreamId,
    csb::audit_log::{
        links::{CsbMainLinks, CsbStreamLinks, stream_label, streams},
        pages::CsbAuditLogPath,
        structs::CsbAuditLogEntry,
    },
    filters,
    form::{FormData, ValidationError},
    pagination::Pagination,
    projection::CsbStream,
    store::{StoreData, StoreEvent},
    structs::{
        audit_log::{AuditEvent, EventTypeCategory, SubjectLinks},
        common::AuditLogSearch,
    },
    trans,
    utils::filter_query_suffix,
};

const PER_PAGE: usize = 20;

/// Event type categories grouped with their specific event keys, used by the
/// filter dropdown to render `<optgroup>`s with fine-grained `<option>`s.
///
/// Category label translations (referenced dynamically in the template):
/// trans!("audit_log.filter.category.import", _)
/// trans!("audit_log.filter.category.delete", _)
/// trans!("audit_log.filter.category.paper_correction", _)
/// trans!("audit_log.filter.category.correction", _)
/// trans!("audit_log.filter.category.brp_validation", _)
/// trans!("audit_log.filter.category.set_finished", _)
/// trans!("audit_log.filter.category.omission", _)
/// trans!("audit_log.filter.category.system", _)
/// trans!("audit_log.filter.category.registered_political_group", _)
/// trans!("audit_log.filter.category.hearing_details", _)
/// trans!("audit_log.filter.category.numbering", _)
/// trans!("audit_log.filter.category.objection", _)
///
/// Event type option labels (referenced dynamically in the template):
/// trans!("audit_log.event.paper_correction", _)
pub const EVENT_TYPES_BY_CATEGORY: &[EventTypeCategory] = &[
    EventTypeCategory {
        key: "import",
        event_types: &["import", "create_empty"],
    },
    EventTypeCategory {
        key: "delete",
        event_types: &["delete"],
    },
    EventTypeCategory {
        key: "paper_correction",
        // key() delegates to the wrapped PgEvent, so filter by category string
        event_types: &["paper_correction"],
    },
    EventTypeCategory {
        key: "correction",
        event_types: &["update_correction"],
    },
    EventTypeCategory {
        key: "brp_validation",
        event_types: &[
            "brp_lookup",
            "brp_person_checked",
            "set_brp_finding_handled",
            "set_brp_status",
        ],
    },
    EventTypeCategory {
        key: "set_finished",
        event_types: &["set_finished"],
    },
    EventTypeCategory {
        key: "omission",
        event_types: &[
            "create_omission",
            "update_omission",
            "delete_omission",
            "set_omission_status",
            "set_omission_part_status",
        ],
    },
    EventTypeCategory {
        key: "registered_political_group",
        event_types: &[
            "create_registered_political_group",
            "update_registered_political_group",
            "delete_registered_political_group",
        ],
    },
    EventTypeCategory {
        key: "hearing_details",
        event_types: &["update_hearing_details"],
    },
    EventTypeCategory {
        key: "numbering",
        event_types: &["update_list_order"],
    },
    EventTypeCategory {
        key: "objection",
        event_types: &["add_objection", "update_objection", "delete_objection"],
    },
    EventTypeCategory {
        key: "system",
        event_types: &["login", "logout"],
    },
];

/// Filters for the CSB audit log list view.
#[derive(Debug, Default, Clone, serde::Deserialize, serde::Serialize, Validate)]
#[validate(target = "CsbAuditLogFilterTarget")]
pub struct CsbAuditLogFilter {
    /// The stream can be:
    /// - empty to show the CSB main stream
    /// - a UUID string to show that import stream
    #[validate(parse = "StreamId", optional)]
    #[serde(default)]
    #[serde(skip_serializing_if = "String::is_empty")]
    pub stream: String,
    #[validate(parse = "CsbAuditLogEventType", optional)]
    #[serde(default)]
    #[serde(skip_serializing_if = "String::is_empty")]
    pub event_type: String,
    #[validate(parse = "AuditLogSearch", optional)]
    #[serde(default)]
    #[serde(skip_serializing_if = "String::is_empty")]
    pub search: String,
}

/// The validated [`CsbAuditLogFilter`].
#[derive(Default, Clone)]
pub struct CsbAuditLogFilterTarget {
    stream: Option<StreamId>,
    event_type: Option<CsbAuditLogEventType>,
    search: Option<AuditLogSearch>,
}

/// A category or event type offered by [`EVENT_TYPES_BY_CATEGORY`].
#[derive(Clone, Copy)]
pub struct CsbAuditLogEventType(&'static str);

impl FromStr for CsbAuditLogEventType {
    type Err = ValidationError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        EventTypeCategory::find_key(EVENT_TYPES_BY_CATEGORY, value).map(Self)
    }
}

impl CsbAuditLogFilter {
    pub fn as_query_suffix(&self) -> String {
        filter_query_suffix(self)
    }

    pub fn is_active(&self) -> bool {
        !self.stream.is_empty() || !self.event_type.is_empty() || !self.search.is_empty()
    }
}

#[derive(Template)]
#[template(path = "csb/audit_log/pages/list.html")]
struct CsbAuditLogTemplate {
    entries: Vec<CsbAuditLogEntry>,
    pagination: crate::pagination::PaginationInfo,
    filter: FormData<CsbAuditLogFilter>,
    /// Import streams available for filtering: (stream_id, label).
    import_streams: Vec<(StreamId, String)>,
    event_types_by_category: &'static [EventTypeCategory],
    /// Current list URL (page + filters), used so the detail overlay can
    /// return to the same view when closed.
    return_url: String,
}

fn filter_events<'a, E: Event + AuditEvent + crate::HasCsbUser + 'a>(
    iter: impl DoubleEndedIterator<Item = &'a StoreEvent<E>> + 'a,
    stream_id: StreamId,
    label: String,
    locale: Locale,
    links: &'a dyn SubjectLinks,
    event_type: Option<&'a str>,
    search: Option<&'a str>,
) -> impl Iterator<Item = CsbAuditLogEntry> + 'a {
    iter.rev()
        .filter(move |event| {
            event_type.is_none_or(|et| event.payload.category() == et || event.payload.key() == et)
        })
        .map(move |event| {
            CsbAuditLogEntry::from_event(event, stream_id, label.clone(), locale, links)
        })
        .filter(move |e| search.is_none_or(|q| e.matches_search(q)))
}

/// Collects the filtered audit log entries of the selected stream: the
/// political group's stream the `stream` filter points at, or the committee
/// main stream.
fn collect_entries(
    import_stores: &[CsbStream],
    pre_submission_stores: &[CsbStream],
    main_store: &CsbMainStore,
    filter: &CsbAuditLogFilterTarget,
    locale: Locale,
    redirect_to: &str,
) -> Result<Vec<CsbAuditLogEntry>, AppError> {
    let active_event_type = filter.event_type.map(|event_type| event_type.0);
    let active_search = filter.search.as_deref().map(String::as_str);

    let entries = if let Some(stream_id) = filter.stream {
        let links = CsbStreamLinks::find(import_stores, pre_submission_stores, stream_id)?;
        filter_events(
            links.data.events().iter(),
            stream_id,
            links.stream_label(locale),
            locale,
            &links,
            active_event_type,
            active_search,
        )
        .collect()
    } else {
        let links = CsbMainLinks {
            store: main_store,
            streams: import_stores,
            locale,
            redirect_to,
        };
        let data = main_store.snapshot();
        filter_events(
            data.events().iter(),
            main_store.stream_id,
            trans!("audit_log.filter.csb_main_stream", locale),
            locale,
            &links,
            active_event_type,
            active_search,
        )
        .collect()
    };

    Ok(entries)
}

/// A short label for each political group's stream, for the stream filter.
fn stream_labels(
    import_stores: &[CsbStream],
    pre_submission_stores: &[CsbStream],
    locale: Locale,
) -> Vec<(StreamId, String)> {
    streams(import_stores, pre_submission_stores)
        .map(|(store, pre_submission)| {
            (
                store.stream_id,
                stream_label(&store.snapshot(), pre_submission, locale),
            )
        })
        .collect()
}

pub async fn csb_audit_log<S: AppRequestState>(
    _: CsbAuditLogPath,
    context: CsbContext,
    main_store: CsbMainStore,
    State(state): State<S>,
    pagination: Pagination,
    Query(filter): Query<CsbAuditLogFilter>,
) -> Result<impl IntoResponse, AppError> {
    let locale = context.session.locale;
    let import_stores = state
        .csb_store_registry()
        .stores_for_election(context.election)
        .await?;
    let pre_submission_stores = state
        .pre_submission_store_registry()
        .stores_for_election(context.election)
        .await?;

    let import_stream_labels = stream_labels(&import_stores, &pre_submission_stores, locale);
    let pagination = Pagination {
        per_page: PER_PAGE,
        ..pagination
    };
    let filter_suffix = filter.as_query_suffix();
    let requested_url = format!("{CsbAuditLogPath}{}{filter_suffix}", pagination.as_query());

    // An invalid filter matches nothing; the form shows what is wrong with it.
    let (all_entries, filter) = match filter.clone().validate_create() {
        Ok(valid) => (
            collect_entries(
                &import_stores,
                &pre_submission_stores,
                &main_store,
                &valid,
                locale,
                &requested_url,
            )?,
            FormData::new_with_data(filter),
        ),
        Err(form) => (Vec::new(), form),
    };

    let pagination = pagination.set_total(all_entries.len());

    let entries = all_entries
        .into_iter()
        .skip(pagination.offset())
        .take(pagination.limit())
        .collect();

    let return_url = format!(
        "{CsbAuditLogPath}{}{filter_suffix}",
        pagination.url(pagination.page, pagination.per_page)
    );

    Ok(HtmlTemplate(
        CsbAuditLogTemplate {
            entries,
            pagination,
            filter,
            import_streams: import_stream_labels,
            event_types_by_category: EVENT_TYPES_BY_CATEGORY,
            return_url,
        },
        context,
    ))
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::*;
    use crate::{Query, projection::WithCorrections, structs::common::Appellation};
    use axum::{extract::State, http::StatusCode, response::IntoResponse};

    use crate::{
        AppError, AppState, CsbAction, CsbContext, CsbMainAction, CsbMainStore, CsbUser,
        ElectionConfig, StreamId,
        csb::audit_log::pages::CsbAuditLogPath,
        pagination::Pagination,
        structs::csb::{Omission, OmissionCategory},
        test_utils::response_body_string,
    };

    fn no_filter() -> Query<CsbAuditLogFilter> {
        Query(CsbAuditLogFilter::default())
    }

    /// Paper corrections delegate `key()` to the wrapped `PgEvent` and are
    /// filtered by their category instead.
    #[test]
    fn filter_offers_every_event_key() {
        crate::structs::audit_log::assert_lists_every_key(
            EVENT_TYPES_BY_CATEGORY,
            &[
                include_str!("../../../projection/csb_data/event.rs"),
                include_str!("../../../projection/csb_main/event.rs"),
            ],
        );
    }

    async fn call(
        main_store: CsbMainStore,
        state: AppState,
        filter: Query<CsbAuditLogFilter>,
    ) -> Result<axum::response::Response, AppError> {
        Ok(csb_audit_log(
            CsbAuditLogPath,
            CsbContext::new_test(),
            main_store,
            State(state),
            Pagination::default(),
            filter,
        )
        .await?
        .into_response())
    }

    #[tokio::test]
    async fn renders_empty_audit_log() -> Result<(), AppError> {
        let response = call(
            CsbMainStore::new_for_test(),
            AppState::new_for_tests().await,
            no_filter(),
        )
        .await?;

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_body_string(response).await;
        assert!(body.contains("Audit log"));
        // Should show empty message, not a table
        assert!(!body.contains("<table"));

        Ok(())
    }

    /// BRP requests are an event type of their own, so the log can be
    /// narrowed to just what was sent to the BRP.
    #[tokio::test]
    async fn brp_lookups_can_be_filtered_on() -> Result<(), AppError> {
        use crate::structs::brp::{BrpField, BrpLookup, BrpLookupOutcome, BrpQuery};

        let state = AppState::new_for_tests().await;
        let stream_id = StreamId::new();
        let csb_store = state
            .csb_store_for_stream(stream_id, ElectionConfig::EK27)
            .await?;
        csb_store
            .update(CsbAction::SetFinished(true).by(CsbUser::new_test()))
            .await?;
        csb_store
            .update(
                CsbAction::BrpLookup(BrpLookup {
                    persons: vec![],
                    query: BrpQuery::ConsultWithBsn {
                        bsn: vec!["999992806".parse().unwrap()],
                        fields: vec![BrpField::Bsn],
                    },
                    outcome: BrpLookupOutcome::Returned { count: 0 },
                })
                .by(CsbUser::new_test()),
            )
            .await?;

        let response = call(
            CsbMainStore::new_for_test(),
            state,
            Query(CsbAuditLogFilter {
                stream: stream_id.to_string(),
                event_type: "brp_lookup".to_string(),
                ..Default::default()
            }),
        )
        .await?;

        let body = response_body_string(response).await;
        assert!(body.contains("<td>Consulted the BRP</td>"), "{body}");
        assert!(!body.contains("<td>Set finished state</td>"));
        // Offered in the filter, under the BRP check category.
        assert!(body.contains(r#"<option value="brp_lookup""#));
        assert!(body.contains(r#"<optgroup label="BRP check">"#));

        Ok(())
    }

    #[tokio::test]
    async fn renders_pre_submission_stream_events() -> Result<(), AppError> {
        let state = AppState::new_for_tests().await;
        let stream_id = StreamId::new();
        let store = state
            .pre_submission_store_registry()
            .get_or_create(stream_id, ElectionConfig::EK27)
            .await?;
        store
            .update(CsbAction::SetFinished(true).by(CsbUser::new_test()))
            .await?;

        let response = call(
            CsbMainStore::new_for_test(),
            state,
            Query(CsbAuditLogFilter {
                stream: stream_id.to_string(),
                ..Default::default()
            }),
        )
        .await?;

        let body = response_body_string(response).await;
        assert!(body.contains("<td>Set finished state</td>"));
        assert!(body.contains("(pre-submission)"), "{body}");

        Ok(())
    }

    #[tokio::test]
    async fn renders_import_stream_events_from_deleted_stream() -> Result<(), AppError> {
        let state = AppState::new_for_tests().await;
        let import_stream_id = StreamId::new();
        let csb_store = state
            .csb_store_for_stream(import_stream_id, ElectionConfig::EK27)
            .await?;
        let mut pg = csb_store
            .snapshot()
            .pg(WithCorrections::All)
            .get_political_group()
            .clone();
        pg.appellation = Appellation::from_str("Test Partij").ok();
        csb_store.set_political_group(pg);
        csb_store
            .update(CsbAction::Delete.by(CsbUser::new_test()))
            .await?;

        let response = call(
            CsbMainStore::new_for_test(),
            state,
            Query(CsbAuditLogFilter {
                stream: import_stream_id.to_string(),
                ..Default::default()
            }),
        )
        .await?;

        let body = response_body_string(response).await;
        assert!(
            body.chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>()
                .contains(">TestPartij(deleted)</option>")
        );

        Ok(())
    }

    #[tokio::test]
    async fn shows_events_newest_first() -> Result<(), AppError> {
        let state = AppState::new_for_tests().await;
        let import_stream_id = StreamId::new();
        let csb_store = state
            .csb_store_for_stream(import_stream_id, ElectionConfig::EK27)
            .await?;
        csb_store
            .update(CsbAction::SetFinished(true).by(CsbUser::new_test()))
            .await?;
        csb_store
            .update(
                CsbAction::CreateOmission(Omission::new(
                    OmissionCategory::Appellation,
                    "test".parse().unwrap(),
                    "test".parse().unwrap(),
                    Some("test".parse().unwrap()),
                ))
                .by(CsbUser::new_test()),
            )
            .await?;

        let response = call(
            CsbMainStore::new_for_test(),
            state,
            Query(CsbAuditLogFilter {
                stream: import_stream_id.to_string(),
                ..Default::default()
            }),
        )
        .await?;

        let body = response_body_string(response).await;
        let finished_pos = body
            .find("<td>Set finished state</td>")
            .expect("set finished event");
        let omission_pos = body
            .find("<td>Created omission</td>")
            .expect("create omission event");
        assert!(
            omission_pos < finished_pos,
            "newer event (create omission) should appear before older event (set finished)"
        );

        Ok(())
    }

    #[tokio::test]
    async fn paginates_results() -> Result<(), AppError> {
        let main_store = CsbMainStore::new_for_test();
        for _ in 0..PER_PAGE + 5 {
            main_store.update(CsbMainAction::Login).await?;
        }

        let response = call(main_store, AppState::new_for_tests().await, no_filter()).await?;

        let body = response_body_string(response).await;
        assert!(body.contains("Pagination"));
        let row_count = body.matches("<td>Signed in</td>").count();
        assert_eq!(row_count, PER_PAGE);

        Ok(())
    }

    #[tokio::test]
    async fn filters_by_main_stream() -> Result<(), AppError> {
        let main_store = CsbMainStore::new_for_test();
        main_store.update(CsbMainAction::Login).await?;

        let state = AppState::new_for_tests().await;
        let csb_store = state
            .csb_store_for_stream(StreamId::new(), ElectionConfig::EK27)
            .await?;
        csb_store
            .update(CsbAction::SetFinished(true).by(CsbUser::new_test()))
            .await?;

        let response = call(main_store, state, no_filter()).await?;

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_body_string(response).await;
        assert!(body.contains("<table"));
        assert!(body.contains("<td>Signed in</td>"));
        assert!(body.contains("<td class=\"break-anywhere\">Main CSB stream</td>"));
        assert!(!body.contains("<td>Set finished state</td>"));

        Ok(())
    }

    #[tokio::test]
    async fn filters_by_import_stream() -> Result<(), AppError> {
        let main_store = CsbMainStore::new_for_test();
        main_store.update(CsbMainAction::Login).await?;

        let state = AppState::new_for_tests().await;
        let import_stream_id = StreamId::new();
        let csb_store = state
            .csb_store_for_stream(import_stream_id, ElectionConfig::EK27)
            .await?;
        csb_store
            .update(CsbAction::SetFinished(true).by(CsbUser::new_test()))
            .await?;

        let response = call(
            main_store,
            state,
            Query(CsbAuditLogFilter {
                stream: import_stream_id.to_string(),
                ..Default::default()
            }),
        )
        .await?;

        let body = response_body_string(response).await;
        assert!(!body.contains("<td>Signed in</td>"));
        assert!(body.contains("<td>Set finished state</td>"));

        Ok(())
    }

    #[tokio::test]
    async fn filters_by_event_type() -> Result<(), AppError> {
        let main_store = CsbMainStore::new_for_test();
        main_store.update(CsbMainAction::Login).await?;

        let state = AppState::new_for_tests().await;
        let import_stream_id = StreamId::new();
        let csb_store = state
            .csb_store_for_stream(import_stream_id, ElectionConfig::EK27)
            .await?;
        csb_store
            .update(CsbAction::SetFinished(true).by(CsbUser::new_test()))
            .await?;

        let response = call(
            main_store,
            state,
            Query(CsbAuditLogFilter {
                stream: import_stream_id.to_string(),
                event_type: "set_finished".to_string(),
                ..Default::default()
            }),
        )
        .await?;

        let body = response_body_string(response).await;
        assert!(body.contains("<td>Set finished state</td>"));
        assert!(!body.contains("<td>Signed in</td>"));

        Ok(())
    }

    #[tokio::test]
    async fn searches_by_description() -> Result<(), AppError> {
        let main_store = CsbMainStore::new_for_test();
        main_store.update(CsbMainAction::Login).await?;

        let state = AppState::new_for_tests().await;
        let csb_store = state
            .csb_store_for_stream(StreamId::new(), ElectionConfig::EK27)
            .await?;
        csb_store
            .update(CsbAction::SetFinished(true).by(CsbUser::new_test()))
            .await?;

        let response = call(
            main_store,
            state,
            Query(CsbAuditLogFilter {
                search: "Developer".to_string(),
                ..Default::default()
            }),
        )
        .await?;

        let body = response_body_string(response).await;
        assert!(body.contains("<td>Signed in</td>"));
        assert!(!body.contains("<td>Set finished state</td>"));

        Ok(())
    }

    #[tokio::test]
    async fn an_invalid_filter_shows_an_error_and_no_entries() -> Result<(), AppError> {
        for filter in [
            CsbAuditLogFilter {
                search: "a".repeat(201),
                ..Default::default()
            },
            CsbAuditLogFilter {
                stream: "not-a-stream".to_string(),
                ..Default::default()
            },
            CsbAuditLogFilter {
                event_type: "not_an_event_type".to_string(),
                ..Default::default()
            },
        ] {
            let main_store = CsbMainStore::new_for_test();
            main_store.update(CsbMainAction::Login).await?;

            let response = call(main_store, AppState::new_for_tests().await, Query(filter)).await?;

            assert_eq!(response.status(), StatusCode::OK);
            let body = response_body_string(response).await;
            assert!(body.contains(r#"<span class="error">"#));
            assert!(!body.contains("<td>Signed in</td>"));
        }

        Ok(())
    }

    #[tokio::test]
    async fn reset_button_only_shown_when_filter_active() -> Result<(), AppError> {
        let main_store = CsbMainStore::new_for_test();
        main_store.update(CsbMainAction::Login).await?;

        let state = AppState::new_for_tests().await;

        let response = call(main_store.clone(), state.clone(), no_filter()).await?;
        let body = response_body_string(response).await;
        assert!(!body.contains("/csb/audit-log\" class=\"button secondary\">"));

        let response = call(
            main_store,
            state,
            Query(CsbAuditLogFilter {
                event_type: "system".to_string(),
                ..Default::default()
            }),
        )
        .await?;
        let body = response_body_string(response).await;
        assert!(body.contains("/csb/audit-log\" class=\"button secondary\">"));

        Ok(())
    }

    #[tokio::test]
    async fn detail_links_preserve_filter_as_redirect() -> Result<(), AppError> {
        let main_store = CsbMainStore::new_for_test();
        main_store.update(CsbMainAction::Login).await?;

        let response = call(
            main_store,
            AppState::new_for_tests().await,
            Query(CsbAuditLogFilter {
                event_type: "login".to_string(),
                ..Default::default()
            }),
        )
        .await?;

        let body = response_body_string(response).await;
        // The detail link carries a redirect_to pointing back at the current,
        // filtered list view so closing the overlay restores it.
        assert!(body.contains("redirect_to="));
        let encoded = urlencoding::encode("/csb/audit-log?per_page=20&event_type=login");
        assert!(
            body.contains(encoded.as_ref()),
            "expected detail link to encode the filtered return URL"
        );

        Ok(())
    }
}
