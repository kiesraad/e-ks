use axum::response::{IntoResponse, Redirect, Response};
use axum_extra::routing::TypedPath;
use uuid::Uuid;

use crate::{
    AppError, CsbContext, CsbStore, CsbStoreData, Form, HtmlTemplate, Locale, Overlay, Query,
    QueryParamState, StreamId,
    csb::examination::{
        CsbPoliticalGroupPath, OmissionForm,
        extractors::CsbPoliticalGroup,
        pages::{
            CsbAddOmissionPath, CsbDeleteOmissionPath, CsbOmissionOverviewPath, OmissionListQuery,
        },
    },
    form::{FieldErrors, FormData, ValidationError},
    projection::WithCorrections,
    structs::{
        candidate_lists::CandidateListId,
        csb::{OmissionCategory, OmissionType},
        list_designation::ListDesignationKind,
        persons::PersonId,
    },
    trans,
};

mod urls;
mod views;

use urls::{overview_url_for, return_path};
use views::{CsbAddOmissionTemplate, CsbOmissionOverviewTemplate, omission_views, preset_views};

/// The entity an omission dialog operates on, together with the list context
/// carried through its URLs and presets. Bundled so the handlers and the
/// URL/preset helpers pass one value around instead of repeating the same set
/// of fields in every signature.
#[derive(Clone, Copy)]
pub(super) struct OmissionTarget {
    pub(super) stream_id: StreamId,
    pub(super) omission_type: OmissionType,
    pub(super) reference: Uuid,
    pub(super) list: Option<CandidateListId>,
}

impl OmissionTarget {
    fn from_add_path(path: CsbAddOmissionPath, query: OmissionListQuery) -> Self {
        Self {
            stream_id: path.stream_id,
            omission_type: path.omission_type,
            reference: path.reference,
            list: query.list,
        }
    }

    /// An omission needs something to be about: the projection drops the rest.
    fn ensure_can_add(&self, data: &CsbStoreData) -> Result<(), AppError> {
        let is_blank = data
            .pg(WithCorrections::All)
            .get_political_group()
            .is_blank();
        if self.omission_type == OmissionType::Appellation && is_blank {
            return Err(AppError::GenericNotFound);
        }
        let corrected = data.pg(WithCorrections::All);
        match self.omission_type {
            OmissionType::Candidate => {
                let person = corrected.get_person(PersonId::from(self.reference))?.id;
                let listed = corrected
                    .get_candidate_lists()
                    .iter()
                    .any(|list| list.candidates.contains(&person));
                if !listed {
                    return Err(AppError::GenericNotFound);
                }
            }
            OmissionType::CandidateList => {
                corrected.get_candidate_list(CandidateListId::from(self.reference))?;
            }
            OmissionType::Appellation | OmissionType::DeclarationsOfSupport => {}
        }
        Ok(())
    }

    /// The candidate this dialog was opened for, if it is a candidate omission.
    fn candidate(&self) -> Option<PersonId> {
        (self.omission_type == OmissionType::Candidate).then(|| PersonId::from(self.reference))
    }

    /// The candidate lists the submitted omission applies to. At least one list
    /// must be selected, and for a candidate omission only lists on which the
    /// candidate has the same position as on the list the dialog was opened for.
    fn selected_candidate_lists(
        &self,
        data: &CsbStoreData,
        form: &OmissionForm,
    ) -> Result<Vec<CandidateListId>, FieldErrors> {
        let options = views::candidate_list_options(data, self.candidate(), self.list);
        let applicable_lists: Vec<CandidateListId> = options
            .iter()
            .filter(|o| o.applicable)
            .map(|o| o.id)
            .collect();
        // Auto-fill only when the dialog hides the checkboxes (a single option)
        let lists = selected_or_only_available(
            self.omission_type.needs_candidate_lists(),
            &form.candidate_lists,
            || options.iter().map(|o| o.id).collect(),
            "candidate_lists",
        )?;

        if !lists.iter().all(|id| applicable_lists.contains(id)) {
            return Err(vec![(
                "candidate_lists".to_string(),
                ValidationError::InvalidValue,
            )]);
        }
        Ok(lists)
    }

    fn from_overview_path(path: CsbOmissionOverviewPath, query: OmissionListQuery) -> Self {
        Self {
            stream_id: path.stream_id,
            omission_type: path.omission_type,
            reference: path.reference,
            list: query.list,
        }
    }

    /// Render the add-omission form tab. Shared by the initial GET and the
    /// re-render after an invalid submit; only the form data differs.
    fn render_add_form(
        &self,
        form: FormData<OmissionForm>,
        query: &QueryParamState,
        context: CsbContext,
        store: &CsbStore,
    ) -> Result<Response, AppError> {
        let snapshot = store.snapshot();
        let data: &CsbStoreData = &snapshot;
        let available_districts = self
            .omission_type
            .needs_districts()
            .then(|| views::available_electoral_districts(data))
            .filter(|options| options.len() > 1)
            .unwrap_or_default();
        let available_candidate_lists = self
            .omission_type
            .needs_candidate_lists()
            .then(|| views::candidate_list_options(data, self.candidate(), self.list))
            .filter(|options| options.len() > 1)
            .unwrap_or_default();

        let political_group = CsbPoliticalGroup::new(store, data);
        Ok(HtmlTemplate(
            CsbAddOmissionTemplate {
                form,
                overlay: Overlay::new_create(query),
                close_action: return_path(self, &political_group),
                presets: preset_views(self, data),
                omission_target: self.to_owned(),
                available_districts,
                available_candidate_lists,
                title_suffix: self.generate_title_suffix(data, context.session.locale)?,
            },
            context,
        )
        .into_response())
    }

