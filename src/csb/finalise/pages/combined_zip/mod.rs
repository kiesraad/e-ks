use axum::{
    body::Body,
    extract::State,
    response::{IntoResponse, Response},
};
use eml_nl::utils::ElectionId;
use tokio::io::{AsyncWrite, duplex};
use tokio_util::io::ReaderStream;

use crate::{
    AppError, AppRequestState, CsbMainStore,
    core::{DownloadFileName, FileType, ZipResponseWriter},
    csb::finalise::{
        pages::{
            combined_zip::{
                candidate_list_overview::candidate_list_overview_model,
                candidate_list_per_district::candidate_list_per_district_model,
                candidate_list_publication::candidate_list_publication_model,
                eml::{eml_hash, eml110a_files, eml230_files},
            },
            i4::i4_model,
        },
        paths::CsbFinalZipDownloadPath,
    },
    models::{Pdf, i4::I4Status},
};

mod candidate_list_overview;
mod candidate_list_per_district;
mod candidate_list_publication;
mod eml;

type Files = Vec<(DownloadFileName, Vec<u8>)>;

/// All finalisation documents in one ZIP available on the CSB finalise page
pub async fn download_final_zip<S: AppRequestState>(
    _: CsbFinalZipDownloadPath,
    main_store: CsbMainStore,
    State(state): State<S>,
) -> Result<Response, AppError> {
    let files = final_files(&main_store, &state).await?;
    let filename = DownloadFileName::new(
        &format!(
            "Afronding_Kandidaatstellen_{}",
            main_store.election.filename_slug()
        ),
        FileType::Zip,
    );

    zip_response(&filename, files)
}

/// The filenames of the final documents, along with the raw bytes that represent them
async fn final_files<S: AppRequestState>(
    main_store: &CsbMainStore,
    state: &S,
) -> Result<Files, AppError> {
    let election_id = ElectionId::try_from(main_store.election)?;

    let (eml230bs, eml230c) = eml230_files(state.csb_store_registry(), main_store).await?;
    let mut lists_per_district = Vec::new();
    for model in candidate_list_per_district_model(main_store, state, &eml230bs).await? {
        lists_per_district.extend(pdf_and_docx(&model).await?);
    }
    // The I 4 carries the hash of the EML 230c
    let i4_hash = eml230c.first().map(|(_, eml)| eml_hash(eml));

    let mut files = vec![
        (
            DownloadFileName::new(
                "Overzicht_Kandidatenlijsten_per_kieskring_voor_Drukker",
                FileType::Zip,
            ),
            zip(&lists_per_district).await?,
        ),
        (
            DownloadFileName::new(
                &format!("Kandidatenlijsten_{}_voor_Drukker", election_id.value()),
                FileType::Zip,
            ),
            zip(&eml230bs).await?,
        ),
        (
            DownloadFileName::new(
                &format!("Totaallijsten_{}", election_id.value()),
                FileType::Zip,
            ),
            zip(&eml230c).await?,
        ),
        (
            DownloadFileName::new(
                &format!("Verkiezingsdefinitie_{}", election_id.value()),
                FileType::Zip,
            ),
            zip(&eml110a_files(main_store)?).await?,
        ),
    ];

    files.extend(pdf_and_docx(&candidate_list_publication_model(main_store, state).await?).await?);
    files.extend(pdf_and_docx(&candidate_list_overview_model(main_store, state).await?).await?);
    files
        .extend(pdf_and_docx(&i4_model(main_store, state, I4Status::Final(i4_hash)).await?).await?);

    Ok(files)
}

/// `model` rendered as PDF and as Word document
async fn pdf_and_docx(model: &impl Pdf) -> Result<[(DownloadFileName, Vec<u8>); 2], AppError> {
    Ok([
        (model.filename(), model.generate_bytes().await?),
        (model.docx_filename(), model.generate_docx_bytes().await?),
    ])
}

fn zip_response(filename: &DownloadFileName, files: Files) -> Result<Response, AppError> {
    let headers = filename.attachment_headers()?;

    let (reader, writer) = duplex(64 * 1024);
    tokio::spawn(async move {
        if let Err(err) = write_zip(&files, writer).await {
            tracing::error!(error = ?err, "failed to stream ZIP");
        }
    });

    Ok((headers, Body::from_stream(ReaderStream::new(reader))).into_response())
}

async fn zip(files: &Files) -> Result<Vec<u8>, AppError> {
    let mut buffer = Vec::new();
    write_zip(files, &mut buffer).await?;

    Ok(buffer)
}

