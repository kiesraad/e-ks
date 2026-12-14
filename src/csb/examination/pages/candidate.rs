use askama::Template;
use axum::{
    extract::State,
    response::{IntoResponse, Response},
};
use std::collections::BTreeSet;

use serde::Deserialize;

use crate::{
    AppError, AppRequestState, Context, CsbAction, CsbContext, CsbStore, CsbStoreData,
    ElectoralDistrict, Form, HtmlTemplate,
    csb::{
        examination::{
            extractors::CsbPoliticalGroup,
            pages::{
                CsbCandidateBrpCheckPath, CsbCandidateBrpFindingHandledPath, CsbCandidatePath,
            },
            structs::{
                BrpCheckState, BrpFindingTag, CandidateBrpFindings, OmissionRow, PaperCorrected,
                PaperCorrectedPersonDetails, brp_incomplete_reason,
            },
        },
        import::{brp_sweep_running, report_sensitive_lookups},
    },
    filters,
    projection::{PersonVersions, WithCorrections},
    redirect_success,
    structs::{
        brp::BrpFinding,
        candidate_lists::CandidateListId,
        common::PotentialProblems,
        csb::CsbPhase,
        persons::{Person, PersonId},
    },
    trans,
};

#[derive(Template)]
#[template(path = "csb/examination/pages/candidate.html")]
struct CsbCandidateTemplate {
    political_group: CsbPoliticalGroup,
    list_id: CandidateListId,
    electoral_districts: BTreeSet<ElectoralDistrict>,
    candidate: Person,
    details: PaperCorrectedPersonDetails,
    position: PaperCorrected,
    candidate_omissions: Vec<OmissionRow>,
    brp: CandidateBrp,
    is_scrapped: bool,
    recovery_position: Option<usize>,
    scrapped_districts: Vec<ElectoralDistrict>,
    all_districts_scrapped: bool,
    problems: Vec<PotentialProblems>,
}

/// What the candidate page shows about the BRP check.
struct CandidateBrp {
    /// What the BRP check found, per row of the details table.
    findings: CandidateBrpFindings,
    /// The same findings one under the other, for the panel that marks them
    /// handled.
    rows: Vec<BrpFindingRow>,
    /// Whether this candidate has been checked at all, which is what decides
    /// whether a re-check is offered.
    state: BrpCheckState,
    /// Whether a sweep is under way. While it is, the candidate is waiting for
    /// its turn rather than for a check of their own.
    running: bool,
    /// Why the BRP data may be incomplete, if the check did not finish.
    incomplete: Option<String>,
}

/// One finding as the "BRP-fouten" panel lists it: the details row it is
/// about, the finding, and whether it was dealt with.
struct BrpFindingRow {
    /// Position among the candidate's findings, which the handled control
    /// posts back.
    index: usize,
    label: String,
    /// The candidate's value of the field; empty for a finding about the
    /// candidate as a whole.
    value: String,
    tag: BrpFindingTag,
}

impl BrpFindingRow {
    fn new(index: usize, finding: &BrpFinding, person: &Person, locale: crate::Locale) -> Self {
        let (label, value) = match finding.field() {
            Some(field) => (field.label(locale), field.value_of(person, locale)),
            None => (trans!("csb.brp.handled.candidate", locale), String::new()),
        };

        Self {
            index,
            label,
            value,
            tag: BrpFindingTag::new(finding, locale),
        }
    }
}

impl CandidateBrp {
    fn for_candidate(
        data: &CsbStoreData,
        stream_id: crate::StreamId,
        person_id: PersonId,
        locale: crate::Locale,
    ) -> Self {
        let state = BrpCheckState::for_candidate(data, person_id);
        let running = brp_sweep_running(stream_id);
        let findings = data.get_brp_findings_for_person(person_id);
        // The corrected data is what the BRP was compared against.
        let rows = match data.pg(WithCorrections::All).get_person(person_id).ok() {
            Some(person) => findings
                .iter()
                .enumerate()
                .map(|(index, finding)| BrpFindingRow::new(index, finding, person, locale))
                .collect(),
            None => Vec::new(),
        };

        Self {
            findings: CandidateBrpFindings::new(findings, locale),
            rows,
            incomplete: brp_incomplete_reason(data.get_brp_status(), &state, running, locale),
            state,
            running,
        }
    }