    fn generate_title_suffix(
        &self,
        data: &CsbStoreData,
        locale: Locale,
    ) -> Result<String, AppError> {
        let appellation = data.pg(WithCorrections::All).get_appellation();
        let first_part = match self.omission_type {
            OmissionType::Appellation => {
                match data
                    .pg(WithCorrections::All)
                    .get_political_group()
                    .list_designation_kind()
                {
                    Some(ListDesignationKind::Standalone) | None => {
                        trans!("political_group.appellation", locale)
                    }
                    Some(ListDesignationKind::Combined) => {
                        trans!("political_group.appellation_combined", locale)
                    }
                    Some(ListDesignationKind::Blank) => {
                        trans!("political_group.appellation_any", locale)
                    }
                }
            }
            OmissionType::CandidateList => trans!("candidate_list.title_single", locale),
            OmissionType::DeclarationsOfSupport => {
                trans!("csb.declarations_of_support.title", locale)
            }
            OmissionType::Candidate => data
                .pg(WithCorrections::All)
                .get_person(PersonId::from(self.reference))?
                .name
                .display(),
        };
        Ok(format!("{} ({})", first_part, appellation))
    }
}

/// Render the "add omission" overlay dialog.
pub async fn add_omission(
    path: CsbAddOmissionPath,
    context: CsbContext,
    store: CsbStore,
    Query(query): Query<QueryParamState>,
    Query(list_query): Query<OmissionListQuery>,
) -> Result<Response, AppError> {
    let target = OmissionTarget::from_add_path(path, list_query);
    target.ensure_can_add(&store.snapshot())?;
    let form = if target.omission_type == OmissionType::CandidateList {
        // Pre-fill the candidate list from the path
        FormData::new_with_data(OmissionForm {
            candidate_lists: vec![CandidateListId::from(target.reference)],
            ..Default::default()
        })
    } else if target.omission_type == OmissionType::Candidate {
        // Pre-fill the list the dialog was opened from
        let candidate_lists = target.list.map(|id| vec![id]).unwrap_or_default();
        FormData::new_with_data(OmissionForm {
            candidate_lists,
            ..Default::default()
        })
    } else {
        FormData::new()
    };
    target.render_add_form(form, &query, context, &store)
}

/// Render the omissions overview page for an entity: the list of omissions
/// already added, shown in the same dialog as the add-omission form but on its
/// own tab (and its own route).
pub async fn overview(
    path: CsbOmissionOverviewPath,
    context: CsbContext,
    store: CsbStore,
    Query(query): Query<QueryParamState>,
    Query(list_query): Query<OmissionListQuery>,
) -> Result<Response, AppError> {
    let data = store.snapshot();
    let omission_target = OmissionTarget::from_overview_path(path, list_query);
    let political_group = CsbPoliticalGroup::new(&store, &data);

    Ok(HtmlTemplate(
        CsbOmissionOverviewTemplate {
            overlay: Overlay::new_edit(&query),
            close_action: return_path(&omission_target, &political_group),
            omissions: omission_views(&omission_target, &data, context.election)?,
            title_suffix: omission_target.generate_title_suffix(&data, context.session.locale)?,
            omission_target,
        },
        context,
    )
    .into_response())
}

/// Returns the selected values if non-empty, auto-fills if exactly one option
/// is available, or returns a validation error to re-render with.
fn selected_or_only_available<T: Clone>(
    active: bool,
    selected: &[T],
    available: impl FnOnce() -> Vec<T>,
    error_label: &str,
) -> Result<Vec<T>, FieldErrors> {
    if !active {
        return Ok(Vec::new());
    }
    if !selected.is_empty() {
        return Ok(selected.to_vec());
    }

    let available = available();
    if available.len() == 1 {
        Ok(available)
    } else {
        Err(vec![(
            error_label.to_string(),
            ValidationError::ChooseAtLeastOneOption,
        )])
    }
}

/// Handle the submitted "add omission" form: validate, attach the category
/// derived from the path parameters, persist, and redirect back.
pub async fn add_omission_submit(
    path: CsbAddOmissionPath,
    context: CsbContext,
    store: CsbStore,
    Query(query): Query<QueryParamState>,
    Query(list_query): Query<OmissionListQuery>,
    Form(form): Form<OmissionForm>,
) -> Result<Response, AppError> {
    let target = OmissionTarget::from_add_path(path, list_query);
    target.ensure_can_add(&store.snapshot())?;

    // For candidate list and declarations-of-support omissions at least one district must be selected
    let available_districts = views::available_electoral_districts(&store.snapshot());
    let districts = match selected_or_only_available(
        target.omission_type.needs_districts(),
        &form.electoral_districts,
        || available_districts.clone(),
        "electoral_districts",
    )
    .and_then(|districts| {
        if districts.iter().all(|d| available_districts.contains(d)) {
            Ok(districts)
        } else {
            Err(vec![(
                "electoral_districts".to_string(),
                ValidationError::InvalidValue,
            )])
        }
    }) {
        Ok(districts) => districts,
        Err(errors) => {
            let form = FormData::new_with_errors(form, errors);
            return target.render_add_form(form, &query, context, &store);
        }
    };

    let candidate_lists = match target.selected_candidate_lists(&store.snapshot(), &form) {
        Ok(candidate_lists) => candidate_lists,
        Err(errors) => {
            let form = FormData::new_with_errors(form, errors);
            return target.render_add_form(form, &query, context, &store);
        }
    };

    match form.validate_create() {
        Err(form_data) => target.render_add_form(form_data, &query, context, &store),
        Ok(mut omission) => {
            omission.category = if target.omission_type == OmissionType::DeclarationsOfSupport {
                OmissionCategory::DeclarationsOfSupport(districts)
            } else {
                OmissionCategory::from_type_and_reference(
                    target.omission_type,
                    target.reference,
                    candidate_lists,
                )
            };
            omission.create(&store).await?;

            let political_group = CsbPoliticalGroup::new_from_csb_store(&store);
            Ok(query.redirect_or(return_path(&target, &political_group)))
        }
    }
}