async fn write_zip(
    files: &[(DownloadFileName, Vec<u8>)],
    writer: impl AsyncWrite + Unpin,
) -> Result<(), AppError> {
    let mut zipper = ZipResponseWriter::new(writer);
    for (name, bytes) in files {
        zipper.add_file(None, name, bytes).await?;
    }

    zipper.finish().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{StatusCode, header};
    use std::collections::BTreeSet;

    use crate::{
        AppState, ElectionConfig, ElectoralDistrict, StreamId,
        structs::{candidate_lists::CandidateList, persons::PersonId},
        test_utils::{
            sample_person, sample_political_group_named, seed_csb_group, zip_entry, zip_entry_names,
        },
    };

    /// Import a group named `appellation` with one candidate on a list in
    /// Groningen and Drenthe.
    async fn seed_group(state: &AppState, appellation: &str) -> StreamId {
        let candidate = sample_person(PersonId::new());
        let list = CandidateList {
            electoral_districts: BTreeSet::from([
                ElectoralDistrict::Groningen,
                ElectoralDistrict::Drenthe,
            ]),
            candidates: vec![candidate.id],
            ..Default::default()
        };
        seed_csb_group(
            state,
            ElectionConfig::EK27,
            sample_political_group_named(appellation),
            vec![candidate],
            vec![list],
        )
        .await
        .stream_id
    }

    /// The entry names of the ZIP archive `bytes`, sorted.
    async fn entry_names(bytes: Vec<u8>) -> Vec<String> {
        let mut names = zip_entry_names(Response::new(Body::from(bytes))).await;
        names.sort();
        names
    }

    #[tokio::test]
    async fn download_final_zip_streams_every_document() -> Result<(), AppError> {
        let state = AppState::new_for_tests().await;
        seed_group(&state, "Eerste").await;
        seed_group(&state, "Tweede").await;

        let response = download_final_zip(
            CsbFinalZipDownloadPath,
            CsbMainStore::new_for_test(),
            State(state),
        )
        .await?;

        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        assert_eq!(
            headers.get(header::CONTENT_TYPE).expect("content type"),
            "application/zip"
        );
        assert_eq!(
            headers
                .get(header::CONTENT_DISPOSITION)
                .expect("content disposition"),
            "attachment; filename=\"Afronding_Kandidaatstellen_ek27.zip\""
        );
        let mut names = zip_entry_names(response).await;
        names.sort();
        assert_eq!(
            names,
            [
                "Kandidatenlijsten_EK2027_voor_Drukker.zip",
                "Model_I4_Proces_Verbaal.docx",
                "Model_I4_Proces_Verbaal.pdf",
                "Overzicht_Kandidatenlijsten.docx",
                "Overzicht_Kandidatenlijsten.pdf",
                "Overzicht_Kandidatenlijsten_per_kieskring_voor_Drukker.zip",
                "Publicatie_Kandidatenlijsten.docx",
                "Publicatie_Kandidatenlijsten.pdf",
                "Totaallijsten_EK2027.zip",
                "Verkiezingsdefinitie_EK2027.zip"
            ]
        );

        Ok(())
    }

    /// The footer text of the Word document `docx`.
    async fn docx_footer(docx: &[u8]) -> String {
        String::from_utf8(zip_entry(docx, "word/footer1.xml").await).expect("utf-8 footer")
    }

    /// The final I 4 carries the hash of the EML 230c and each district's
    /// candidate lists the hash of its own EML 230b, as OSV asks for them on
    /// import.
    #[tokio::test]
    async fn documents_carry_the_hash_of_their_eml() -> Result<(), AppError> {
        let state = AppState::new_for_tests().await;
        seed_group(&state, "Eerste").await;

        let files = final_files(&CsbMainStore::new_for_test(), &state).await?;
        let file = |name: &str| {
            files
                .iter()
                .find(|(file_name, _)| file_name.to_string() == name)
                .map(|(_, bytes)| bytes.as_slice())
                .unwrap_or_else(|| panic!("no file {name}"))
        };

        let eml230c = zip_entry(
            file("Totaallijsten_EK2027.zip"),
            "Totaallijsten_EK2027.eml.xml",
        )
        .await;
        let eml110a = zip_entry(
            file("Verkiezingsdefinitie_EK2027.zip"),
            "Verkiezingsdefinitie_EK2027.eml.xml",
        )
        .await;
        let i4_footer = docx_footer(file("Model_I4_Proces_Verbaal.docx")).await;
        assert!(i4_footer.contains(&eml_hash(&eml230c)));
        assert!(!i4_footer.contains(&eml_hash(&eml110a)));

        let eml230b = zip_entry(
            file("Kandidatenlijsten_EK2027_voor_Drukker.zip"),
            "Kandidatenlijsten_EK2027_Groningen.eml.xml",
        )
        .await;
        let lists = file("Overzicht_Kandidatenlijsten_per_kieskring_voor_Drukker.zip");
        let groningen = zip_entry(lists, "Kandidatenlijsten_EK2027_Groningen.docx").await;
        assert!(docx_footer(&groningen).await.contains(&eml_hash(&eml230b)));

        // Fryslân has no lists, so no 230b to hash
        let fryslan = zip_entry(lists, "Kandidatenlijsten_EK2027_Fryslan.docx").await;
        assert!(!docx_footer(&fryslan).await.contains("Hash"));

        Ok(())
    }

    /// Every document in the final ZIP records the list order when none was
    /// recorded yet; together they record it once.
    #[tokio::test]
    async fn final_files_record_the_list_order_once() -> Result<(), AppError> {
        let state = AppState::new_for_tests().await;
        let first = seed_group(&state, "Eerste").await;
        let second = seed_group(&state, "Tweede").await;
        let main_store = CsbMainStore::new_for_test();

        final_files(&main_store, &state).await?;
        assert_eq!(main_store.list_order_events(), 1);
        let mut recorded = main_store.list_order();
        recorded.sort();
        let mut expected = vec![first, second];
        expected.sort();
        assert_eq!(recorded, expected);

        final_files(&main_store, &state).await?;
        assert_eq!(main_store.list_order_events(), 1);

        Ok(())
    }

    #[tokio::test]
    async fn zip_contains_every_file() -> Result<(), AppError> {
        let files = vec![
            (DownloadFileName::new("a", FileType::Text), b"a".to_vec()),
            (DownloadFileName::new("b", FileType::Text), b"b".to_vec()),
        ];

        assert_eq!(entry_names(zip(&files).await?).await, ["a.txt", "b.txt"]);

        Ok(())
    }

    #[tokio::test]
    async fn zip_of_no_files_is_an_empty_archive() -> Result<(), AppError> {
        assert!(
            entry_names(zip(&Vec::with_capacity(0)).await?)
                .await
                .is_empty()
        );

        Ok(())
    }
}