    fn handled_count(&self) -> usize {
        self.rows.iter().filter(|row| row.tag.handled).count()
    }
}

pub async fn overview(
    CsbCandidatePath {
        list_id, person_id, ..
    }: CsbCandidatePath,
    context: CsbContext,
    store: CsbStore,
) -> Result<Response, AppError> {
    render(list_id, person_id, context, store, CsbPhase::Examination).await
}

/// The candidate detail page, shared between the examination and the recovery
/// ("Herstelde lijsten") phase.
#[allow(clippy::too_many_lines)] // The length does not contribute much to the function complexity
pub(in crate::csb) async fn render(
    list_id: CandidateListId,
    person_id: PersonId,
    context: CsbContext,
    store: CsbStore,
    mode: CsbPhase,
) -> Result<Response, AppError> {
    let data = store.snapshot();
    let political_group = CsbPoliticalGroup::new(&store, &data).with_mode(mode);

    let PersonVersions {
        imported,
        paper: corrected,
        csb: csb_corrected,
    } = data.get_person_versions(person_id);
    let candidate = imported.or(corrected).ok_or(AppError::GenericNotFound)?;
    let details = PaperCorrectedPersonDetails::new(
        imported,
        corrected,
        csb_corrected,
        context.session.locale,
    );
    let position = PaperCorrected::new(
        data.pg(WithCorrections::None)
            .get_candidate_position(list_id, person_id)
            .map(|p| p.to_string())
            .unwrap_or_default(),
        data.pg(WithCorrections::Paper)
            .get_candidate_position(list_id, person_id)
            .map(|p| p.to_string())
            .unwrap_or_default(),
    );
    // The corrected electoral districts take precedence over the imported ones.
    let electoral_districts = data
        .pg(WithCorrections::All)
        .get_candidate_list(list_id)?
        .electoral_districts
        .clone();
    let candidate_omissions =
        OmissionRow::for_candidate_on_list(&data, &political_group, person_id, list_id);
    let brp =
        CandidateBrp::for_candidate(&data, store.stream_id, person_id, context.session.locale);
    let scrapped = &political_group.scrapped;
    let is_scrapped = scrapped.is_candidate_scrapped(list_id, person_id);
    let scrapped_districts = scrapped.list_districts(list_id).to_vec();
    let all_districts_scrapped = scrapped.all_list_districts_scrapped(list_id);
    let problems = data
        .get_all_problems(context.election)?
        .candidates
        .iter()
        .find(|c| c.entity.id == person_id)
        .map(|c| c.problems.clone())
        .unwrap_or_default();

    Ok(HtmlTemplate(
        CsbCandidateTemplate {
            political_group,
            list_id,
            electoral_districts,
            candidate: candidate.clone(),
            details,
            position,
            candidate_omissions,
            brp,
            is_scrapped,
            recovery_position: data.get_recovery_position(list_id, person_id),
            scrapped_districts,
            all_districts_scrapped,
            problems,
        },
        context,
    )
    .into_response())
}

/// Check this one candidate against the BRP, for a candidate whose findings a
/// correction dropped or whom the sweep never reached.
///
/// A single lookup, so it answers within the request instead of running in the
/// background like the sweep over a whole list does.
pub async fn check_against_brp<S: AppRequestState>(
    path: CsbCandidateBrpCheckPath,
    State(state): State<S>,
    store: CsbStore,
) -> Result<Response, AppError> {
    let data = store.snapshot();
    let candidate = data
        .pg(WithCorrections::All)
        .get_person(path.person_id)?
        .clone();

    report_sensitive_lookups(&store, std::slice::from_ref(&candidate));

    let checked = state
        .brp_client()
        .verify_batch(std::slice::from_ref(&candidate))
        .await;
    for lookup in checked.lookups {
        store.update(CsbAction::BrpLookup(lookup)).await?;
    }
    for (person, findings) in checked.outcome? {
        store
            .update(CsbAction::BrpPersonChecked { person, findings })
            .await?;
    }

    Ok(redirect_success(CsbCandidatePath {
        stream_id: path.stream_id,
        list_id: path.list_id,
        person_id: path.person_id,
    }))
}

