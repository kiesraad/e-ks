use std::str::FromStr;

use askama::Template;
use axum::response::IntoResponse;

use validate::Validate;

use crate::{
    AppError, Context, Event, HtmlTemplate, PgStore, Query,
    audit_log::{AuditLogEntry, PgLinks, paths::AuditLogPath},
    filters,
    form::{FormData, ValidationError},
    pagination::Pagination,
    store::StoreData,
    structs::{audit_log::EventTypeCategory, common::AuditLogSearch},
    utils::filter_query_suffix,
};

const PER_PAGE: usize = 20;

/// Event type categories grouped with their specific event keys, used by the
/// filter dropdown to render `<optgroup>`s with fine-grained `<option>`s.
///
/// Category label translations (referenced dynamically in the template):
/// trans!("audit_log.filter.category.political_group", _)
/// trans!("audit_log.filter.category.person", _)
/// trans!("audit_log.filter.category.candidate_list", _)
/// trans!("audit_log.filter.category.name_authorisation", _)
/// trans!("audit_log.filter.category.list_submitter", _)
/// trans!("audit_log.filter.category.substitute_submitter", _)
/// trans!("audit_log.filter.category.system", _)
/// trans!("audit_log.filter.category.import", _)
pub const EVENT_TYPES_BY_CATEGORY: &[EventTypeCategory] = &[
    EventTypeCategory {
        key: "political_group",
        event_types: &["update_political_group"],
    },
    EventTypeCategory {
        key: "person",
        event_types: &[
            "create_person",
            "update_person",
            "update_person_address",
            "update_person_representative",
            "delete_person",
        ],
    },
    EventTypeCategory {
        key: "candidate_list",
        event_types: &[
            "create_candidate_list",
            "update_candidate_list_districts",
            "update_candidate_list_order",
            "add_candidate_to_list",
            "remove_candidate_from_list",
            "delete_candidate_list",
        ],
    },
    EventTypeCategory {
        key: "name_authorisation",
        event_types: &[
            "create_name_authorisation",
            "update_name_authorisation",
            "delete_name_authorisation",
        ],
    },
    EventTypeCategory {
        key: "list_submitter",
        event_types: &["update_list_submitter"],
    },
    EventTypeCategory {
        key: "substitute_submitter",
        event_types: &[
            "create_substitute_submitter",
            "update_substitute_submitter",
            "delete_substitute_submitter",
        ],
    },
    EventTypeCategory {
        key: "system",
        event_types: &[
            "login",
            "logout",
            "developer_login",
            "download_file",
            "hide_download_warning",
            "export_csv",
            "import_csv",
        ],
    },
    EventTypeCategory {
        key: "import",
        event_types: &["import"],
    },
];

#[derive(Debug, Default, Clone, serde::Deserialize, serde::Serialize, Validate)]
#[validate(target = "AuditLogFilterTarget")]
pub struct AuditLogFilter {
    #[validate(parse = "AuditLogEventType", optional)]
    #[serde(default)]
    #[serde(skip_serializing_if = "String::is_empty")]
    pub event_type: String,
    #[validate(parse = "AuditLogSearch", optional)]
    #[serde(default)]
    #[serde(skip_serializing_if = "String::is_empty")]
    pub search: String,
}

/// The validated [`AuditLogFilter`].
#[derive(Default, Clone)]
pub struct AuditLogFilterTarget {
    event_type: Option<AuditLogEventType>,
    search: Option<AuditLogSearch>,
}

/// A category or event type offered by [`EVENT_TYPES_BY_CATEGORY`].
#[derive(Clone, Copy)]
pub struct AuditLogEventType(&'static str);

impl FromStr for AuditLogEventType {
    type Err = ValidationError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        EventTypeCategory::find_key(EVENT_TYPES_BY_CATEGORY, value).map(Self)
    }
}

impl AuditLogFilterTarget {
    fn event_type(&self) -> Option<&'static str> {
        self.event_type.map(|event_type| event_type.0)
    }

    fn search(&self) -> Option<&str> {
        self.search.as_deref().map(String::as_str)
    }
}

impl AuditLogFilter {
    /// Build a query string fragment (with leading `&`) for the active filters.
    pub fn as_query_suffix(&self) -> String {
        filter_query_suffix(self)
    }

    pub fn is_active(&self) -> bool {
        !self.event_type.is_empty() || !self.search.is_empty()
    }
}

#[derive(Template)]
#[template(path = "pg/audit_log/pages/list.html")]
struct AuditLogTemplate {
    entries: Vec<AuditLogEntry>,
    pagination: crate::pagination::PaginationInfo,
    filter: FormData<AuditLogFilter>,
    event_types_by_category: &'static [EventTypeCategory],
    return_url: String,
}

