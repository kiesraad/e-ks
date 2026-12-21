use std::collections::HashSet;

use askama::Template;
use axum::{
    body::Body,
    extract::State,
    response::{IntoResponse, Response},
};
use tokio::io::{DuplexStream, duplex};
use tokio_util::io::ReaderStream;

use crate::{
    AppError, AppRequestState, Context, CsbContext, CsbMainStore, CsbStore, CsbStoreData,
    ElectionConfig, HtmlTemplate,
    core::{DownloadFileName, FileType, ModelLocale, ZipResponseWriter},
    csb::examination::{
        extractors::CsbPoliticalGroup,
        pages::{
            CsbFinishExaminationPath, CsbOmissionLetterDocxDownloadPath,
            CsbOmissionLetterDownloadPath, CsbOmissionLetterPath, CsbOmissionLettersDownloadPath,
        },
        structs::AllOmissions,
    },
    filters,
    models::{
        Pdf, csb_model_inputs::omission_letter_sections, inputs::Person,
        omission_letter::OmissionLetter,
    },
    projection::WithCorrections,
};

#[derive(Template)]
#[template(path = "csb/examination/pages/omission_letter.html")]
struct CsbOmissionLetterTemplate {
    political_group: CsbPoliticalGroup,
    recoverable_omissions: AllOmissions,
    irrecoverable_omissions: AllOmissions,
}

/// The omission letter page of one political group: the letter's downloads
/// and, read-only, every omission that goes into it.
pub async fn overview(
    _: CsbOmissionLetterPath,
    context: CsbContext,
    store: CsbStore,
) -> Result<Response, AppError> {
    let data = store.snapshot();
    let political_group = CsbPoliticalGroup::new(&store, &data);
    let (recoverable_omissions, irrecoverable_omissions) = data
        .get_all_omissions(&political_group)?
        .split_on_recoverability();

    Ok(HtmlTemplate(
        CsbOmissionLetterTemplate {
            political_group,
            recoverable_omissions,
            irrecoverable_omissions,
        },
        context,
    )
    .into_response())
}

/// Collect the store data the omission letter ("verzuimbrief") of one
/// political group needs.
fn omission_letter_model(
    data: &CsbStoreData,
    election: ElectionConfig,
) -> Result<OmissionLetter, AppError> {
    let session = election.public_session();
    let pg = data.pg(WithCorrections::All);

    Ok(OmissionLetter {
        election_name: election.formal_title(ModelLocale::Nl),
        location: session.location.to_string(),
        // The day of the examination, named in the letter ("vergadering van ...").
        date: election.document_review_date(),
        addressee: Person::from(pg.get_list_submitter().clone()),
        appellation: pg.get_appellation(),
        is_blank: pg.get_political_group().is_blank(),
        first_candidate_name: pg
            .get_first_candidate_name()
            .ok_or(AppError::IncompleteData("no first candidate"))?
            .last_name_with_prefix(),
        election_code: election.filename_slug(),
        omission_groups: omission_letter_sections(data, &election)?,
        recovery_deadline_date: election.omission_period_end_date(),
        recovery_deadline_time: election
            .omission_period_end_time()
            .strftime("%H:%M")
            .to_string(),
        recovery_address: format!(
            "het secretariaat van het centraal stembureau, {} {}, {} te {}",
            session.street_name, session.house_number, session.postal_code, session.location
        ),
        // Blank: signed by hand, as the models are.
        chair: String::new(),
        secretary: String::new(),
        // TODO: fill appendix 1 once the store counts declarations of support
        // per district; the letter drops it while empty.
        declarations_of_support: Vec::new(),
    })
}

/// The omission letter for one political group, as PDF.
pub async fn gen_omission_letter(
    _: CsbOmissionLetterDownloadPath,
    store: CsbStore,
) -> Result<Response, AppError> {
    omission_letter_model(&store.snapshot(), store.election)?
        .pdf_response()
        .await
}

/// The same letter as [`gen_omission_letter`], exported as a Word document.
pub async fn gen_omission_letter_docx(
    _: CsbOmissionLetterDocxDownloadPath,
    store: CsbStore,
) -> Result<Response, AppError> {
    omission_letter_model(&store.snapshot(), store.election)?
        .docx_response()
        .await
}