/// Remove a single omission and return to the overview it was listed on,
/// keeping the dialog's `redirect_to` (where the close button returns to) and
/// the overlay marker across the redirect.
pub async fn delete_omission(
    path: CsbDeleteOmissionPath,
    store: CsbStore,
    Query(query): Query<QueryParamState>,
    Query(list_query): Query<OmissionListQuery>,
) -> Result<Response, AppError> {
    let data = store.snapshot();
    let CsbDeleteOmissionPath {
        stream_id,
        omission_id,
    } = path;
    let omission = data.get_omission(omission_id)?;
    let overview = overview_url_for(&omission.category, stream_id, list_query.list);
    omission.delete(&store).await?;
    Ok(Redirect::to(
        &overview
            .map(|url| {
                url.with_query_params(QueryParamState::overlay(
                    query.redirect_url().map(str::to_owned),
                    query.is_initial(),
                ))
                .to_string()
            })
            .unwrap_or(CsbPoliticalGroupPath { stream_id }.to_string()),
    )
    .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::structs::list_designation::ListDesignation;
    use std::collections::BTreeSet;

    use axum::http::StatusCode;

    use crate::{
        ElectoralDistrict,
        structs::{
            candidate_lists::CandidateListId,
            csb::{Omission, OmissionId},
            persons::PersonId,
            political_groups::PoliticalGroup,
        },
        test_utils::{
            contains_word, response_body_string, sample_candidate_list, sample_political_group,
        },
    };

    fn sample_form() -> OmissionForm {
        OmissionForm {
            title: "Waarborgsom ontbreekt".to_string(),
            description: "De waarborgsom ontbreekt.".to_string(),
            help_text: "Please pay the deposit.".to_string(),
            recoverable: true,
            electoral_districts: Vec::new(),
            candidate_lists: Vec::new(),
        }
    }

    /// Collapse whitespace so assertions can match attributes the template
    /// renders on separate lines.
    fn normalized(body: &str) -> String {
        body.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// The rendered district checkbox up to its value attribute, so a test can
    /// append what should follow (e.g. ` disabled`).
    fn district_checkbox(district: ElectoralDistrict) -> String {
        format!(
            r#"id="omission_district_{}" value="{}""#,
            district.code(),
            district.serde_name()
        )
    }

    /// Invoke the add-omission dialog for the store's stream and unwrap the
    /// rendered response.
    async fn render_add_omission(
        store: CsbStore,
        omission_type: OmissionType,
        reference: impl Into<Uuid>,
        list: Option<CandidateListId>,
    ) -> Response {
        add_omission(
            CsbAddOmissionPath {
                stream_id: store.stream_id,
                omission_type,
                reference: reference.into(),
            },
            CsbContext::new_test(),
            store,
            Query(QueryParamState::default()),
            Query(OmissionListQuery { list }),
        )
        .await
        .unwrap()
        .into_response()
    }

    /// Submit the add-omission form for the store's stream and unwrap the
    /// response.
    async fn submit_add_omission(
        store: CsbStore,
        omission_type: OmissionType,
        reference: impl Into<Uuid>,
        list: Option<CandidateListId>,
        form: OmissionForm,
    ) -> Response {
        add_omission_submit(
            CsbAddOmissionPath {
                stream_id: store.stream_id,
                omission_type,
                reference: reference.into(),
            },
            CsbContext::new_test(),
            store,
            Query(QueryParamState::default()),
            Query(OmissionListQuery { list }),
            Form(form),
        )
        .await
        .unwrap()
        .into_response()
    }

    /// Render the omissions overview tab for the store's stream.
    async fn render_overview(
        store: CsbStore,
        omission_type: OmissionType,
        reference: impl Into<Uuid>,
    ) -> Response {
        overview(
            CsbOmissionOverviewPath {
                stream_id: store.stream_id,
                omission_type,
                reference: reference.into(),
            },
            CsbContext::new_test(),
            store,
            Query(QueryParamState::default()),
            Query(OmissionListQuery::default()),
        )
        .await
        .unwrap()
        .into_response()
    }

    /// Delete an omission on the store's stream and unwrap the redirect.
    async fn submit_delete_omission(
        store: CsbStore,
        omission_id: OmissionId,
        query: QueryParamState,
        list: Option<CandidateListId>,
    ) -> Response {
        delete_omission(
            CsbDeleteOmissionPath {
                stream_id: store.stream_id,
                omission_id,
            },
            store,
            Query(query),
            Query(OmissionListQuery { list }),
        )
        .await
        .unwrap()
        .into_response()
    }

    /// The Location header a redirect points at.
    fn location(response: &Response) -> &str {
        response
            .headers()
            .get("Location")
            .unwrap()
            .to_str()
            .unwrap()
    }

    #[tokio::test]
    async fn add_appellation_omission_is_not_found_for_a_blank_list() {
        let store = CsbStore::new_for_test();
        store.set_political_group(PoliticalGroup {
            list_designation: Some(ListDesignation::Blank),
            ..sample_political_group()
        });
        let stream_id = store.stream_id;
        let path = || CsbAddOmissionPath {
            stream_id,
            omission_type: OmissionType::Appellation,
            reference: stream_id.into(),
        };

        let result = add_omission(
            path(),
            CsbContext::new_test(),
            store.clone(),
            Query(QueryParamState::default()),
            Query(OmissionListQuery::default()),
        )
        .await;
        assert!(matches!(result, Err(AppError::GenericNotFound)));

        let result = add_omission_submit(
            path(),
            CsbContext::new_test(),
            store.clone(),
            Query(QueryParamState::default()),
            Query(OmissionListQuery::default()),
            Form(sample_form()),
        )
        .await;
        assert!(matches!(result, Err(AppError::GenericNotFound)));
        assert_eq!(store.snapshot().get_omission_count(), 0);
    }

    #[tokio::test]
    async fn add_omission_renders_csrf_and_fields() {
        let store = CsbStore::new_for_test();
        let stream_id = store.stream_id;

        let response = render_add_omission(store, OmissionType::Appellation, stream_id, None).await;

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_body_string(response).await;
        assert_eq!(
            // One for: logout, session-expiry warning, language selection and create list
            body.matches(r#"input type="hidden" name="csrf_token""#)
                .count(),
            4,
        );
        assert!(body.contains("name=\"csrf_token\""));
        assert!(body.contains("name=\"title\""));
        assert!(body.contains("name=\"description\""));
        assert!(body.contains("name=\"help_text\""));
        // The dialog title renders with a resolved translation (the test session
        // uses the English locale).
        assert!(body.contains("Add omission"));
        // The pill shows the short preset title, while the full description and
        // help text ride along in data attributes for the client to fill in.
        assert!(body.contains("De aanduiding(en) is/zijn niet geregistreerd"));
        assert!(body.contains("data-title="));
        assert!(body.contains("data-description="));
        assert!(body.contains("data-help-text="));
        assert!(body.contains("data-omission-help-text"));
        // The recoverable flag rides along on the presets and is editable through
        // a checkbox in the form.
        assert!(body.contains("data-recoverable="));
        assert!(body.contains("name=\"recoverable\""));
        // An irreparable preset ("onherstelbaar verzuim") is highlighted as an
        // error and carries `data-recoverable="false"`.
        assert!(body.contains("De aanduiding is niet geregistreerd"));
        assert!(body.contains("omission-preset-unrecoverable"));
        assert!(body.contains("data-recoverable=\"false\""));
        // No unresolved translation keys leaked through.
        assert!(!body.contains("[csb.omission"));
        // The dialog carries a two-step sidebar linking to both tabs, with the
        // add-omission form active by default and the overview on its own route.
        assert!(body.contains("steps-nav"));
        assert!(body.contains(&format!(
            "/csb/examination/{stream_id}/omission/appellation/{stream_id}/overview"
        )));
        assert!(body.contains(">Overview</a>"));
    }

    #[tokio::test]
    async fn add_omission_offers_and_prefills_corrected_districts() {
        let store = CsbStore::new_for_test();
        let stream_id = store.stream_id;
        let list_id = CandidateListId::new();
        let mut list = sample_candidate_list(list_id);
        list.electoral_districts =
            BTreeSet::from([ElectoralDistrict::Utrecht, ElectoralDistrict::Fryslan]);
        store.add_candidate_list(list.clone());

        // Change Utrecht to Groningen
        list.electoral_districts =
            BTreeSet::from([ElectoralDistrict::Groningen, ElectoralDistrict::Fryslan]);
        store.set_paper_corrected_candidate_list(list);

        let response =
            render_add_omission(store, OmissionType::DeclarationsOfSupport, stream_id, None).await;

        assert_eq!(response.status(), StatusCode::OK);
        let body = normalized(&response_body_string(response).await);
        // The corrected districts are selectable, the replaced district is disabled
        assert!(body.contains(&district_checkbox(ElectoralDistrict::Groningen)));
        assert!(body.contains(&district_checkbox(ElectoralDistrict::Fryslan)));
        assert!(body.contains(&format!(
            "{} disabled",
            district_checkbox(ElectoralDistrict::Utrecht)
        )));
    }

    #[tokio::test]
    async fn add_omission_offers_districts_of_paper_added_lists() {
        use crate::test_utils::sample_candidate_list;

        let store = CsbStore::new_for_test();
        let stream_id = store.stream_id;
        let list_id = CandidateListId::new();
        // The list only exists in the corrected projection (added on paper)
        store.set_paper_corrected_candidate_list(sample_candidate_list(list_id));

        let render = |store| async move {
            let response =
                render_add_omission(store, OmissionType::DeclarationsOfSupport, stream_id, None)
                    .await;
            let body = response_body_string(response).await;
            normalized(&body)
        };

        // With only one district the selector is hidden
        let body = render(store.clone()).await;
        assert!(!body.contains("omission_district_"));
        // A second list in Drenthe shows the selector
        let mut list2 = sample_candidate_list(CandidateListId::new());
        list2.electoral_districts = BTreeSet::from([crate::ElectoralDistrict::Drenthe]);
        store.set_paper_corrected_candidate_list(list2);
        let body = render(store.clone()).await;
        assert!(body.contains(&district_checkbox(ElectoralDistrict::Utrecht)));
        assert!(body.contains(&district_checkbox(ElectoralDistrict::Drenthe)));
    }

    #[tokio::test]
    async fn candidate_dialog_offers_paper_added_lists() {
        use crate::test_utils::{sample_candidate_list, sample_person};

        let store = CsbStore::new_for_test();
        let person = sample_person(PersonId::new());
        let person_id = person.id;
        store.add_person(person);
        let list_id = CandidateListId::new();
        let mut list = sample_candidate_list(list_id);
        list.candidates = vec![person_id];
        store.set_paper_corrected_candidate_list(list);

        let render = |store| async move {
            let response =
                render_add_omission(store, OmissionType::Candidate, person_id, None).await;
            response_body_string(response).await
        };

        // With only one list the selector is hidden
        let body = render(store.clone()).await;
        assert!(!body.contains(&format!("omission_candidate_list_{list_id}")));
        // A second list this candidate is also on shows the selector
        let second_list_id = CandidateListId::new();
        let mut second_list = sample_candidate_list(second_list_id);
        second_list.candidates = vec![person_id];
        store.set_paper_corrected_candidate_list(second_list);
        let body = render(store.clone()).await;
        assert!(body.contains(&format!("omission_candidate_list_{list_id}")));
        assert!(body.contains(&format!("omission_candidate_list_{second_list_id}")));
    }

    #[tokio::test]
    async fn candidate_dialog_excludes_lists_the_candidate_is_not_on() {
        use crate::test_utils::{sample_candidate_list, sample_person};

        let store = CsbStore::new_for_test();
        let person = sample_person(PersonId::new());
        let person_id = person.id;
        store.add_person(person);
        let list_id = CandidateListId::new();
        let mut list = sample_candidate_list(list_id);
        list.candidates = vec![person_id];
        store.add_candidate_list(list);
        // A second list this candidate does not appear on.
        let other_list_id = CandidateListId::new();
        store.add_candidate_list(sample_candidate_list(other_list_id));

        let response = render_add_omission(store, OmissionType::Candidate, person_id, None).await;
        let body = response_body_string(response).await;

        // Only one list actually has this candidate, so the selector stays
        // hidden (nothing to choose between) and the other list is never
        // offered as an option.
        assert!(!body.contains(&format!("omission_candidate_list_{list_id}")));
        assert!(!body.contains(&format!("omission_candidate_list_{other_list_id}")));
    }

    #[tokio::test]
    async fn candidate_dialog_resolves_placeholders_for_paper_added_candidates() {
        use crate::test_utils::{sample_candidate_list, sample_person};

        let store = CsbStore::new_for_test();

        // Both the candidate and the list only exist in the corrected
        // projection: they were added during paper corrections.
        let person = sample_person(PersonId::new());
        let person_id = person.id;
        store.set_paper_corrected_person(person);
        let list_id = CandidateListId::new();
        let mut list = sample_candidate_list(list_id);
        list.candidates = vec![person_id];
        store.set_paper_corrected_candidate_list(list);

        let response =
            render_add_omission(store, OmissionType::Candidate, person_id, Some(list_id)).await;

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_body_string(response).await;
        // The name and position placeholders resolve through the corrected
        // projection.
        assert!(body.contains("Kandidaat nr. 1, Jansen, H.A.H.A. (Henk)"));
    }

    #[tokio::test]
    async fn overview_tab_lists_added_omissions_with_details() {
        let store = CsbStore::new_for_test();
        let stream_id = store.stream_id;
        let list = CandidateListId::new();

        // Store the list so get_candidate_list_omissions can look up its districts.
        store.add_candidate_list(sample_candidate_list(list));

        // A recoverable and an irreparable omission scoped to the list.
        Omission::new(
            OmissionCategory::CandidateList(vec![list]),
            "Waarborgsom ontbreekt".parse().unwrap(),
            "De waarborgsom ontbreekt.".parse().unwrap(),
            Some("Betaal de waarborgsom.".parse().unwrap()),
        )
        .create(&store)
        .await
        .unwrap();
        let mut irreparable = Omission::new(
            OmissionCategory::CandidateList(vec![list]),
            "Aanduiding niet geregistreerd".parse().unwrap(),
            "De aanduiding is niet geregistreerd.".parse().unwrap(),
            None,
        );
        irreparable.recoverable = false;
        irreparable.create(&store).await.unwrap();

        let response = render_overview(store, OmissionType::CandidateList, list).await;

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_body_string(response).await;
        // The overview shows each omission's title, description and help text.
        assert!(body.contains("Waarborgsom ontbreekt"));
        assert!(body.contains("De waarborgsom ontbreekt."));
        assert!(body.contains("Betaal de waarborgsom."));
        // The recoverable flag is surfaced per omission.
        assert!(body.contains(">Recoverable</span>"));
        assert!(body.contains(">Not recoverable</span>"));
        assert!(body.contains("omission-item-unrecoverable"));
        // The overview drops the add-omission form (no description field, no
        // submit/save button).
        assert!(!body.contains("data-omission-description"));
        assert!(!body.contains("value=\"save\""));
        // The sidebar still links back to the add-omission form, marked as an
        // in-overlay navigation.
        assert!(body.contains("steps-nav"));
        assert!(body.contains(&format!(
            "/csb/examination/{stream_id}/omission/candidate-list/{list}?&#38;overlay=true\""
        )));
        // Each omission carries a remove button targeting its delete action.
        assert!(body.contains(&format!("/csb/examination/{stream_id}/delete-omission/")));
        assert!(contains_word(&body, "Remove"));
    }

    #[tokio::test]
    async fn delete_omission_removes_it_and_redirects_to_the_overview() {
        let store = CsbStore::new_for_test();
        let stream_id = store.stream_id;
        let list = CandidateListId::new();
        store.add_candidate_list(sample_candidate_list(list));

        let omission = Omission::new(
            OmissionCategory::CandidateList(vec![list]),
            "Waarborgsom ontbreekt".parse().unwrap(),
            "De waarborgsom ontbreekt.".parse().unwrap(),
            None,
        );
        omission.create(&store).await.unwrap();
        let omission_id = omission.id;
        assert_eq!(
            store
                .snapshot()
                .get_candidate_list_omissions(list, store.election)
                .unwrap()
                .len(),
            1
        );

        let response =
            submit_delete_omission(store.clone(), omission_id, QueryParamState::default(), None)
                .await;

        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        // The omission is gone...
        assert!(
            store
                .snapshot()
                .get_candidate_list_omissions(list, store.election)
                .unwrap()
                .is_empty()
        );
        // ...and we return to the overview it was listed on, without replaying
        // the overlay open animation
        let location = location(&response);
        assert!(location.contains(&format!(
            "/csb/examination/{stream_id}/omission/candidate-list/{list}/overview"
        )));
        assert!(location.contains("overlay=true"));
    }

    #[tokio::test]
    async fn delete_omission_returns_to_the_list_the_overview_was_opened_for() {
        let store = CsbStore::new_for_test();
        let stream_id = store.stream_id;
        let first_list = CandidateListId::new();
        let second_list = CandidateListId::new();
        store.add_candidate_list(sample_candidate_list(first_list));
        store.add_candidate_list(sample_candidate_list(second_list));

        let omission = Omission::new(
            OmissionCategory::CandidateList(vec![first_list, second_list]),
            "Waarborgsom ontbreekt".parse().unwrap(),
            "De waarborgsom ontbreekt.".parse().unwrap(),
            None,
        );
        omission.create(&store).await.unwrap();

        // The remove button on the second list's overview carries that list
        let response =
            render_overview(store.clone(), OmissionType::CandidateList, second_list).await;
        let body = response_body_string(response).await;
        assert!(body.contains(&format!(
            // Askama escapes the `&` that `with_query_params` emits.
            "/csb/examination/{stream_id}/delete-omission/{}?&#38;list={second_list}",
            omission.id
        )));

        let response = submit_delete_omission(
            store.clone(),
            omission.id,
            QueryParamState::default(),
            Some(second_list),
        )
        .await;

        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let location = location(&response);
        assert!(location.contains(&format!(
            "/csb/examination/{stream_id}/omission/candidate-list/{second_list}/overview"
        )));
    }

    #[tokio::test]
    async fn delete_omission_preserves_the_redirect_to() {
        let store = CsbStore::new_for_test();

        let omission = Omission::new(
            OmissionCategory::Appellation,
            "Deposit missing".parse().unwrap(),
            "The deposit is missing.".parse().unwrap(),
            None,
        );
        omission.create(&store).await.unwrap();
        let omission_id = omission.id;

        let response = submit_delete_omission(
            store.clone(),
            omission_id,
            QueryParamState::redirect_to("/back/here".to_string()),
            None,
        )
        .await;

        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert!(store.snapshot().get_appellation_omissions().is_empty());
        let location = location(&response);
        assert!(location.contains("redirect_to=%2Fback%2Fhere"));
        assert!(location.contains("overlay=true"));
    }

    #[tokio::test]
    async fn delete_appellation_omission_returns_to_the_appellation_overview() {
        let store = CsbStore::new_for_test();
        let stream_id = store.stream_id;

        let omission = Omission::new(
            OmissionCategory::Appellation,
            "Not registered".parse().unwrap(),
            "The appellation is not registered.".parse().unwrap(),
            None,
        );
        omission.create(&store).await.unwrap();

        let response =
            submit_delete_omission(store.clone(), omission.id, QueryParamState::default(), None)
                .await;

        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert!(store.snapshot().get_appellation_omissions().is_empty());
        assert!(location(&response).contains(&format!(
            "/csb/examination/{stream_id}/omission/appellation/{stream_id}/overview"
        )));
    }

    #[tokio::test]
    async fn overview_shows_empty_state_without_omissions() {
        let store = CsbStore::new_for_test();
        let stream_id = store.stream_id;

        let response = render_overview(store, OmissionType::Appellation, stream_id).await;

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_body_string(response).await;
        assert!(body.contains("No omissions have been added yet."));
    }

    #[tokio::test]
    async fn add_omission_for_something_deleted_is_not_found() {
        let store = CsbStore::new_for_test();
        // A person who is on no list is not a candidate.
        let unlisted = PersonId::new();
        store.add_person(crate::test_utils::sample_person(unlisted));
        store.add_candidate_list(sample_candidate_list(CandidateListId::new()));
        for (omission_type, reference) in [
            (
                OmissionType::CandidateList,
                Uuid::from(CandidateListId::new()),
            ),
            (OmissionType::Candidate, Uuid::from(PersonId::new())),
            (OmissionType::Candidate, Uuid::from(unlisted)),
        ] {
            let path = || CsbAddOmissionPath {
                stream_id: store.stream_id,
                omission_type,
                reference,
            };
            let rendered = add_omission(
                path(),
                CsbContext::new_test(),
                store.clone(),
                Query(QueryParamState::default()),
                Query(OmissionListQuery::default()),
            )
            .await;
            assert!(matches!(rendered, Err(AppError::GenericNotFound)));

            let submitted = add_omission_submit(
                path(),
                CsbContext::new_test(),
                store.clone(),
                Query(QueryParamState::default()),
                Query(OmissionListQuery::default()),
                Form(sample_form()),
            )
            .await;
            assert!(matches!(submitted, Err(AppError::GenericNotFound)));
        }
        assert_eq!(store.snapshot().get_omission_count(), 0);
    }

    #[tokio::test]
    async fn add_declarations_of_support_omission_rejects_a_district_without_a_list() {
        let store = CsbStore::new_for_test();
        store.add_candidate_list_in(&[ElectoralDistrict::Groningen, ElectoralDistrict::Fryslan]);
        let form = OmissionForm {
            electoral_districts: vec![ElectoralDistrict::Groningen, ElectoralDistrict::Utrecht],
            ..sample_form()
        };

        let response = submit_add_omission(
            store.clone(),
            OmissionType::DeclarationsOfSupport,
            store.stream_id,
            None,
            form,
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(store.snapshot().get_omission_count(), 0);
    }

    #[tokio::test]
    async fn add_candidate_list_omission_rejects_an_unknown_list() {
        let store = CsbStore::new_for_test();
        let list = CandidateListId::new();
        store.add_candidate_list(sample_candidate_list(list));
        let form = OmissionForm {
            candidate_lists: vec![CandidateListId::new()],
            ..sample_form()
        };

        let response =
            submit_add_omission(store.clone(), OmissionType::CandidateList, list, None, form).await;

        // The form is re-rendered instead of saving an omission that would
        // break the models and letters of the whole political group.
        assert_eq!(response.status(), StatusCode::OK);
        assert!(store.snapshot().get_omissions().is_empty());
    }

    #[tokio::test]
    async fn add_candidate_list_omission_persists_category() {
        let store = CsbStore::new_for_test();
        let list = CandidateListId::new();
        store.add_candidate_list(crate::test_utils::sample_candidate_list(list));
        let form = OmissionForm {
            candidate_lists: vec![list],
            ..sample_form()
        };

        let response =
            submit_add_omission(store.clone(), OmissionType::CandidateList, list, None, form).await;

        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        // The dialog redirects back to the candidate list it was opened from.
        let location = location(&response);
        assert!(location.contains(&format!("/list/{list}")));

        let omission = store.snapshot().get_omission_for_test();
        assert_eq!(omission.title.to_string(), "Waarborgsom ontbreekt");
        assert_eq!(
            omission.description.to_string(),
            "De waarborgsom ontbreekt."
        );
        assert!(matches!(
            &omission.category,
            OmissionCategory::CandidateList(lists) if lists == &[list]
        ));
    }

    #[tokio::test]
    async fn add_candidate_list_omission_without_list_selection_rerenders_form() {
        let store = CsbStore::new_for_test();
        let list = CandidateListId::new();
        store.add_candidate_list(sample_candidate_list(list));
        store.add_candidate_list(sample_candidate_list(CandidateListId::new()));
        // No candidate list selected and no auto-fill possible: should re-render with an error
        let response = submit_add_omission(
            store.clone(),
            OmissionType::CandidateList,
            list,
            None,
            sample_form(),
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(store.snapshot().get_omission_count(), 0);
    }

    #[tokio::test]
    async fn add_omission_persists_the_recoverable_flag() {
        let store = CsbStore::new_for_test();
        let stream_id = store.stream_id;
        // An unchecked "recoverable" checkbox submits nothing, marking the
        // omission irreparable.
        let mut form = sample_form();
        form.recoverable = false;

        submit_add_omission(
            store.clone(),
            OmissionType::Appellation,
            stream_id,
            None,
            form,
        )
        .await;

        let omission = store.snapshot().get_omission_for_test();
        assert!(!omission.recoverable);
    }

    #[tokio::test]
    async fn add_omission_invalid_form_rerenders() {
        let store = CsbStore::new_for_test();
        let stream_id = store.stream_id;
        let mut form = sample_form();
        // An empty description is invalid.
        form.description = String::new();

        let response = submit_add_omission(
            store.clone(),
            OmissionType::Appellation,
            stream_id,
            None,
            form,
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(store.snapshot().get_omission_count(), 0);
    }

    #[tokio::test]
    async fn declarations_dialog_fills_district_tokens_for_a_single_district() {
        let store = CsbStore::new_for_test();
        let stream_id = store.stream_id;
        let list_id = CandidateListId::new();
        let mut list = sample_candidate_list(list_id);
        list.electoral_districts = BTreeSet::from([ElectoralDistrict::Utrecht]);
        store.add_candidate_list(list);

        let render = |store| async move {
            let response =
                render_add_omission(store, OmissionType::DeclarationsOfSupport, stream_id, None)
                    .await;
            normalized(&response_body_string(response).await)
        };

        // The selector is hidden, so the presets name the only district
        let body = render(store.clone()).await;
        assert!(body.contains("Dit betreft de kieskring Utrecht."));
        assert!(body.contains("Dit betreft de kieskringen Utrecht."));
        assert!(!body.contains("{district"));

        // With a second district the tokens are left for the dialog to fill
        // from the district checkboxes, which carry the Dutch names
        let mut list2 = sample_candidate_list(CandidateListId::new());
        list2.electoral_districts = BTreeSet::from([ElectoralDistrict::Drenthe]);
        store.add_candidate_list(list2);
        let body = render(store.clone()).await;
        assert!(body.contains("Dit betreft de kieskring {district}."));
        assert!(body.contains("Dit betreft de kieskringen {districts}."));
        assert!(body.contains(r#"data-district-nl="Utrecht""#));
        assert!(body.contains(r#"data-district-nl="Drenthe""#));
    }

    #[tokio::test]
    async fn candidate_dialog_interpolates_candidate_placeholders() {
        use crate::test_utils::{sample_candidate_list, sample_person};

        let store = CsbStore::new_for_test();

        // Seed a candidate at position 1 of a list.
        let person = sample_person(PersonId::new());
        let person_id = person.id;
        let list_id = CandidateListId::new();
        let mut list = sample_candidate_list(list_id);
        list.candidates = vec![person_id];
        store.add_person(person);
        store.add_candidate_list(list);

        let response =
            render_add_omission(store, OmissionType::Candidate, person_id, Some(list_id)).await;

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_body_string(response).await;
        // The candidate's name and position are interpolated into the preset.
        assert!(body.contains("Kandidaat nr. 1, Jansen, H.A.H.A. (Henk)"));
        // The unresolved token is left for the committee to fill in manually.
        assert!(body.contains("{nadere aanduiding/predicaat}"));
        assert!(!body.contains("{candidate_name}"));
        // Both former "candidate" and "person" presets are shown.
        assert!(body.contains("Kopie ID ontbreekt"));
        // ...while a preset scoped to the listing on the list does not.
        assert!(!body.contains("onjuiste nadere aanduidingen"));
    }

    #[tokio::test]
    async fn candidate_position_is_scoped_to_the_referenced_list() {
        use crate::test_utils::{sample_candidate_list, sample_person};

        let store = CsbStore::new_for_test();

        // The same candidate sits at different positions on two lists.
        let person = sample_person(PersonId::new());
        let person_id = person.id;
        store.add_person(person);

        let first_list_id = CandidateListId::new();
        let mut first_list = sample_candidate_list(first_list_id);
        first_list.candidates = vec![person_id];
        store.add_candidate_list(first_list);

        let second_list_id = CandidateListId::new();
        let mut second_list = sample_candidate_list(second_list_id);
        second_list.candidates = vec![PersonId::new(), person_id];
        store.add_candidate_list(second_list);

        // Opening the dialog for the second list resolves position 2, not 1.
        let response = render_add_omission(
            store,
            OmissionType::Candidate,
            person_id,
            Some(second_list_id),
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_body_string(response).await;
        assert!(body.contains("Kandidaat nr. 2, Jansen, H.A.H.A. (Henk)"));
        assert!(!body.contains("Kandidaat nr. 1, Jansen"));
    }

    fn store_with_candidate_on_three_lists() -> (CsbStore, PersonId, [CandidateListId; 3]) {
        use crate::test_utils::{sample_candidate_list, sample_person};

        let store = CsbStore::new_for_test();
        let person = sample_person(PersonId::new());
        let person_id = person.id;
        store.add_person(person);

        let ids = [
            CandidateListId::new(),
            CandidateListId::new(),
            CandidateListId::new(),
        ];
        for (id, candidates) in ids.iter().zip([
            vec![person_id],
            vec![person_id],
            vec![PersonId::new(), person_id],
        ]) {
            let mut list = sample_candidate_list(*id);
            list.candidates = candidates;
            store.add_candidate_list(list);
        }

        (store, person_id, ids)
    }

    #[tokio::test]
    async fn candidate_dialog_disables_lists_with_a_different_position() {
        let (store, person_id, [first, same, different]) = store_with_candidate_on_three_lists();

        let response =
            render_add_omission(store, OmissionType::Candidate, person_id, Some(first)).await;
        let body = normalized(&response_body_string(response).await);

        let is_disabled = |id: CandidateListId| {
            let checkbox = body
                .split_once(&format!("id=\"omission_candidate_list_{id}\""))
                .and_then(|(_, rest)| rest.split("/>").next())
                .expect("checkbox should be rendered");
            checkbox.contains("disabled")
        };
        assert!(!is_disabled(first));
        assert!(!is_disabled(same));
        assert!(is_disabled(different));
        assert!(body.contains("This candidate holds a different position on some lists"))
    }

    #[tokio::test]
    async fn add_candidate_omission_rejects_lists_with_a_different_position() {
        let (store, person_id, [first, _, different]) = store_with_candidate_on_three_lists();

        let form = OmissionForm {
            candidate_lists: vec![first, different],
            ..sample_form()
        };
        let response = submit_add_omission(
            store.clone(),
            OmissionType::Candidate,
            person_id,
            Some(first),
            form,
        )
        .await;

        // The form is re-rendered instead of saving the omission
        assert_eq!(response.status(), StatusCode::OK);
        assert!(store.snapshot().get_omissions().is_empty());
    }

    #[tokio::test]
    async fn add_candidate_omission_persists_the_selected_lists() {
        use crate::test_utils::{sample_candidate_list, sample_person};

        let store = CsbStore::new_for_test();

        let person = sample_person(PersonId::new());
        let person_id = person.id;
        let list_id = CandidateListId::new();
        let mut list = sample_candidate_list(list_id);
        list.candidates = vec![person_id];
        store.add_person(person);
        store.add_candidate_list(list);

        let form = OmissionForm {
            candidate_lists: vec![list_id],
            ..sample_form()
        };

        let response = submit_add_omission(
            store.clone(),
            OmissionType::Candidate,
            person_id,
            Some(list_id),
            form,
        )
        .await;

        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        // The dialog redirects back to the candidate detail page it was opened from.
        let location = location(&response);
        assert!(location.contains(&format!("/list/{list_id}/candidate/{person_id}")));

        let omission = store.snapshot().get_omission_for_test();
        assert!(matches!(
            omission.category,
            OmissionCategory::Candidate { person, ref lists }
                if person == person_id && lists == &[list_id]
        ));
    }

    #[tokio::test]
    async fn add_candidate_omission_auto_fills_single_list() {
        use crate::test_utils::{sample_candidate_list, sample_person};

        let store = CsbStore::new_for_test();

        let person = sample_person(PersonId::new());
        let person_id = person.id;
        let list_id = CandidateListId::new();
        let mut list = sample_candidate_list(list_id);
        list.candidates = vec![person_id];
        store.add_person(person);
        store.add_candidate_list(list);

        // No list selected in the form: the single available list is auto-filled
        let response = submit_add_omission(
            store.clone(),
            OmissionType::Candidate,
            person_id,
            Some(list_id),
            sample_form(),
        )
        .await;

        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let omission = store.snapshot().get_omission_for_test();
        let OmissionCategory::Candidate { person, ref lists } = omission.category else {
            panic!("Should be a candidate omission")
        };
        assert_eq!(person, person_id);
        assert_eq!(lists, &[list_id]);
    }
}