pub async fn audit_log(
    _: AuditLogPath,
    context: Context,
    store: PgStore,
    pagination: Pagination,
    Query(filter): Query<AuditLogFilter>,
) -> Result<impl IntoResponse, AppError> {
    let locale = context.session.locale;

    // An invalid filter matches nothing; the form shows what is wrong with it.
    let (valid, filter) = match filter.clone().validate_create() {
        Ok(valid) => (Some(valid), FormData::new_with_data(filter)),
        Err(form) => (None, form),
    };
    let active_event_type = valid.as_ref().and_then(AuditLogFilterTarget::event_type);
    let active_search = valid.as_ref().and_then(AuditLogFilterTarget::search);

    let pagination = Pagination {
        per_page: PER_PAGE,
        ..pagination
    };
    let filter_suffix = filter.data.as_query_suffix();
    let requested_url = format!("{AuditLogPath}{}{filter_suffix}", pagination.as_query());
    let data = store.snapshot();
    let links = PgLinks {
        stream_id: store.stream_id,
        data: &data,
        redirect_to: &requested_url,
    };

    // Convert all events to entries, applying event_type filter early
    let all_entries: Vec<AuditLogEntry> = data
        .events()
        .iter()
        .rev()
        .filter(|_| valid.is_some())
        .filter(|event| {
            active_event_type
                .map(|et| event.payload.category() == et || event.payload.key() == et)
                .unwrap_or(true)
        })
        .map(|event| AuditLogEntry::new(event, locale, &links))
        .filter(|entry| {
            active_search
                .map(|q| entry.matches_search(q))
                .unwrap_or(true)
        })
        .collect();

    let pagination = pagination.set_total(all_entries.len());

    let entries: Vec<AuditLogEntry> = all_entries
        .into_iter()
        .skip(pagination.offset())
        .take(pagination.limit())
        .collect();

    let return_url = format!(
        "{AuditLogPath}{}{filter_suffix}",
        pagination.url(pagination.page, pagination.per_page)
    );

    Ok(HtmlTemplate(
        AuditLogTemplate {
            entries,
            pagination,
            filter,
            event_types_by_category: EVENT_TYPES_BY_CATEGORY,
            return_url,
        },
        context,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AppError, Context, PgStore, Query,
        pagination::Pagination,
        structs::persons::PersonId,
        test_utils::{response_body_string, sample_person, sample_political_group},
    };
    use axum::{http::StatusCode, response::IntoResponse};

    fn no_filter() -> Query<AuditLogFilter> {
        Query(AuditLogFilter::default())
    }

    #[test]
    fn filter_offers_every_event_key() {
        crate::structs::audit_log::assert_lists_every_key(
            EVENT_TYPES_BY_CATEGORY,
            &[include_str!("../event_info.rs")],
        );
    }

    #[tokio::test]
    async fn renders_empty_audit_log() -> Result<(), AppError> {
        let store = PgStore::new_for_test();

        let response = audit_log(
            AuditLogPath {},
            Context::new_test_without_db(),
            store,
            Pagination::default(),
            no_filter(),
        )
        .await
        .unwrap()
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_body_string(response).await;
        assert!(body.contains("Audit log"));
        // Should show empty message, not a table
        assert!(!body.contains("<table"));

        Ok(())
    }

    #[tokio::test]
    async fn renders_events_in_table() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let person = sample_person(PersonId::new());
        person.create(&store).await?;

        let response = audit_log(
            AuditLogPath {},
            Context::new_test_without_db(),
            store,
            Pagination::default(),
            no_filter(),
        )
        .await
        .unwrap()
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_body_string(response).await;
        assert!(body.contains("<table"));
        assert!(body.contains("<td class=\"truncate\">Created person</td>"));
        assert!(body.contains(&person.name.display()));

        Ok(())
    }

    #[tokio::test]
    async fn shows_events_in_reverse_chronological_order() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let pg = sample_political_group();
        pg.update(&store).await?;
        let person = sample_person(PersonId::new());
        person.create(&store).await?;

        let response = audit_log(
            AuditLogPath {},
            Context::new_test_without_db(),
            store,
            Pagination::default(),
            no_filter(),
        )
        .await
        .unwrap()
        .into_response();

        let body = response_body_string(response).await;
        let person_pos = body
            .find("<td class=\"truncate\">Created person</td>")
            .expect("person event");
        let pg_pos = body
            .find("<td class=\"truncate\">Updated political group</td>")
            .expect("pg event");
        assert!(
            person_pos < pg_pos,
            "newest event (create person) should appear before older event (update pg)"
        );

        Ok(())
    }

    #[tokio::test]
    async fn paginates_results() -> Result<(), AppError> {
        let store = PgStore::new_for_test();

        // Create more events than PER_PAGE
        for _ in 0..PER_PAGE + 5 {
            let person = sample_person(PersonId::new());
            person.create(&store).await?;
        }

        let response = audit_log(
            AuditLogPath {},
            Context::new_test_without_db(),
            store,
            Pagination::default(),
            no_filter(),
        )
        .await
        .unwrap()
        .into_response();

        let body = response_body_string(response).await;
        // Should show pagination controls
        assert!(body.contains("Pagination"));
        // Count table rows - should be PER_PAGE
        let row_count = body
            .matches("<td class=\"truncate\">Created person</td>")
            .count();
        assert_eq!(row_count, PER_PAGE);

        Ok(())
    }

    #[tokio::test]
    async fn detail_links_preserve_page_and_filter_as_redirect() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        for _ in 0..PER_PAGE + 5 {
            sample_person(PersonId::new()).create(&store).await?;
        }

        let response = audit_log(
            AuditLogPath {},
            Context::new_test_without_db(),
            store,
            Pagination {
                page: 2,
                ..Default::default()
            },
            Query(AuditLogFilter {
                event_type: "person".to_string(),
                search: String::new(),
            }),
        )
        .await
        .unwrap()
        .into_response();

        let body = response_body_string(response).await;
        // Closing the detail overlay must return to this page with its filter.
        let encoded = urlencoding::encode("/audit-log?page=2&per_page=20&event_type=person");
        assert!(
            body.contains(&format!("redirect_to={encoded}")),
            "expected detail links to encode the paginated, filtered return URL"
        );
        assert!(
            body.contains(&format!("/update?&#38;redirect_to={encoded}\"")),
            "expected subject links to return to the paginated, filtered list"
        );

        Ok(())
    }

    #[tokio::test]
    async fn filters_by_event_type() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let pg = sample_political_group();
        pg.update(&store).await?;
        let person = sample_person(PersonId::new());
        person.create(&store).await?;

        let response = audit_log(
            AuditLogPath {},
            Context::new_test_without_db(),
            store,
            Pagination::default(),
            Query(AuditLogFilter {
                event_type: "person".to_string(),
                search: String::new(),
            }),
        )
        .await
        .unwrap()
        .into_response();

        let body = response_body_string(response).await;
        assert!(body.contains("<td class=\"truncate\">Created person</td>"));
        assert!(!body.contains("<td class=\"truncate\">Updated political group</td>"));

        Ok(())
    }

    #[tokio::test]
    async fn filters_by_specific_event_key() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let person = sample_person(PersonId::new());
        person.create(&store).await?;
        let other = sample_person(PersonId::new());
        other.create(&store).await?;
        other.delete(&store).await?;

        let response = audit_log(
            AuditLogPath {},
            Context::new_test_without_db(),
            store,
            Pagination::default(),
            Query(AuditLogFilter {
                event_type: "delete_person".to_string(),
                search: String::new(),
            }),
        )
        .await
        .unwrap()
        .into_response();

        let body = response_body_string(response).await;
        assert!(body.contains("<td class=\"truncate\">Deleted person</td>"));
        assert!(!body.contains("<td class=\"truncate\">Created person</td>"));

        Ok(())
    }

    #[tokio::test]
    async fn reset_button_only_shown_when_filter_active() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let person = sample_person(PersonId::new());
        person.create(&store).await?;

        let response = audit_log(
            AuditLogPath {},
            Context::new_test_without_db(),
            store.clone(),
            Pagination::default(),
            no_filter(),
        )
        .await
        .unwrap()
        .into_response();

        let body = response_body_string(response).await;
        assert!(!body.contains("/audit-log\" class=\"button secondary\">Reset"));

        let response = audit_log(
            AuditLogPath {},
            Context::new_test_without_db(),
            store,
            Pagination::default(),
            Query(AuditLogFilter {
                event_type: "person".to_string(),
                search: String::new(),
            }),
        )
        .await
        .unwrap()
        .into_response();

        let body = response_body_string(response).await;
        assert!(body.contains("/audit-log\" class=\"button secondary\">Reset"));

        Ok(())
    }

    /// In paper-corrections mode the audit log lists only the CSB's
    /// corrections, never the source stream's own events.
    #[tokio::test]
    async fn paper_corrections_mode_lists_only_csb_corrections() -> Result<(), AppError> {
        use crate::{CsbAction, CsbStore, StreamId, test_utils::sample_political_group};

        // Source stream with an event of its own.
        let source = PgStore::new_for_test();
        let person = sample_person(PersonId::new());
        person.create(&source).await?;

        // Import the source stream the way `do_import` does: the snapshot
        // excludes the source event log.
        let events = source.snapshot().events().to_vec();
        let snapshot = crate::PgStoreData::snapshot_until(&events, usize::MAX);
        let csb_store = CsbStore::new_for_test();
        csb_store
            .update(CsbAction::Import {
                hash: [1; 32],
                source_stream_id: StreamId::new(),
                snapshot: Box::new(snapshot),
            })
            .await?;

        let store = csb_store.paper_corrections();
        sample_political_group().update(&store).await?;

        let response = audit_log(
            AuditLogPath {},
            Context::new_test_without_db(),
            store,
            Pagination::default(),
            no_filter(),
        )
        .await
        .unwrap()
        .into_response();

        let body = response_body_string(response).await;
        assert!(body.contains("<td class=\"truncate\">Updated political group</td>"));
        assert!(!body.contains("<td class=\"truncate\">Created person</td>"));
        // The import that seeds the corrections is event #1, the correction #2.
        assert!(body.contains("<td>1</td>"));
        assert!(body.contains("<td class=\"truncate\">Imported political group</td>"));
        assert!(body.contains("<td>2</td>"));

        Ok(())
    }

    /// The import event honours the event-type filter: it appears under the
    /// "import" type and is excluded from unrelated types.
    #[tokio::test]
    async fn paper_corrections_import_entry_respects_event_type_filter() -> Result<(), AppError> {
        use crate::{CsbAction, CsbStore, StreamId, test_utils::sample_political_group};

        let csb_store = CsbStore::new_for_test();
        csb_store
            .update(CsbAction::Import {
                hash: [1; 32],
                source_stream_id: StreamId::new(),
                snapshot: Box::new(crate::PgStoreData::default()),
            })
            .await?;
        let store = csb_store.paper_corrections();
        sample_political_group().update(&store).await?;

        let filtered = |event_type: &str| {
            Query(AuditLogFilter {
                event_type: event_type.to_string(),
                search: String::new(),
            })
        };

        // Filtering by "import" keeps the import, drops the correction.
        let response = audit_log(
            AuditLogPath {},
            Context::new_test_without_db(),
            store.clone(),
            Pagination::default(),
            filtered("import"),
        )
        .await
        .unwrap()
        .into_response();
        let body = response_body_string(response).await;
        assert!(body.contains("<td class=\"truncate\">Imported political group</td>"));
        assert!(!body.contains("<td class=\"truncate\">Updated political group</td>"));

        // Filtering by an unrelated type drops the import.
        let response = audit_log(
            AuditLogPath {},
            Context::new_test_without_db(),
            store,
            Pagination::default(),
            filtered("political_group"),
        )
        .await
        .unwrap()
        .into_response();
        let body = response_body_string(response).await;
        assert!(!body.contains("<td class=\"truncate\">Imported political group</td>"));
        assert!(body.contains("<td class=\"truncate\">Updated political group</td>"));

        Ok(())
    }

    #[tokio::test]
    async fn searches_by_details() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let person = sample_person(PersonId::new());
        let name = person.name.display();
        person.create(&store).await?;
        let pg = sample_political_group();
        pg.update(&store).await?;

        let response = audit_log(
            AuditLogPath {},
            Context::new_test_without_db(),
            store,
            Pagination::default(),
            Query(AuditLogFilter {
                event_type: String::new(),
                search: name.clone(),
            }),
        )
        .await
        .unwrap()
        .into_response();

        let body = response_body_string(response).await;
        assert!(body.contains("<td class=\"truncate\">Created person</td>"));
        assert!(!body.contains("<td class=\"truncate\">Updated political group</td>"));

        Ok(())
    }

    #[tokio::test]
    async fn an_invalid_filter_shows_an_error_and_no_entries() -> Result<(), AppError> {
        for filter in [
            AuditLogFilter {
                event_type: String::new(),
                search: "a".repeat(201),
            },
            AuditLogFilter {
                event_type: "not_an_event_type".to_string(),
                search: String::new(),
            },
        ] {
            let store = PgStore::new_for_test();
            sample_political_group().update(&store).await?;

            let response = audit_log(
                AuditLogPath {},
                Context::new_test_without_db(),
                store,
                Pagination::default(),
                Query(filter),
            )
            .await
            .unwrap()
            .into_response();

            assert_eq!(response.status(), StatusCode::OK);
            let body = response_body_string(response).await;
            assert!(body.contains(r#"<span class="error">"#));
            assert!(!body.contains("<td>Updated political group</td>"));
        }

        Ok(())
    }
}