/// Every omission letter of the election, as PDF and Word, in one ZIP: the
/// letters of the groups with omissions, as the finish page lists them. The
/// archive is streamed while the letters render one at a time, so only one
/// letter is held in memory and the download starts at once.
pub async fn gen_omission_letters_zip<S: AppRequestState>(
    _: CsbOmissionLettersDownloadPath,
    main_store: CsbMainStore,
    State(state): State<S>,
) -> Result<Response, AppError> {
    let election = main_store.election;

    // Built up front, so their errors surface before the response streams.
    let mut letters = Vec::new();
    for store in state
        .csb_store_registry()
        .stores_for_election(election)
        .await?
    {
        let data = store.snapshot();
        if data.is_deleted() || data.get_omission_count() == 0 {
            continue;
        }
        letters.push(omission_letter_model(&data, election)?);
    }

    let code = election.filename_slug();
    let filename = DownloadFileName::new(&format!("Verzuimbrieven_{code}"), FileType::Zip);
    let headers = filename.attachment_headers()?;

    let (reader, writer) = duplex(64 * 1024);
    let body = Body::from_stream(ReaderStream::new(reader));

    tokio::spawn(async move {
        if let Err(err) = write_letters_zip(letters, writer).await {
            tracing::error!(error = ?err, "failed to stream omission letters zip");
        }
    });

    Ok((headers, body).into_response())
}

/// Render each letter in turn and add its PDF and Word file to the archive.
async fn write_letters_zip(
    letters: Vec<OmissionLetter>,
    writer: DuplexStream,
) -> Result<(), AppError> {
    let mut zipper = ZipResponseWriter::new(writer);
    let mut used = HashSet::new();

    for letter in letters {
        // Deduplicated on the longer `.docx` name, so the PDF shares its stem.
        let docx = unique_name(&mut used, letter.docx_filename());
        zipper
            .add_file(
                None,
                &docx.with_file_type(FileType::Pdf),
                &letter.generate_bytes().await?,
            )
            .await?;
        zipper
            .add_file(None, &docx, &letter.generate_docx_bytes().await?)
            .await?;
    }

    zipper.finish().await
}

