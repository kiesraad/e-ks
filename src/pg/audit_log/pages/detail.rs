use crate::{
    Query, core::ModelLocale, models::documents::DocumentData, structs::problems::AllProblems,
    utils::format_hash,
};
use askama::Template;
use axum::response::IntoResponse;
use axum_extra::routing::TypedPath;

use crate::{
    AppError, Context, EventHashPrefix, HtmlTemplate, Overlay, PgEvent, PgStore, PgStoreData,
    QueryParamState,
    audit_log::{
        AuditLogDetail, AuditLogPath, PgLinks,
        paths::{AuditLogDetailPath, AuditLogDownloadDocumentsPath},
    },
    filters,
    store::{StoreData, StoreEvent},
};

#[derive(Template)]
#[template(path = "pg/audit_log/pages/detail.html")]
struct AuditLogDetailTemplate {
    detail: AuditLogDetail,
    download_path_nl: String,
    download_path_fry: String,
    is_downloadable_state: bool,
    frisian_export_allowed: bool,
    overlay: Overlay,
    hash: String,
}

pub async fn audit_log_detail(
    path @ AuditLogDetailPath { event_id }: AuditLogDetailPath,
    context: Context,
    store: PgStore,
    Query(query): Query<QueryParamState>,
) -> Result<impl IntoResponse, AppError> {
    let locale = context.session.locale;

    let data = store.snapshot();
    let target = data
        .events()
        .iter()
        .find(|e| e.event_id == event_id)
        .ok_or(AppError::GenericNotFound)?;

    // The stream as it stood before the event: what its changes are read against.
    let mut replayed = replay_until(&store, data.events(), event_id - 1);
    let redirect_to = if let Some(url) = query.redirect_url() {
        path.with_query_params(QueryParamState::redirect_to(url.to_owned()))
            .to_string()
    } else {
        path.to_string()
    };
    let links = PgLinks {
        stream_id: store.stream_id,
        data: &data,
        redirect_to: &redirect_to,
    };
    let detail = AuditLogDetail::from_event(&replayed, target, locale, &links);

    // Applying the event gives the state after it, which decides whether the
    // documents could be downloaded at that point.
    let hash = target.hash;
    replayed.apply(target.clone());
    let is_downloadable_state =
        AllProblems::find_all(&replayed, store.election)?.models_downloadable();

    let event_hash = EventHashPrefix::of(&hash);

    Ok(HtmlTemplate(
        AuditLogDetailTemplate {
            detail,
            download_path_nl: AuditLogDownloadDocumentsPath {
                event_id,
                event_hash,
                locale: ModelLocale::Nl,
            }
            .to_string(),
            download_path_fry: AuditLogDownloadDocumentsPath {
                event_id,
                event_hash,
                locale: ModelLocale::Fry,
            }
            .to_string(),
            is_downloadable_state,
            frisian_export_allowed: context.election.frisian_export_allowed(),
            overlay: Overlay::new_edit(&query),
            hash: format_hash(&hash, true),
        },
        context,
    ))
}

pub async fn audit_log_gen_documents(
    path @ AuditLogDownloadDocumentsPath {
        event_id,
        event_hash,
        locale,
    }: AuditLogDownloadDocumentsPath,
    context: Context,
    store: PgStore,
) -> Result<impl IntoResponse, AppError> {
    // Downloading documents is not part of paper corrections.
    if store.paper_corrections_stream_id().is_some() {
        return Err(AppError::Unauthorised);
    }

    // the link must come from this stream, not from an off-site page
    if !store.event_hash_matches(event_id, event_hash) {
        return Err(AppError::GenericNotFound);
    }

    let data = replay_until(&store, store.snapshot().events(), event_id);

    if !AllProblems::find_all(&data, store.election)?.models_downloadable() {
        return Err(AppError::IncompleteData(
            "Documents cannot be downloaded for this version",
        ));
    }
    store.check_download_limit()?;

    let (bundles, filename) = DocumentData::from_store_and_context(&data, &context, locale)?;

    DocumentData::serve_download(bundles, filename, path.to_string(), &store, &data).await
}