#[derive(Deserialize)]
pub struct BrpFindingHandledForm {
    handled: bool,
}

/// Record whether one of the candidate's BRP findings was dealt with: it turned
/// out not to be a problem, or an omission was added for it. The finding is
/// named by its position on the page, and recorded in full.
pub async fn set_brp_finding_handled(
    path: CsbCandidateBrpFindingHandledPath,
    store: CsbStore,
    Form(form): Form<BrpFindingHandledForm>,
) -> Result<Response, AppError> {
    let data = store.snapshot();
    let finding = data
        .get_brp_findings_for_person(path.person_id)
        .get(path.index)
        .cloned()
        .ok_or(AppError::GenericNotFound)?;

    store
        .update(CsbAction::SetBrpFindingHandled {
            person: path.person_id,
            finding: finding.kind,
            handled: form.handled,
        })
        .await?;

    Ok(redirect_success(CsbCandidatePath {
        stream_id: path.stream_id,
        list_id: path.list_id,
        person_id: path.person_id,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::StoreData;

    use axum::http::StatusCode;

    use crate::{
        csb::import::claim_sweep_for_test,
        structs::{
            brp::{BrpFindingKind, BrpStatus},
            csb::{Omission, OmissionCategory},
            persons::PersonId,
        },
        test_utils::{contains_word, response_body_string, sample_candidate_list, sample_person},
    };

    /// A store holding one candidate on one list.
    fn store_with_candidate() -> (CsbStore, CandidateListId, PersonId) {
        let store = CsbStore::new_for_test();
        let person = sample_person(PersonId::new());
        let person_id = person.id;
        let list_id = CandidateListId::new();
        let mut list = sample_candidate_list(list_id);
        list.candidates = vec![person_id];
        store.add_person(person);
        store.add_candidate_list(list);
        (store, list_id, person_id)
    }

    /// The examination page's body, for asserting on what it renders.
    async fn examination_body(
        store: CsbStore,
        list_id: CandidateListId,
        person_id: PersonId,
    ) -> String {
        let stream_id = store.stream_id;
        let response = overview(
            CsbCandidatePath {
                stream_id,
                list_id,
                person_id,
            },
            CsbContext::new_test(),
            store,
        )
        .await
        .unwrap()
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        response_body_string(response).await
    }

    #[tracing_test::traced_test]
    #[tokio::test]
    async fn checking_a_candidate_without_bsn_is_reported_like_in_the_sweep() {
        use crate::brp_stub::BrpStub;

        let (store, list_id, person_id) = store_with_candidate();
        let stream_id = store.stream_id;
        let mut person = store
            .snapshot()
            .pg(WithCorrections::All)
            .get_person(person_id)
            .unwrap()
            .clone();
        person.personal_data.bsn = None;
        store.add_person(person);

        let stub = BrpStub::serving(Vec::new()).await;
        let mut state = crate::AppState::new_for_tests().await;
        state.brp_client = stub.client.clone();

        // The BRP's answer is not the point; the alert comes before the lookup.
        let _ = check_against_brp(
            CsbCandidateBrpCheckPath {
                stream_id,
                list_id,
                person_id,
            },
            axum::extract::State(state),
            store,
        )
        .await;

        assert!(logs_contain("csb.brp_lookup_without_bsn"));
    }

    #[tokio::test]
    async fn checking_one_candidate_records_what_the_brp_answered() {
        use crate::brp_stub::{BrpStub, matching_record};

        let store = CsbStore::new_for_test();
        let mut person = crate::test_utils::sample_person_from_brp();
        let person_id = person.id;
        // The BRP disagrees on the place of residence.
        person.personal_data.place_of_residence = Some("Amsterdam".parse().unwrap());
        let bsn = match &person.personal_data.bsn {
            Some(crate::structs::common::BsnOrNoneConfirmed::Bsn(bsn)) => bsn.to_exposed_string(),
            _ => panic!("the fixture has a BSN"),
        };
        let list_id = CandidateListId::new();
        let mut list = sample_candidate_list(list_id);
        list.candidates = vec![person_id];
        store.add_person(person);
        store.add_candidate_list(list);
        let stream_id = store.stream_id;

        let stub = BrpStub::serving(vec![matching_record(&bsn)]).await;
        let mut state = crate::AppState::new_for_tests().await;
        state.brp_client = stub.client.clone();

        let response = check_against_brp(
            CsbCandidateBrpCheckPath {
                stream_id,
                list_id,
                person_id,
            },
            axum::extract::State(state),
            store.clone(),
        )
        .await
        .unwrap();

        assert!(
            response.status().is_redirection(),
            "{:?}",
            response.status()
        );
        assert!(store.snapshot().is_brp_checked(person_id));
        assert_eq!(
            store.snapshot().get_brp_findings_for_person(person_id),
            vec![
                crate::structs::brp::BrpFindingKind::Mismatch {
                    brp_value: crate::structs::brp::BrpValue::PlaceOfResidence(
                        "Utrecht".parse().unwrap()
                    ),
                }
                .into()
            ]
        );
        // The request itself is on the stream, ahead of what it found.
        let events = store.snapshot().events().to_vec();
        assert!(matches!(
            &events[0].payload.action,
            CsbAction::BrpLookup(lookup) if lookup.persons == vec![person_id]
        ));
        assert!(matches!(
            events[1].payload.action,
            CsbAction::BrpPersonChecked { .. }
        ));
    }

    #[tokio::test]
    async fn an_unchecked_candidate_is_offered_a_check_of_their_own() {
        let (store, list_id, person_id) = store_with_candidate();
        let stream_id = store.stream_id;

        let body = examination_body(store, list_id, person_id).await;

        assert!(body.contains(&format!(
            "/csb/examination/{stream_id}/list/{list_id}/candidate/{person_id}/brp-check"
        )));
        assert!(body.contains("Check this candidate against the BRP"));
    }

    #[tokio::test]
    async fn a_candidate_waiting_for_a_running_sweep_is_offered_a_refresh_instead() {
        let (store, list_id, person_id) = store_with_candidate();
        let stream_id = store.stream_id;
        store
            .update(CsbAction::SetBrpStatus(BrpStatus::in_progress()))
            .await
            .unwrap();
        let _sweep = claim_sweep_for_test(stream_id);

        let body = examination_body(store, list_id, person_id).await;

        assert!(body.contains("Refresh this page"), "{body}");
        assert!(
            body.contains(&format!(
                r#"data-brp-status-url="/csb/examination/{stream_id}/brp-check/status""#
            )),
            "{body}"
        );
        // The strip still reporting a running check goes once the notice shows.
        assert!(body.contains("data-brp-strip"), "{body}");
        // A check of their own would only ask the BRP the same thing twice.
        assert!(!body.contains(&format!(
            "/csb/examination/{stream_id}/list/{list_id}/candidate/{person_id}/brp-check"
        )));
    }

    /// The BRP check belongs to the examination, so the recovery phase shows
    /// the candidate's data without it.
    #[tokio::test]
    async fn recovery_mode_leaves_the_brp_out_of_the_candidate_page() {
        let (store, list_id, person_id) = store_with_candidate();
        store
            .update(CsbAction::BrpPersonChecked {
                person: person_id,
                findings: vec![BrpFindingKind::NotDutch.into()],
            })
            .await
            .unwrap();

        let response = render(
            list_id,
            person_id,
            CsbContext::new_test(),
            store,
            CsbPhase::Recovery,
        )
        .await
        .unwrap()
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_body_string(response).await;
        assert!(!contains_word(&body, "BRP"), "{body}");
        assert!(!body.contains("brp-check"), "{body}");
    }

    /// The sweep that never came back: its status is still `InProgress`, but
    /// nothing is running, so waiting for it is pointless.
    #[tokio::test]
    async fn a_candidate_left_behind_by_an_abandoned_sweep_is_offered_a_check() {
        let (store, list_id, person_id) = store_with_candidate();
        let stream_id = store.stream_id;
        store
            .update(CsbAction::SetBrpStatus(BrpStatus::in_progress()))
            .await
            .unwrap();

        let body = examination_body(store, list_id, person_id).await;

        assert!(!body.contains("Refresh this page"), "{body}");
        assert!(!body.contains("still running"), "{body}");
        assert!(
            body.contains("Check this candidate against the BRP"),
            "{body}"
        );
        assert!(body.contains(&format!(
            "/csb/examination/{stream_id}/list/{list_id}/candidate/{person_id}/brp-check"
        )));
    }

    #[tokio::test]
    async fn a_candidate_the_brp_already_answered_for_is_not_offered_another_check() {
        let (store, list_id, person_id) = store_with_candidate();
        let stream_id = store.stream_id;
        store
            .update(CsbAction::BrpPersonChecked {
                person: person_id,
                findings: vec![BrpFindingKind::NotDutch.into()],
            })
            .await
            .unwrap();

        let body = examination_body(store, list_id, person_id).await;

        assert!(!body.contains(&format!(
            "/csb/examination/{stream_id}/list/{list_id}/candidate/{person_id}/brp-check"
        )));
    }

    #[tokio::test]
    async fn a_candidate_corrected_after_the_check_is_told_why_they_are_unchecked() {
        let (store, list_id, person_id) = store_with_candidate();
        store
            .update(CsbAction::BrpPersonChecked {
                person: person_id,
                findings: Vec::new(),
            })
            .await
            .unwrap();
        store
            .update(CsbAction::SetBrpStatus(
                crate::structs::brp::BrpStatus::Finished,
            ))
            .await
            .unwrap();
        // Correcting the candidate drops what the BRP said about the old value.
        store
            .update(CsbAction::UpdateCorrection(
                crate::structs::csb::Correction::Person(
                    person_id,
                    crate::structs::csb::PersonCorrection::LastName(
                        "Gecorrigeerd".parse().unwrap(),
                    ),
                ),
            ))
            .await
            .unwrap();

        let body = examination_body(store, list_id, person_id).await;

        assert!(
            body.contains("changed after the check against the BRP"),
            "{body}"
        );
        assert!(body.contains("Check this candidate against the BRP"));
    }

    #[tokio::test]
    async fn renders_candidate_details_and_add_omission_buttons() {
        let store = CsbStore::new_for_test();
        let stream_id = store.stream_id;

        let person = sample_person(PersonId::new());
        let person_id = person.id;
        let list_id = CandidateListId::new();
        let mut list = sample_candidate_list(list_id);
        list.candidates = vec![person_id];
        store.add_person(person);
        store.add_candidate_list(list);

        let response = overview(
            CsbCandidatePath {
                stream_id,
                list_id,
                person_id,
            },
            CsbContext::new_test(),
            store,
        )
        .await
        .unwrap()
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_body_string(response).await;
        // The candidate's imported details render.
        assert!(body.contains("Jansen"));
        assert!(body.contains("Juinen"));
        // The add-omission button targets the candidate omission dialog,
        // carrying the list so the candidate's position can be resolved.
        assert!(body.contains(&format!(
            "/csb/examination/{stream_id}/omission/candidate/{person_id}"
        )));
        assert!(body.contains(&format!("list={list_id}")));
        // The header shows the electoral districts of the candidate's list
        // (the sample list covers Utrecht).
        assert!(body.contains("Electoral districts"));
        assert!(body.contains("Utrecht"));
        // date of birth formatted correctly
        assert!(body.contains("01-02-1990"))
    }

    #[tokio::test]
    async fn shows_bsn_house_number_addition_and_representative_corrections() {
        use crate::{
            structs::{common::BsnOrNoneConfirmed, persons::Representative},
            test_utils::{sample_dutch_address, sample_full_name},
        };

        let store = CsbStore::new_for_test();
        let stream_id = store.stream_id;

        let mut person = sample_person(PersonId::new());
        person.personal_data.bsn = Some(BsnOrNoneConfirmed::Bsn("999995972".parse().unwrap()));
        person.representative = Some(Box::new(Representative {
            name: sample_full_name(None, "Gemachtigde", None, "G.G."),
            address: sample_dutch_address("Den Haag", "2513 AA", "1", "B", "Plein"),
        }));
        let person_id = person.id;
        let list_id = CandidateListId::new();
        let mut list = sample_candidate_list(list_id);
        list.candidates = vec![person_id];
        store.add_person(person.clone());
        store.add_candidate_list(list);

        // The corrections change the BSN, the candidate's house number
        // addition and the representative's last name.
        let mut corrected = person;
        corrected.personal_data.bsn = Some(BsnOrNoneConfirmed::NoneConfirmed);
        corrected.address.house_number_addition = Some("C".parse().unwrap());
        corrected.representative.as_mut().unwrap().name =
            sample_full_name(None, "Opvolger", None, "G.G.");
        store.set_paper_corrected_person(corrected);

        let response = overview(
            CsbCandidatePath {
                stream_id,
                list_id,
                person_id,
            },
            CsbContext::new_test(),
            store,
        )
        .await
        .unwrap()
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_body_string(response).await;
        // The corrected BSN renders next to the struck-through imported one.
        assert!(body.contains(r#"<s class="imported-value">999995972</s>"#));
        // The corrected house number addition is highlighted.
        assert!(body.contains(r#"<strong class="paper-corrected-value">C</strong>"#));
        // The representative table renders with the corrected name.
        assert!(body.contains("Representative"));
        assert!(body.contains("Gemachtigde"));
        assert!(body.contains("Opvolger"));
    }

    #[tokio::test]
    async fn shows_corrected_electoral_districts() {
        let store = CsbStore::new_for_test();
        let stream_id = store.stream_id;

        let person = sample_person(PersonId::new());
        let person_id = person.id;
        let list_id = CandidateListId::new();
        let mut list = sample_candidate_list(list_id);
        list.candidates = vec![person_id];
        store.add_person(person);
        store.add_candidate_list(list.clone());
        let mut corrected = list;
        corrected.electoral_districts = BTreeSet::from([ElectoralDistrict::Groningen]);
        store.set_paper_corrected_candidate_list(corrected);

        let response = overview(
            CsbCandidatePath {
                stream_id,
                list_id,
                person_id,
            },
            CsbContext::new_test(),
            store,
        )
        .await
        .unwrap()
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_body_string(response).await;
        // The corrected districts replace the imported ones.
        assert!(body.contains("Groningen"));
        assert!(!body.contains("Utrecht"));
    }

    #[tokio::test]
    async fn renders_the_corrected_position_when_it_differs() {
        let store = CsbStore::new_for_test();
        let stream_id = store.stream_id;

        let person = sample_person(PersonId::new());
        let person_id = person.id;
        let other = sample_person(PersonId::new());
        let other_id = other.id;
        let list_id = CandidateListId::new();
        let mut list = sample_candidate_list(list_id);
        list.candidates = vec![person_id, other_id];
        store.add_person(person);
        store.add_person(other);
        store.add_candidate_list(list.clone());

        // The corrections move the candidate from position 1 to 2.
        list.candidates = vec![other_id, person_id];
        store.set_paper_corrected_candidate_list(list);

        let response = overview(
            CsbCandidatePath {
                stream_id,
                list_id,
                person_id,
            },
            CsbContext::new_test(),
            store,
        )
        .await
        .unwrap()
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_body_string(response).await;
        // The imported position renders struck through, followed by the
        // corrected position badge.
        assert!(
            body.contains(
                r#"<s class="badge position-badge imported-value candidate-number">1</s>"#
            )
        );
        assert!(body.contains("paper-corrected-value"));
    }

    #[tokio::test]
    async fn renders_added_candidate_omissions_as_badges() {
        let store = CsbStore::new_for_test();
        let stream_id = store.stream_id;

        let person = sample_person(PersonId::new());
        let person_id = person.id;
        let list_id = CandidateListId::new();
        store.add_person(person);
        store.add_candidate_list(crate::structs::candidate_lists::CandidateList {
            candidates: vec![person_id],
            ..sample_candidate_list(list_id)
        });

        Omission::new(
            OmissionCategory::Candidate {
                person: person_id,
                lists: vec![list_id],
            },
            "Missing consent".parse().unwrap(),
            "The declaration of consent is missing.".parse().unwrap(),
            None,
        )
        .create(&store)
        .await
        .unwrap();

        let response = overview(
            CsbCandidatePath {
                stream_id,
                list_id,
                person_id,
            },
            CsbContext::new_test(),
            store,
        )
        .await
        .unwrap()
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_body_string(response).await;
        assert!(body.contains("restoration-tag"));
        assert!(body.contains("Missing consent"));
    }

    #[tokio::test]
    async fn hides_candidate_omissions_for_other_lists() {
        let store = CsbStore::new_for_test();
        let stream_id = store.stream_id;

        let person = sample_person(PersonId::new());
        let person_id = person.id;
        let list_id = CandidateListId::new();
        let other_list_id = CandidateListId::new();
        store.add_person(person);
        store.add_candidate_list(sample_candidate_list(list_id));
        store.add_candidate_list(sample_candidate_list(other_list_id));

        Omission::new(
            OmissionCategory::Candidate {
                person: person_id,
                lists: vec![other_list_id],
            },
            "Missing consent".parse().unwrap(),
            "The declaration of consent is missing.".parse().unwrap(),
            None,
        )
        .create(&store)
        .await
        .unwrap();

        let response = overview(
            CsbCandidatePath {
                stream_id,
                list_id,
                person_id,
            },
            CsbContext::new_test(),
            store,
        )
        .await
        .unwrap()
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_body_string(response).await;
        assert!(!body.contains("Missing consent"));
    }

    #[tokio::test]
    async fn returns_not_found_for_unknown_candidate() {
        let store = CsbStore::new_for_test();
        let stream_id = store.stream_id;

        let result = overview(
            CsbCandidatePath {
                stream_id,
                list_id: CandidateListId::new(),
                person_id: PersonId::new(),
            },
            CsbContext::new_test(),
            store,
        )
        .await;

        assert!(matches!(result, Err(AppError::GenericNotFound)));
    }

    #[tokio::test]
    async fn returns_not_found_for_unknown_list() {
        let store = CsbStore::new_for_test();
        let stream_id = store.stream_id;

        // A known candidate but an unknown list: the person lookup succeeds,
        // so the handler fails when resolving the list's electoral districts.
        let person = sample_person(PersonId::new());
        let person_id = person.id;
        store.add_person(person);

        let result = overview(
            CsbCandidatePath {
                stream_id,
                list_id: CandidateListId::new(),
                person_id,
            },
            CsbContext::new_test(),
            store,
        )
        .await;

        assert!(matches!(result, Err(AppError::GenericNotFound)));
    }

    #[tokio::test]
    async fn candidate_problem_shows_up() {
        let store = CsbStore::new_for_test();
        let stream_id = store.stream_id;
        let list_id = CandidateListId::new();
        let person_id = PersonId::new();

        let mut person = sample_person(person_id);
        person.personal_data.place_of_residence = Some(
            crate::structs::common::PlaceOfResidence::Unknown("Nergenshuizen".into()),
        );

        let mut list = sample_candidate_list(list_id);
        list.candidates.push(person_id);

        store.add_person(person);
        store.add_candidate_list(list);

        let response = overview(
            CsbCandidatePath {
                stream_id,
                list_id,
                person_id,
            },
            CsbContext::new_test(),
            store,
        )
        .await
        .expect("candidate page response");
        let body = response_body_string(response).await;

        assert!(body.contains(">Place of residence not found in the BAG</span>"));
    }

    /// The store of [`store_with_candidate`], with the candidate checked and two
    /// findings recorded.
    async fn store_with_findings() -> (CsbStore, CandidateListId, PersonId) {
        let (store, list_id, person_id) = store_with_candidate();
        store
            .update(CsbAction::BrpPersonChecked {
                person: person_id,
                findings: vec![
                    BrpFindingKind::NotDutch.into(),
                    BrpFindingKind::BsnUnknown.into(),
                ],
            })
            .await
            .unwrap();
        store
            .update(CsbAction::SetBrpStatus(BrpStatus::Finished))
            .await
            .unwrap();
        (store, list_id, person_id)
    }

    #[tokio::test]
    async fn the_findings_panel_offers_to_ignore_each_finding() {
        let (store, list_id, person_id) = store_with_findings().await;
        let stream_id = store.stream_id;

        let body = examination_body(store, list_id, person_id).await;

        for index in 0..2 {
            assert!(body.contains(&format!(
                "/csb/examination/{stream_id}/list/{list_id}/candidate/{person_id}/brp-finding/{index}/handled"
            )));
        }
        assert!(body.contains("0 of 2 ignored"), "{body}");
        assert!(!body.contains("restoration-tag-handled"));
        assert!(body.contains("Ignore a BRP error once"), "{body}");
        // One button per finding, not a handled/not handled pair.
        assert_eq!(
            body.matches(r#"name="handled" value="true""#).count(),
            2,
            "{body}"
        );
        assert!(!body.contains("Undo ignore"));
        // The panel leads back to the list of every finding of the group.
        assert!(body.contains(&format!(
            "/csb/examination/{stream_id}/brp-errors\">All BRP errors"
        )));
    }

    /// The committee wants a way back to the list of every finding from every
    /// candidate, so the panel stays once the findings are gone or were never
    /// there, and then says so.
    #[tokio::test]
    async fn a_candidate_without_findings_keeps_the_brp_panel() {
        let (store, list_id, person_id) = store_with_candidate();
        let stream_id = store.stream_id;
        store
            .update(CsbAction::BrpPersonChecked {
                person: person_id,
                findings: Vec::new(),
            })
            .await
            .unwrap();
        store
            .update(CsbAction::SetBrpStatus(BrpStatus::Finished))
            .await
            .unwrap();

        let body = examination_body(store, list_id, person_id).await;

        assert!(body.contains("No BRP errors found"), "{body}");
        assert!(body.contains(&format!(
            "/csb/examination/{stream_id}/brp-errors\">All BRP errors"
        )));
        assert!(!body.contains("brp-findings-table"));
        assert!(!body.contains("Check this candidate against the BRP"));
        // Nothing to ignore, so no explanation of ignoring.
        assert!(!body.contains("Ignore a BRP error once"), "{body}");
    }

    /// An unchecked candidate has no verdict yet, so the panel offers the
    /// check instead of claiming there is nothing to find.
    #[tokio::test]
    async fn an_unchecked_candidate_is_not_told_there_are_no_findings() {
        let (store, list_id, person_id) = store_with_candidate();
        let stream_id = store.stream_id;

        let body = examination_body(store, list_id, person_id).await;

        assert!(!body.contains("No BRP errors found"), "{body}");
        assert!(body.contains("Check this candidate against the BRP"));
        assert!(!body.contains("Ignore a BRP error once"), "{body}");
        assert!(body.contains(&format!(
            "/csb/examination/{stream_id}/brp-errors\">All BRP errors"
        )));
    }

    #[tokio::test]
    async fn marking_a_finding_handled_records_it_and_returns_to_the_candidate() {
        let (store, list_id, person_id) = store_with_findings().await;
        let stream_id = store.stream_id;

        let response = set_brp_finding_handled(
            CsbCandidateBrpFindingHandledPath {
                stream_id,
                list_id,
                person_id,
                index: 1,
            },
            store.clone(),
            Form(BrpFindingHandledForm { handled: true }),
        )
        .await
        .unwrap();

        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let location = response.headers()["Location"].to_str().unwrap();
        assert!(
            location.contains(&format!(
                "/csb/examination/{stream_id}/list/{list_id}/candidate/{person_id}"
            )),
            "{location}"
        );
        let data = store.snapshot();
        let findings = data.get_brp_findings_for_person(person_id);
        assert!(!findings[0].handled);
        assert!(findings[1].handled);

        let body = examination_body(store, list_id, person_id).await;
        assert!(body.contains("1 of 2 ignored"), "{body}");
        assert!(body.contains("restoration-tag-handled"));
        // The ignored finding offers, muted, to undo that; the other one to
        // ignore it.
        assert_eq!(
            body.matches(r#"name="handled" value="false" class="button xs tertiary">"#)
                .count(),
            1,
            "{body}"
        );
        assert!(body.contains("Undo ignore"), "{body}");
        assert_eq!(
            body.matches(r#"name="handled" value="true""#).count(),
            1,
            "{body}"
        );
    }

    #[tokio::test]
    async fn a_finding_that_is_no_longer_there_is_not_found() {
        let (store, list_id, person_id) = store_with_findings().await;
        let stream_id = store.stream_id;

        let result = set_brp_finding_handled(
            CsbCandidateBrpFindingHandledPath {
                stream_id,
                list_id,
                person_id,
                index: 2,
            },
            store,
            Form(BrpFindingHandledForm { handled: true }),
        )
        .await;

        assert!(matches!(result, Err(AppError::GenericNotFound)));
    }
}