/// Number duplicate names so the archive also extracts on case-insensitive filesystems.
fn unique_name(used: &mut HashSet<String>, name: DownloadFileName) -> DownloadFileName {
    let mut candidate = name.clone();
    let mut n = 2;
    while !used.insert(candidate.to_string().to_ascii_lowercase()) {
        candidate = name.with_suffix(&format!("_{n}"));
        n += 1;
    }
    candidate
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        structs::{candidate_lists::CandidateListId, persons::PersonId},
        test_utils::{sample_candidate_list, sample_person},
    };
    use axum::{
        body::to_bytes,
        http::{StatusCode, header},
        response::IntoResponse,
    };

    use crate::{
        AppState, CsbAction, ElectionConfig, ElectoralDistrict, PgEvent, PgStoreData, StreamId,
        structs::{
            csb::{Omission, OmissionCategory, sample_omission},
            list_designation::ListDesignation,
            list_submitters::ListSubmitterId,
            political_groups::PoliticalGroup,
        },
        test_utils::{response_body_string, sample_list_submitter, zip_entry_names},
    };

    /// The import snapshot of a group named `appellation`, with a list
    /// submitter to address the letter to.
    fn import_action(appellation: &str) -> CsbAction {
        CsbAction::Import {
            hash: [0u8; 32],
            source_stream_id: StreamId::new(),
            snapshot: Box::new(PgStoreData::from_events([
                PgEvent::UpdatePoliticalGroup(PoliticalGroup {
                    appellation: Some(appellation.parse().unwrap()),
                    list_designation: Some(ListDesignation::Standalone { registration: None }),
                    ..Default::default()
                }),
                PgEvent::UpdateListSubmitter(Box::new(sample_list_submitter(
                    ListSubmitterId::new(),
                ))),
            ])),
        }
    }

    /// Seed an imported group in the registry of `state`, optionally with an
    /// omission and a finished examination.
    /// Additionally includes one list with one candidate such that the list has a first candidate.
    async fn seed_group(
        state: &AppState,
        appellation: &str,
        finished: bool,
        with_omission: bool,
    ) -> Result<(), AppError> {
        let store = state
            .csb_store_for_stream(StreamId::new(), ElectionConfig::EK27)
            .await?
            .acting_as_test_user();

        store.update(import_action(appellation)).await?;
        if with_omission {
            sample_omission(OmissionCategory::Appellation)
                .create(&store)
                .await?;
        }

        let person_id = PersonId::new();
        store
            .update(CsbAction::PaperCorrectedUpdate(Box::new(
                PgEvent::CreatePerson(Box::new(sample_person(person_id))),
            )))
            .await?;
        let mut list = sample_candidate_list(CandidateListId::new());
        list.candidates.push(person_id);
        store
            .update(CsbAction::PaperCorrectedUpdate(Box::new(
                PgEvent::CreateCandidateList(Box::new(list)),
            )))
            .await?;

        if finished {
            store.update(CsbAction::SetFinished(true)).await?;
        }
        Ok(())
    }

    /// An imported group with an appellation and a list submitter to address.
    /// Additionally includes one list with one candidate such that the list has a first candidate.
    async fn store_with_group() -> CsbStore {
        let store = CsbStore::new_for_test();
        store
            .update(import_action("Kiesraad Demo"))
            .await
            .expect("import the political group");
        let person_id = PersonId::new();
        store.add_person(sample_person(person_id));
        let mut list = sample_candidate_list(CandidateListId::new());
        list.candidates.push(person_id);
        store.add_candidate_list(list);
        store
    }

    #[tokio::test]
    async fn gen_omission_letter_returns_a_pdf_named_after_the_group() -> Result<(), AppError> {
        let store = store_with_group().await;
        sample_omission(OmissionCategory::Appellation)
            .create(&store)
            .await?;
        sample_omission(OmissionCategory::DeclarationsOfSupport(vec![
            ElectoralDistrict::Bonaire,
        ]))
        .create(&store)
        .await?;

        let response = gen_omission_letter(
            CsbOmissionLetterDownloadPath {
                stream_id: store.stream_id,
            },
            store,
        )
        .await?
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers().clone();
        assert_eq!(
            headers.get(header::CONTENT_TYPE).expect("content type"),
            "application/pdf"
        );
        assert_eq!(
            headers
                .get(header::CONTENT_DISPOSITION)
                .expect("content disposition"),
            "attachment; filename=\"Verzuimbrief_Kiesraad_Demo_EK27.pdf\""
        );
        assert_eq!(
            headers.get(header::CACHE_CONTROL).expect("cache control"),
            "no-store, no-cache, must-revalidate, max-age=0"
        );

        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read body");
        assert!(body.starts_with(b"%PDF"), "body is not a PDF");

        Ok(())
    }

    #[tokio::test]
    async fn gen_omission_letter_docx_returns_a_word_document() -> Result<(), AppError> {
        let store = store_with_group().await;
        sample_omission(OmissionCategory::Appellation)
            .create(&store)
            .await?;

        let response = gen_omission_letter_docx(
            CsbOmissionLetterDocxDownloadPath {
                stream_id: store.stream_id,
            },
            store,
        )
        .await?
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers().clone();
        assert_eq!(
            headers.get(header::CONTENT_TYPE).expect("content type"),
            FileType::Docx.content_type()
        );
        assert_eq!(
            headers
                .get(header::CONTENT_DISPOSITION)
                .expect("content disposition"),
            "attachment; filename=\"Verzuimbrief_Kiesraad_Demo_EK27.docx\""
        );

        // A .docx is a ZIP archive.
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read body");
        assert!(body.starts_with(b"PK"), "body is not a ZIP archive");

        Ok(())
    }

    /// The page lists every omission read-only and links both downloads.
    #[tokio::test]
    async fn overview_lists_the_omissions_and_links_the_downloads() -> Result<(), AppError> {
        let store = store_with_group().await;
        store.add_candidate_list_in(&[ElectoralDistrict::Groningen, ElectoralDistrict::Fryslan]);
        let stream_id = store.stream_id;
        Omission::new(
            OmissionCategory::Appellation,
            "Deposit missing".parse().unwrap(),
            "The deposit has not been paid.".parse().unwrap(),
            Some("Pay the deposit at the secretariat.".parse().unwrap()),
        )
        .create(&store)
        .await?;
        Omission::new(
            OmissionCategory::DeclarationsOfSupport(vec![
                ElectoralDistrict::Groningen,
                ElectoralDistrict::Fryslan,
            ]),
            "Declarations of support missing".parse().unwrap(),
            "Too few declarations of support were handed in."
                .parse()
                .unwrap(),
            None,
        )
        .create(&store)
        .await?;

        let response = overview(
            CsbOmissionLetterPath { stream_id },
            CsbContext::new_test(),
            store,
        )
        .await?
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_body_string(response).await;

        assert!(body.contains("Kiesraad Demo"));
        assert!(body.contains(&format!(
            r#"href="/csb/examination/{stream_id}/verzuimbrief.pdf""#
        )));
        assert!(body.contains(&format!(
            r#"href="/csb/examination/{stream_id}/verzuimbrief.docx""#
        )));
        assert!(body.contains(r#"href="/csb/examination/finish""#));

        // Both omissions, with the districts the second one applies to and
        // the letter note of the first; the second has none.
        assert!(body.contains("Deposit missing"));
        assert!(body.contains("The deposit has not been paid."));
        assert!(body.contains("Pay the deposit at the secretariat."));
        assert_eq!(body.matches("Note in omission letter").count(), 1);
        assert!(body.contains("Declarations of support missing"));
        assert!(body.contains("1. Groningen"));
        assert!(body.contains("2. Frysl"));
        assert!(!body.contains("Utrecht"));

        // Read-only: no recovery decisions and no omission editing overlays.
        assert!(!body.contains(r#"value="recovered""#));
        assert!(!body.contains("omission-status-control"));
        assert!(!body.contains("/overview?"));

        Ok(())
    }

    #[tokio::test]
    async fn overview_renders_empty_state_without_omissions() -> Result<(), AppError> {
        let store = store_with_group().await;
        let stream_id = store.stream_id;

        let response = overview(
            CsbOmissionLetterPath { stream_id },
            CsbContext::new_test(),
            store,
        )
        .await?
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_body_string(response).await;
        assert!(body.contains("No omissions have been added yet."));

        Ok(())
    }

    /// The archive holds the PDF and Word letter of every group with
    /// omissions, whether or not its examination is finished, and nothing of
    /// the groups without omissions; equal names are numbered.
    #[tokio::test]
    async fn gen_omission_letters_zip_streams_a_letter_per_group_with_omissions()
    -> Result<(), AppError> {
        let state = AppState::new_for_tests().await;
        seed_group(&state, "Kiesraad Demo", true, true).await?;
        seed_group(&state, "Kiesraad Demo", true, true).await?;
        seed_group(&state, "Nog Bezig", false, true).await?;
        seed_group(&state, "Zonder Verzuim", true, false).await?;

        let response = gen_omission_letters_zip(
            CsbOmissionLettersDownloadPath,
            CsbMainStore::new_for_test(),
            State(state),
        )
        .await?
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers().clone();
        assert_eq!(
            headers.get(header::CONTENT_TYPE).expect("content type"),
            "application/zip"
        );
        assert_eq!(
            headers
                .get(header::CONTENT_DISPOSITION)
                .expect("content disposition"),
            "attachment; filename=\"Verzuimbrieven_EK27.zip\""
        );

        let mut names = zip_entry_names(response).await;
        names.sort();
        assert_eq!(
            names,
            [
                "Verzuimbrief_Kiesraad_Demo_EK27.docx",
                "Verzuimbrief_Kiesraad_Demo_EK27.pdf",
                "Verzuimbrief_Kiesraad_Demo_EK27_2.docx",
                "Verzuimbrief_Kiesraad_Demo_EK27_2.pdf",
                "Verzuimbrief_Nog_Bezig_EK27.docx",
                "Verzuimbrief_Nog_Bezig_EK27.pdf",
            ]
        );

        Ok(())
    }

    /// Without omissions the letter reports that none were found.
    #[tokio::test]
    async fn gen_omission_letter_renders_without_omissions() -> Result<(), AppError> {
        let store = store_with_group().await;

        let response = gen_omission_letter(
            CsbOmissionLetterDownloadPath {
                stream_id: store.stream_id,
            },
            store,
        )
        .await?
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read body");
        assert!(body.starts_with(b"%PDF"), "body is not a PDF");

        Ok(())
    }

    #[test]
    fn unique_name_preserves_case_when_numbering_duplicates() {
        let mut used = HashSet::new();
        unique_name(&mut used, DownloadFileName::new("Demo", FileType::Docx));
        let second = unique_name(&mut used, DownloadFileName::new("DEMO", FileType::Docx));
        assert_eq!(second.to_string(), "DEMO_2.docx");
    }

    /// A suffix survives a name at the length limit, so deduplication ends.
    #[test]
    fn unique_name_keeps_its_suffix_at_the_length_limit() {
        let mut used = HashSet::new();
        let long = DownloadFileName::new(&"a".repeat(200), FileType::Docx);

        let first = unique_name(&mut used, long.clone());
        let second = unique_name(&mut used, long.clone());

        assert_eq!(first, long);
        assert_ne!(second, first);
        let pdf = second.with_file_type(FileType::Pdf).to_string();
        let second = second.to_string();
        assert!(second.ends_with("a_2.docx"));
        assert_eq!(second.chars().count(), 100);
        assert_eq!(pdf.strip_suffix(".pdf"), second.strip_suffix(".docx"));
    }
}