/// The projection as it was right after `event_id`, so document state can be
/// inspected as it was back then. In paper-corrections mode the replay starts
/// from the imported snapshot the corrections were applied on top of.
fn replay_until(store: &PgStore, events: &[StoreEvent<PgEvent>], event_id: usize) -> PgStoreData {
    let base = store
        .imported_snapshot()
        .map(std::sync::Arc::unwrap_or_clone)
        .unwrap_or_default();
    PgStoreData::replay_onto(base, events, event_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AppError, Context, PgStore,
        structs::persons::PersonId,
        test_utils::{response_body_string, sample_person},
    };
    use axum::{http::StatusCode, response::IntoResponse};

    /// The path the audit-log detail page renders for `event_id`.
    fn audit_download_path(
        store: &PgStore,
        event_id: usize,
        locale: ModelLocale,
    ) -> AuditLogDownloadDocumentsPath {
        let hash = store
            .snapshot()
            .events()
            .iter()
            .find(|e| e.event_id == event_id)
            .expect("event in stream")
            .hash;
        AuditLogDownloadDocumentsPath {
            event_id,
            event_hash: EventHashPrefix::of(&hash),
            locale,
        }
    }

    #[tokio::test]
    async fn renders_detail_for_create_event() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let person = sample_person(PersonId::new());
        person.create(&store).await?;
        let person_id = person.id;
        let person_name = person.name.display();

        let response = audit_log_detail(
            AuditLogDetailPath { event_id: 1 },
            Context::new_test_without_db(),
            store,
            Query(QueryParamState::default()),
        )
        .await
        .unwrap()
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_body_string(response).await;
        assert!(body.contains("Created person"));
        assert!(body.contains(&format!(
            "{person_name} <a href=\"/persons/{person_id}/update?&#38;redirect_to=%2Faudit-log%2F1\">(see subject page)</a>"
        )));
        assert!(body.contains("diff-table"));
        // Additions are marked with text as well as a glyph, and inserted values
        // are marked up as insertions.
        assert!(body.contains(r#"<span class="visually-hidden">Added</span>"#));
        assert!(body.contains("<ins>"));
        // The address fields sit under their own heading.
        assert!(body.contains(r#"<th scope="colgroup" colspan="4">Correspondence address</th>"#));

        Ok(())
    }

    /// An update shows the field's old and new value; a field that was
    /// cleared shows a placeholder instead of an empty cell.
    #[tokio::test]
    async fn renders_changed_and_cleared_fields() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let person = sample_person(PersonId::new());
        person.create(&store).await?;
        let mut address = person.address.clone();
        address.locality = Some("Nieuwegein".parse().expect("locality"));
        address.house_number_addition = None;
        person.update_address(&store, address).await?;

        let response = audit_log_detail(
            AuditLogDetailPath { event_id: 2 },
            Context::new_test_without_db(),
            store,
            Query(QueryParamState::default()),
        )
        .await
        .unwrap()
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_body_string(response).await;
        assert!(body.contains(r#"<th scope="row">Locality</th>"#), "{body}");
        assert!(body.contains("Juinen") && body.contains("Nieuwegein"));
        assert!(body.contains(r#"<span class="visually-hidden">Removed</span>"#));
        assert!(body.contains(r#"<em class="empty-value">(empty)</em>"#));
        assert!(body.contains("<del>"));

        Ok(())
    }

    #[tokio::test]
    async fn close_link_returns_to_redirect_target() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        sample_person(PersonId::new()).create(&store).await?;

        let response = audit_log_detail(
            AuditLogDetailPath { event_id: 1 },
            Context::new_test_without_db(),
            store.clone(),
            Query(QueryParamState::redirect_to(
                "/audit-log?page=2&per_page=20&event_type=person".to_string(),
            )),
        )
        .await
        .unwrap()
        .into_response();

        let body = response_body_string(response).await;
        // `&` is HTML-escaped in the rendered attribute.
        assert_eq!(
            close_href(&body),
            "/audit-log?page=2&#38;per_page=20&#38;event_type=person"
        );

        // Without a redirect target, closing falls back to the bare audit log.
        let response = audit_log_detail(
            AuditLogDetailPath { event_id: 1 },
            Context::new_test_without_db(),
            store,
            Query(QueryParamState::default()),
        )
        .await
        .unwrap()
        .into_response();

        let body = response_body_string(response).await;
        assert_eq!(close_href(&body), "/audit-log");

        Ok(())
    }

    /// The `href` of the overlay's close link.
    fn close_href(body: &str) -> &str {
        let before = &body[..body.find("class=\"close-overlay\"").expect("close link")];
        let start = before.rfind("href=\"").expect("close link href") + "href=\"".len();
        let len = before[start..].find('"').expect("closing quote");
        &before[start..start + len]
    }

    #[tokio::test]
    async fn renders_entity_ref_link_and_description_for_id_diff() -> Result<(), AppError> {
        use crate::test_utils::{sample_candidate_list, sample_person_with_last_name};

        let store = PgStore::new_for_test();

        let person = sample_person_with_last_name(PersonId::new(), "Janssen");
        let person_id = person.id;
        let person_name = person.name.display();
        person.create(&store).await?;

        let list_id = crate::structs::candidate_lists::CandidateListId::new();
        let list = sample_candidate_list(list_id);
        list.create(&store).await?;

        let mut list = store.snapshot().get_candidate_list(list_id)?.clone();
        list.append_candidate(&store, person_id).await?;

        let target_event_id = store.snapshot().events().last().unwrap().event_id;
        let list_url = "/audit-log?page=2&per_page=20&event_type=candidate_list";

        let response = audit_log_detail(
            AuditLogDetailPath {
                event_id: target_event_id,
            },
            Context::new_test_without_db(),
            store,
            Query(QueryParamState::redirect_to(list_url.to_owned())),
        )
        .await
        .unwrap()
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_body_string(response).await;
        let full_id = person_id.to_string();
        assert!(
            body.contains(&format!("<abbr title=\"{full_id}\">")),
            "expected abbreviated link with full id in title; body: {body}"
        );
        let event_url = format!(
            "/audit-log/{target_event_id}?&redirect_to={}",
            urlencoding::encode(list_url)
        );
        assert!(
            body.contains(&format!(
                "href=\"/persons/{full_id}/update?&#38;redirect_to={}\"",
                urlencoding::encode(&event_url)
            )),
            "expected the person overlay to return to this event and preserve the list URL"
        );
        assert!(
            body.contains(&person_name),
            "expected person appellation to appear next to the abbreviated id"
        );

        Ok(())
    }

    /// Build a paper-corrections store carrying one CSB correction.
    async fn paper_corrections_store() -> Result<PgStore, AppError> {
        let store = crate::test_utils::paper_corrections_store().await?;
        sample_person(PersonId::new()).create(&store).await?;
        Ok(store)
    }

    #[tokio::test]
    async fn paper_corrections_mode_hides_document_download() -> Result<(), AppError> {
        // Normal mode renders the download button.
        let store = PgStore::new_for_test();
        sample_person(PersonId::new()).create(&store).await?;
        let response = audit_log_detail(
            AuditLogDetailPath { event_id: 1 },
            Context::new_test_from_store(&store),
            store,
            Query(QueryParamState::default()),
        )
        .await
        .unwrap()
        .into_response();
        let body = response_body_string(response).await;
        assert!(body.contains("icon-download"));

        // Paper-corrections mode hides it.
        let store = paper_corrections_store().await?;
        let event_id = store.snapshot().events().last().unwrap().event_id;
        let response = audit_log_detail(
            AuditLogDetailPath { event_id },
            Context::new_test_from_store(&store),
            store,
            Query(QueryParamState::default()),
        )
        .await
        .unwrap()
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_body_string(response).await;
        assert!(!body.contains("icon-download"));

        Ok(())
    }

    /// The link names one event, so the hash must be that event's: a hash
    /// lifted from a neighbouring event does not open the download, and
    /// neither does a foreign or placeholder one.
    #[tokio::test]
    async fn audit_log_gen_documents_refuses_a_hash_that_is_not_the_events_own()
    -> Result<(), AppError> {
        use crate::test_utils::setup_documents_test_state;

        let (store, _, context) =
            setup_documents_test_state(1, 1, true, true, crate::ElectionConfig::EK27).await?;
        crate::test_utils::sample_political_group()
            .create(&store)
            .await?;
        let event_id = store.current_event_id();

        for event_hash in [
            audit_download_path(&store, event_id - 1, ModelLocale::Nl).event_hash,
            EventHashPrefix::of(&[0xEE; 32]),
            EventHashPrefix::of(&crate::store::GENESIS_HASH),
        ] {
            let result = audit_log_gen_documents(
                AuditLogDownloadDocumentsPath {
                    event_id,
                    event_hash,
                    locale: ModelLocale::Nl,
                },
                context.clone(),
                store.clone(),
            )
            .await;

            assert!(matches!(result, Err(AppError::GenericNotFound)));
        }

        assert!(
            !store
                .snapshot()
                .events()
                .iter()
                .any(|e| matches!(e.payload, PgEvent::DownloadFile { .. })),
            "a refused download is not recorded"
        );

        Ok(())
    }

    #[tokio::test]
    async fn paper_corrections_mode_rejects_document_download() -> Result<(), AppError> {
        let store = paper_corrections_store().await?;
        let event_id = store.snapshot().events().last().unwrap().event_id;

        let result = audit_log_gen_documents(
            audit_download_path(&store, event_id, ModelLocale::Nl),
            Context::new_test_from_store(&store),
            store,
        )
        .await;

        assert!(matches!(result, Err(AppError::Unauthorised)));

        Ok(())
    }

    /// A correction to an imported entity diffs against the imported
    /// snapshot: the old values are the imported paper values, not blanks.
    #[tokio::test]
    async fn paper_corrections_detail_diffs_against_the_imported_snapshot() -> Result<(), AppError>
    {
        use crate::{CsbAction, CsbStore, PgEvent, StreamId};

        // Source stream with an imported person.
        let source = PgStore::new_for_test();
        let person = sample_person(PersonId::new());
        let person_id = person.id;
        person.create(&source).await?;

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

        // Correct the imported person's first name.
        let store = csb_store.paper_corrections();
        let mut corrected = store.snapshot().get_person(person_id)?.clone();
        corrected.name.first_name = Some("Gecorrigeerd".parse().unwrap());
        store
            .update(PgEvent::UpdatePerson(Box::new(corrected)))
            .await?;

        let event_id = store.snapshot().events().last().unwrap().event_id;
        let response = audit_log_detail(
            AuditLogDetailPath { event_id },
            Context::new_test_from_store(&store),
            store,
            Query(QueryParamState::default()),
        )
        .await
        .unwrap()
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_body_string(response).await;
        assert!(body.contains("diff-table"));
        // Old value from the imported snapshot, new value from the correction.
        assert!(body.contains("Henk"));
        assert!(body.contains("Gecorrigeerd"));

        Ok(())
    }

    #[tokio::test]
    async fn returns_not_found_for_unknown_event() -> Result<(), AppError> {
        let store = PgStore::new_for_test();

        let result = audit_log_detail(
            AuditLogDetailPath { event_id: 999 },
            Context::new_test_without_db(),
            store,
            Query(QueryParamState::default()),
        )
        .await;

        assert!(result.is_err());

        Ok(())
    }

    /// Number of consent declarations (h9) in a zip documents response.
    async fn h9_entry_count(response: axum::response::Response) -> usize {
        crate::test_utils::zip_entry_names(response)
            .await
            .iter()
            .filter(|filename| filename.starts_with("Model_H9_Instemmingsverklaringen/"))
            .count()
    }

    #[tokio::test]
    async fn audit_log_gen_documents_returns_zip_response() -> Result<(), AppError> {
        use axum::{http::StatusCode, response::IntoResponse};

        use crate::test_utils::{self, assert_zip_response_headers, setup_documents_test_state};

        let (store, _, context) =
            setup_documents_test_state(1, 5, true, true, crate::ElectionConfig::EK27).await?;
        // the setup does not include political group as an event but directly injects it in the data
        // hence we insert it as an event here
        test_utils::sample_political_group().create(&store).await?;

        // create two remove candidate events
        let mut lists: Vec<_> = store
            .snapshot()
            .get_candidate_lists()
            .into_iter()
            .cloned()
            .collect();
        let (c1, c2) = (lists[0].candidates[0], lists[0].candidates[1]);
        lists[0].remove_candidate(&store, c1).await?;
        lists[0].remove_candidate(&store, c2).await?;

        let current_event_id = store.current_event_id();

        let response_4_candidates = audit_log_gen_documents(
            audit_download_path(&store, current_event_id - 1, ModelLocale::Nl),
            context.clone(),
            store.clone(),
        )
        .await?
        .into_response();

        let response_5_candidates = audit_log_gen_documents(
            audit_download_path(&store, current_event_id - 2, ModelLocale::Nl),
            context,
            store.clone(),
        )
        .await?
        .into_response();

        assert_eq!(response_4_candidates.status(), StatusCode::OK);
        assert_zip_response_headers(response_4_candidates.headers());

        // check if two download events are present
        let download_event_count = store
            .snapshot()
            .events()
            .iter()
            .filter(|e| matches!(e.payload, PgEvent::DownloadFile { .. }))
            .count();
        assert_eq!(2, download_event_count);

        assert_eq!(4, h9_entry_count(response_4_candidates).await);
        assert_eq!(5, h9_entry_count(response_5_candidates).await);

        Ok(())
    }
}
