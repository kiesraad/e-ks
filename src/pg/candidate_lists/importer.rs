use std::collections::BTreeSet;

use axum::body::Bytes;
use eml_nl::{
    documents::{EML, nomination::NominationData},
    io::{EMLDocument, EMLParsingMode, EMLRead},
};

use crate::{
    AppError, ElectionConfig, ElectoralDistrict, Locale, PgEvent, PgStore,
    candidate_lists::{CSV_HEADERS, CandidateRecord, CandidateRecordCsv},
    core::{Csv, CsvError, translated_field_name},
    form::{FieldErrors, ValidationError},
    structs::{
        candidate_lists::CandidateList,
        persons::{IdentityMatch, Person, PersonId},
    },
    trans,
};

#[derive(Debug)]
pub(crate) enum ImportCandidateListError {
    App(AppError),
    Messages(Vec<String>),
}

impl From<AppError> for ImportCandidateListError {
    fn from(error: AppError) -> Self {
        Self::App(error)
    }
}

#[derive(Clone)]
struct PreparedPerson {
    person: Person,
    exists: bool,
}

struct ParsedList {
    records: Vec<CandidateRecord>,
    location: RecordLocation,
    electoral_districts: Option<BTreeSet<ElectoralDistrict>>,
}

/// Most rows an import reads where the candidate limit is lifted (paper
/// corrections), so a multi-megabyte upload of near-empty rows is never
/// deserialised in full.
const MAX_IMPORT_RECORDS: usize = 1_000;

/// Where a failing record sits in the uploaded file. A CSV row is reported by
/// its line (the header takes line 1), an EML candidate by its position in the
/// nomination.
#[derive(Clone, Copy)]
enum RecordLocation {
    CsvLine,
    EmlPosition,
}

impl RecordLocation {
    /// Translate one field error for the record with the given zero-based index.
    fn message(self, index: usize, field_name: String, message: String, locale: Locale) -> String {
        match self {
            RecordLocation::CsvLine => CsvError::ParseError {
                line_number: index + 2,
                field_name,
                message,
            }
            .message(locale),
            RecordLocation::EmlPosition => trans!(
                "candidate_list.import_errors.eml.parse_error",
                locale,
                index + 1,
                translated_field_name(&field_name, locale),
                message
            ),
        }
    }
}

pub(crate) async fn import_candidate_list_csv(
    list: &mut CandidateList,
    store: &PgStore,
    csv_data: Bytes,
    locale: Locale,
    file_name: String,
    file_size: usize,
) -> Result<ImportOutcome, ImportCandidateListError> {
    let limit = store.candidate_limit().min(MAX_IMPORT_RECORDS);

    // One row past the limit is enough to tell the list was cut off; parsing
    // is CPU-bound, so it runs off the async workers.
    let (ignored_columns, records) = tokio::task::spawn_blocking(move || {
        let ignored_columns = ensure_expected_headers(&csv_data, locale)?;
        let records = parse_records(&csv_data, limit + 1, locale)?;
        Ok::<_, ImportCandidateListError>((ignored_columns, records))
    })
    .await
    .map_err(|_| AppError::InternalServerError)??;

    let mut outcome = import_records(
        list,
        store,
        ParsedList {
            records,
            location: RecordLocation::CsvLine,
            electoral_districts: None,
        },
        locale,
        file_name,
        file_size,
    )
    .await?;
    outcome.ignored_columns = ignored_columns;

    Ok(outcome)
}

/// Import the candidates and districts of an EML 2.10 nomination together.
pub(crate) async fn import_candidate_list_eml(
    list: &mut CandidateList,
    store: &PgStore,
    eml_data: Bytes,
    locale: Locale,
    file_name: String,
    file_size: usize,
) -> Result<ImportOutcome, ImportCandidateListError> {
    let limit = store.candidate_limit().min(MAX_IMPORT_RECORDS);
    let election = store.election;
    let parsed = tokio::task::spawn_blocking(move || {
        parse_eml_records(&eml_data, limit + 1, election, locale)
    })
    .await
    .map_err(|_| AppError::InternalServerError)??;

    import_records(list, store, parsed, locale, file_name, file_size).await
}

/// Validate the parsed records and store them as the list's candidates.
async fn import_records(
    list: &mut CandidateList,
    store: &PgStore,
    mut parsed: ParsedList,
    locale: Locale,
    file_name: String,
    file_size: usize,
) -> Result<ImportOutcome, ImportCandidateListError> {
    let limit = store.candidate_limit().min(MAX_IMPORT_RECORDS);
    let capped = parsed.records.len() > limit;
    parsed.records.truncate(limit);

    let persons = collect_persons(
        parsed.records,
        store
            .snapshot()
            .get_persons()
            .into_iter()
            .cloned()
            .collect(),
        parsed.location,
        locale,
    )?;
    emit_import_event(
        list,
        store,
        persons,
        parsed.electoral_districts,
        file_name,
        file_size,
    )
    .await?;

    Ok(ImportOutcome {
        capped,
        ignored_columns: Vec::new(),
    })
}

/// Information about a successful import that the caller surfaces to the user.
#[derive(Debug)]
pub(crate) struct ImportOutcome {
    /// The number of candidates in the file exceeded the store's candidate
    /// limit and the list was truncated to that maximum.
    pub capped: bool,
    /// Column names the importer did not recognise; their data was skipped.
    pub ignored_columns: Vec<String>,
}

impl ImportOutcome {
    pub fn has_warnings(&self) -> bool {
        self.capped || !self.ignored_columns.is_empty()
    }
}

/// Columns every import needs; any other known column may be left out and
/// columns may appear in any order.
const REQUIRED_HEADERS: [&str; 2] = ["voorletters", "achternaam"];

/// Returns the unknown columns the import will skip, or the header problems
/// that stop it.
fn ensure_expected_headers(
    data: &[u8],
    locale: Locale,
) -> Result<Vec<String>, ImportCandidateListError> {
    let check = check_headers(&read_headers(data), locale);
    if check.errors.is_empty() {
        Ok(check.ignored_columns)
    } else {
        Err(ImportCandidateListError::Messages(check.errors))
    }
}

#[derive(Debug, Default, PartialEq)]
struct HeaderCheck {
    errors: Vec<String>,
    ignored_columns: Vec<String>,
}

/// Column names of the first line, already normalised by the reader.
fn read_headers(data: &[u8]) -> Vec<String> {
    let Ok(mut reader) = crate::core::reader_from_bytes(data) else {
        return Vec::new();
    };
    match reader.headers() {
        Ok(headers) => headers.iter().map(str::to_string).collect(),
        Err(_) => Vec::new(),
    }
}

/// Duplicate and missing required columns are errors, unknown columns a
/// warning. No known column at all means there is no header row.
fn check_headers(headers: &[String], locale: Locale) -> HeaderCheck {
    let is_known = |name: &str| CSV_HEADERS.contains(&name);
    let names = headers
        .iter()
        .map(String::as_str)
        .filter(|name| !name.is_empty());

    if !names.clone().any(is_known) {
        return HeaderCheck {
            errors: vec![trans!(
                "candidate_list.import_errors.invalid_headers",
                locale
            )],
            ..Default::default()
        };
    }

    let mut errors = Vec::new();

    let mut seen = BTreeSet::new();
    let duplicates: BTreeSet<&str> = names.clone().filter(|name| !seen.insert(*name)).collect();
    if !duplicates.is_empty() {
        errors.push(trans!(
            "candidate_list.import_errors.duplicate_columns",
            locale,
            quoted_list(&duplicates)
        ));
    }

    let missing: BTreeSet<&str> = REQUIRED_HEADERS
        .into_iter()
        .filter(|required| !seen.contains(required))
        .collect();
    if !missing.is_empty() {
        errors.push(trans!(
            "candidate_list.import_errors.missing_columns",
            locale,
            quoted_list(&missing)
        ));
    }

    let ignored_columns = seen
        .into_iter()
        .filter(|name| !is_known(name))
        .map(str::to_string)
        .collect();

    HeaderCheck {
        errors,
        ignored_columns,
    }
}

fn quoted_list(names: &BTreeSet<&str>) -> String {
    names
        .iter()
        .map(|name| format!("'{name}'"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn parse_records(
    data: &[u8],
    max_records: usize,
    locale: Locale,
) -> Result<Vec<CandidateRecord>, ImportCandidateListError> {
    Csv::<CandidateRecordCsv>::from_bytes(data, max_records)
        .map(|records| records.into_iter().map(CandidateRecord::from).collect())
        .map_err(|errors| ImportCandidateListError::Messages(csv_error_messages(errors, locale)))
}

/// Read the candidates and districts from an EML 2.10 nomination document.
///
/// Values the EML reader cannot parse (a malformed date, say) are kept as raw
/// strings by [`EMLParsingMode::StrictFallback`], so they end up as ordinary
/// field errors on the candidate they belong to instead of failing the whole
/// upload with an XML-level message.
fn parse_eml_records(
    data: &[u8],
    max_records: usize,
    election: ElectionConfig,
    locale: Locale,
) -> Result<ParsedList, ImportCandidateListError> {
    let xml = std::str::from_utf8(data)
        .map_err(|_| {
            eml_error(trans!(
                "candidate_list.import_errors.eml.invalid_encoding",
                locale
            ))
        })?
        .trim_start_matches('\u{feff}');

    let document = EML::parse_eml(xml, EMLParsingMode::StrictFallback)
        .ok()
        .map_err(|error| {
            eml_error(trans!(
                "candidate_list.import_errors.eml.invalid_xml",
                locale,
                error
            ))
        })?;

    let nomination = document.as_nomination_doc().ok_or_else(|| {
        eml_error(trans!(
            "candidate_list.import_errors.eml.not_a_nomination",
            locale,
            document.document_eml_id()
        ))
    })?;

    let data = &nomination.nomination_data;
    let records = data
        .affiliation
        .candidates
        .iter()
        .take(max_records)
        .map(CandidateRecord::from)
        .collect();
    Ok(ParsedList {
        records,
        location: RecordLocation::EmlPosition,
        electoral_districts: eml_districts(data, election, locale)?,
    })
}

fn eml_districts(
    data: &NominationData,
    election: ElectionConfig,
    locale: Locale,
) -> Result<Option<BTreeSet<ElectoralDistrict>>, ImportCandidateListError> {
    // ListData carries the full set. The nomination identifier may only name the first district.
    let contests = &data.affiliation.list_data.contests;
    let ids = contests
        .iter()
        .map(|contest| &contest.id)
        .chain(contests.is_empty().then_some(&data.contest_identifier.id));
    let districts = election.electoral_districts();
    let mut selected = BTreeSet::new();
    for id in ids {
        let id = id.raw();
        match id.as_ref() {
            "geen" if contests.len() <= 1 => return Ok(None),
            "alle" if contests.len() <= 1 => return Ok(Some(districts.iter().copied().collect())),
            _ => {}
        }
        let district = districts
            .iter()
            .find(|district| district.region_number().to_string() == id)
            .ok_or_else(|| {
                eml_error(trans!(
                    "candidate_list.import_errors.eml.invalid_district",
                    locale,
                    id
                ))
            })?;
        selected.insert(*district);
    }
    Ok(Some(selected))
}

fn eml_error(message: String) -> ImportCandidateListError {
    ImportCandidateListError::Messages(vec![message])
}

fn csv_error_messages(errors: Vec<CsvError>, locale: Locale) -> Vec<String> {
    errors
        .into_iter()
        .map(|error| error.message(locale))
        .collect()
}

fn collect_persons(
    records: Vec<CandidateRecord>,
    existing_persons: Vec<Person>,
    location: RecordLocation,
    locale: Locale,
) -> Result<Vec<PreparedPerson>, ImportCandidateListError> {
    let mut prepared_people = Vec::new();
    let mut errors = Vec::new();

    for (index, record) in records.into_iter().enumerate() {
        match validate_record(record, index, location, locale) {
            Ok(person) if is_prepared(&person, &prepared_people) => {
                errors.extend(duplicate_messages(&person, index, location, locale));
            }
            Ok(person) => prepared_people.push(prepare_person(person, &existing_persons)),
            Err(ImportCandidateListError::Messages(messages)) => errors.extend(messages),
            Err(error) => return Err(error),
        }
    }

    if errors.is_empty() {
        Ok(prepared_people)
    } else {
        Err(ImportCandidateListError::Messages(errors))
    }
}

fn validate_record(
    record: CandidateRecord,
    index: usize,
    location: RecordLocation,
    locale: Locale,
) -> Result<Person, ImportCandidateListError> {
    record
        .validate_create()
        .map(refresh_bag_checks)
        .map_err(|error| {
            ImportCandidateListError::Messages(field_error_messages(
                index,
                error.errors(),
                location,
                locale,
            ))
        })
}

/// Imported addresses bypass the address forms, so refresh their BAG flags here.
fn refresh_bag_checks(mut person: Person) -> Person {
    person.address.update_is_known_in_bag();
    if let Some(representative) = &mut person.representative {
        representative.address.update_is_known_in_bag();
    }
    person
}

fn is_prepared(person: &Person, prepared_people: &[PreparedPerson]) -> bool {
    prepared_people
        .iter()
        .any(|prepared| same_import_identity(person, &prepared.person))
}

/// Same errors as the person form gives for a duplicate.
fn duplicate_messages(
    person: &Person,
    index: usize,
    location: RecordLocation,
    locale: Locale,
) -> Vec<String> {
    let error = if person.personal_data.bsn().is_some() {
        ("bsn".to_string(), ValidationError::BsnAlreadyExists)
    } else {
        ("achternaam".to_string(), ValidationError::NameAlreadyExists)
    };
    field_error_messages(index, vec![error], location, locale)
}

fn same_import_identity(person: &Person, existing_person: &Person) -> bool {
    person.identity_match(existing_person) == IdentityMatch::Same
}

fn find_matching_person<'a>(person: &Person, existing_persons: &'a [Person]) -> Option<&'a Person> {
    existing_persons
        .iter()
        .find(|existing_person| same_import_identity(person, existing_person))
}

fn prepare_person(person: Person, existing_persons: &[Person]) -> PreparedPerson {
    match find_matching_person(&person, existing_persons) {
        Some(existing_person) => PreparedPerson {
            person: Person {
                id: existing_person.id,
                ..person
            },
            exists: true,
        },
        None => PreparedPerson {
            person: Person {
                id: PersonId::new(),
                ..person
            },
            exists: false,
        },
    }
}

fn field_error_messages(
    index: usize,
    errors: FieldErrors,
    location: RecordLocation,
    locale: Locale,
) -> Vec<String> {
    errors
        .into_iter()
        .map(|(field_name, error)| {
            location.message(index, field_name, error.message(locale), locale)
        })
        .collect()
}

async fn emit_import_event(
    list: &mut CandidateList,
    store: &PgStore,
    persons: Vec<PreparedPerson>,
    electoral_districts: Option<BTreeSet<ElectoralDistrict>>,
    file_name: String,
    file_size: usize,
) -> Result<(), ImportCandidateListError> {
    let candidates = persons.iter().map(|p| p.person.id).collect::<Vec<_>>();

    let mut created_persons = Vec::new();
    let mut updated_persons = Vec::new();
    for prepared in persons {
        if prepared.exists {
            updated_persons.push(prepared.person);
        } else {
            created_persons.push(prepared.person);
        }
    }

    store
        .update(PgEvent::ImportCandidates(Box::new(
            crate::projection::CandidateImport {
                list_id: list.id,
                file_name,
                file_size,
                created_persons,
                updated_persons,
                candidates,
                electoral_districts,
            },
        )))
        .await?;

    *list = store.snapshot().get_candidate_list(list.id).cloned()?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::{
        MAX_CANDIDATES,
        structs::{
            candidate_lists::CandidateListId, common::BsnOrNoneConfirmed, persons::PersonId,
        },
        test_utils::{sample_candidate_list, sample_person, sample_person_with},
    };

    #[tokio::test]
    async fn reuses_existing_person() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let list_id = CandidateListId::new();
        let mut list = sample_candidate_list(list_id);
        let existing_person = sample_person(PersonId::new());

        existing_person.create(&store).await?;
        list.create(&store).await?;

        import_candidate_list_csv(
            &mut list,
            &store,
            Bytes::from(valid_csv()),
            Locale::En,
            "test.csv".to_string(),
            0,
        )
        .await
        .expect("import should succeed");

        assert_eq!(store.snapshot().get_person_count(), 1);
        assert_eq!(
            store.snapshot().get_candidate_list(list_id)?.candidates,
            vec![existing_person.id]
        );
        assert_eq!(
            store
                .snapshot()
                .get_person(existing_person.id)?
                .name
                .first_name
                .as_deref()
                .map(ToString::to_string),
            Some("Henk".to_string())
        );

        Ok(())
    }

    #[tokio::test]
    async fn reuses_no_bsn_match_by_name_and_date_of_birth() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let list_id = CandidateListId::new();
        let mut list = sample_candidate_list(list_id);
        let mut existing_person =
            sample_person_with(PersonId::new(), Some("Hendrik"), "Jansen", None, "H.A.H.A.");
        existing_person.personal_data.bsn = None;

        existing_person.create(&store).await?;
        list.create(&store).await?;

        import_candidate_list_csv(
            &mut list,
            &store,
            Bytes::from(no_bsn_csv_with_different_first_name()),
            Locale::En,
            "test.csv".to_string(),
            0,
        )
        .await
        .expect("import should succeed");

        assert_eq!(store.snapshot().get_person_count(), 1);
        assert_eq!(
            store.snapshot().get_candidate_list(list_id)?.candidates,
            vec![existing_person.id]
        );

        Ok(())
    }

    #[tokio::test]
    async fn does_not_reuse_no_bsn_match_with_other_date_of_birth() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let list_id = CandidateListId::new();
        let mut list = sample_candidate_list(list_id);
        let mut existing_person =
            sample_person_with(PersonId::new(), Some("Hendrik"), "Jansen", None, "H.A.H.A.");
        existing_person.personal_data.bsn = None;
        existing_person.personal_data.date_of_birth = Some("02-02-1990".parse().expect("date"));

        existing_person.create(&store).await?;
        list.create(&store).await?;

        import_candidate_list_csv(
            &mut list,
            &store,
            Bytes::from(no_bsn_csv_with_different_first_name()),
            Locale::En,
            "test.csv".to_string(),
            0,
        )
        .await
        .expect("import should succeed");

        let data = store.snapshot();
        let candidates = &data.get_candidate_list(list_id)?.candidates;
        assert_eq!(data.get_person_count(), 2);
        assert_eq!(candidates.len(), 1);
        assert_ne!(candidates[0], existing_person.id);

        Ok(())
    }

    #[tokio::test]
    async fn does_not_reuse_bsn_match_for_no_bsn_import() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let list_id = CandidateListId::new();
        let mut list = sample_candidate_list(list_id);
        let mut existing_person =
            sample_person_with(PersonId::new(), Some("Hendrik"), "Jansen", None, "H.A.H.A.");
        existing_person.personal_data.bsn =
            Some(BsnOrNoneConfirmed::Bsn("123456782".parse().expect("bsn")));

        existing_person.create(&store).await?;
        list.create(&store).await?;

        import_candidate_list_csv(
            &mut list,
            &store,
            Bytes::from(no_bsn_csv_with_different_first_name()),
            Locale::En,
            "test.csv".to_string(),
            0,
        )
        .await
        .expect("import should succeed");

        let data = store.snapshot();
        let candidates = &data.get_candidate_list(list_id)?.candidates;
        let persisted_existing_person = data.get_person(existing_person.id)?;

        assert_eq!(store.snapshot().get_person_count(), 2);
        assert_eq!(candidates.len(), 1);
        assert_ne!(candidates[0], existing_person.id);
        assert_eq!(persisted_existing_person.id, existing_person.id);
        assert_eq!(
            persisted_existing_person.personal_data.bsn,
            existing_person.personal_data.bsn
        );

        Ok(())
    }

    #[tokio::test]
    async fn allows_same_name_when_only_one_row_has_bsn() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let list_id = CandidateListId::new();
        let mut list = sample_candidate_list(list_id);

        list.create(&store).await?;

        import_candidate_list_csv(
            &mut list,
            &store,
            Bytes::from(mixed_bsn_duplicate_name_csv()),
            Locale::En,
            "test.csv".to_string(),
            0,
        )
        .await
        .expect("import should succeed");

        assert_eq!(store.snapshot().get_person_count(), 2);
        assert_eq!(
            store
                .snapshot()
                .get_candidate_list(list_id)?
                .candidates
                .len(),
            2
        );

        Ok(())
    }

    #[tokio::test]
    async fn rejects_no_bsn_duplicates_by_name_and_date_of_birth() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let mut list = sample_candidate_list(CandidateListId::new());

        list.create(&store).await?;

        let result = import_candidate_list_csv(
            &mut list,
            &store,
            Bytes::from(duplicate_no_bsn_csv()),
            Locale::En,
            "test.csv".to_string(),
            0,
        )
        .await;

        match result {
            Err(ImportCandidateListError::Messages(messages)) => {
                assert_eq!(messages.len(), 1);
                assert!(messages[0].contains("line 3"));
                assert!(
                    messages[0]
                        .contains("A person with this name and date of birth already exists.")
                );
            }
            other => panic!("expected a duplicate error, got {other:?}"),
        }
        assert_eq!(store.snapshot().get_person_count(), 0);

        Ok(())
    }

    #[tokio::test]
    async fn rejects_duplicates_by_bsn() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let mut list = sample_candidate_list(CandidateListId::new());

        list.create(&store).await?;

        let result = import_candidate_list_csv(
            &mut list,
            &store,
            Bytes::from(duplicate_bsn_csv()),
            Locale::En,
            "test.csv".to_string(),
            0,
        )
        .await;

        match result {
            Err(ImportCandidateListError::Messages(messages)) => {
                assert_eq!(messages.len(), 1);
                assert!(messages[0].contains("line 3"));
                assert!(messages[0].contains("This BSN is already in use."));
            }
            other => panic!("expected a duplicate error, got {other:?}"),
        }
        assert_eq!(store.snapshot().get_person_count(), 0);

        Ok(())
    }

    #[tokio::test]
    async fn emits_a_single_event_for_the_whole_import() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let list_id = CandidateListId::new();
        let mut list = sample_candidate_list(list_id);

        list.create(&store).await?;
        let event_id_before_import = store.current_event_id();

        import_candidate_list_csv(
            &mut list,
            &store,
            Bytes::from(mixed_bsn_duplicate_name_csv()),
            Locale::En,
            "test.csv".to_string(),
            0,
        )
        .await
        .expect("import should succeed");

        assert_eq!(store.current_event_id(), event_id_before_import + 1);
        assert_eq!(
            list.electoral_districts,
            BTreeSet::from([ElectoralDistrict::Utrecht])
        );
        assert_eq!(store.snapshot().get_person_count(), 2);
        assert_eq!(
            store
                .snapshot()
                .get_candidate_list(list_id)?
                .candidates
                .len(),
            2
        );

        Ok(())
    }

    #[tokio::test]
    async fn import_caps_candidates_at_max() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let list_id = CandidateListId::new();
        let mut list = sample_candidate_list(list_id);
        list.create(&store).await?;

        let mut csv = format!("{}\r\n", csv_headers());
        for index in 0..(MAX_CANDIDATES + 5) {
            csv.push_str(&format!(
                "H.A.H.A.,Henk,,Jansen{index},Juinen,NL,kandidaat heeft geen BSN,01-02-1990,v,1234AB,10,A,Stationsstraat,Juinen,,,,,,,,\r\n"
            ));
        }

        let outcome = import_candidate_list_csv(
            &mut list,
            &store,
            Bytes::from(csv),
            Locale::En,
            "test.csv".to_string(),
            0,
        )
        .await
        .expect("import should succeed");

        assert!(outcome.capped);
        assert_eq!(
            store
                .snapshot()
                .get_candidate_list(list_id)?
                .candidates
                .len(),
            MAX_CANDIDATES
        );
        // Rows past the cap are dropped entirely: no person records may be
        // persisted for them.
        assert_eq!(store.snapshot().get_person_count(), MAX_CANDIDATES);

        Ok(())
    }

    #[tokio::test]
    async fn import_runs_bag_check_on_correspondence_address() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let list_id = CandidateListId::new();
        let mut list = sample_candidate_list(list_id);

        list.create(&store).await?;

        let csv = format!(
            "{}\r\n{}{}",
            csv_headers(),
            "H.A.H.A.,Henk,,Jansen,Amsterdam,NL,kandidaat heeft geen BSN,01-02-1990,v,1012JS,1,,Dam,Amsterdam,,,,,,,,\r\n",
            "H.A.H.A.,Piet,,Pietersen,Juinen,NL,kandidaat heeft geen BSN,01-02-1990,v,1234AB,10,A,Stationsstraat,Juinen,,,,,,,,\r\n"
        );

        import_candidate_list_csv(
            &mut list,
            &store,
            Bytes::from(csv),
            Locale::En,
            "test.csv".to_string(),
            0,
        )
        .await
        .expect("import should succeed");

        let data = store.snapshot();
        let candidates = &data.get_candidate_list(list_id)?.candidates;
        let known = data.get_person(candidates[0])?;
        let unknown = data.get_person(candidates[1])?;

        assert_eq!(known.address.known_in_bag, Some(true));
        assert_eq!(unknown.address.known_in_bag, Some(false));

        Ok(())
    }

    #[tokio::test]
    async fn import_runs_bag_check_on_representative_address() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let list_id = CandidateListId::new();
        let mut list = sample_candidate_list(list_id);

        list.create(&store).await?;

        let csv = format!(
            "{}\r\n{}",
            csv_headers(),
            "H.A.H.A.,Henk,,Jansen,Antwerp,BE,kandidaat heeft geen BSN,01-02-1990,v,,,,,,P.,,Puk,1012JS,1,,Dam,Amsterdam\r\n"
        );

        import_candidate_list_csv(
            &mut list,
            &store,
            Bytes::from(csv),
            Locale::En,
            "test.csv".to_string(),
            0,
        )
        .await
        .expect("import should succeed");

        let data = store.snapshot();
        let candidate_id = data.get_candidate_list(list_id)?.candidates[0];
        let representative = data
            .get_person(candidate_id)?
            .representative
            .clone()
            .expect("representative should be present");

        assert_eq!(representative.address.known_in_bag, Some(true));

        Ok(())
    }

    #[tokio::test]
    async fn returns_all_row_validation_errors() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let mut list = sample_candidate_list(CandidateListId::new());

        list.create(&store).await?;

        let result = import_candidate_list_csv(
            &mut list,
            &store,
            Bytes::from(multiple_invalid_rows_csv()),
            Locale::En,
            "test.csv".to_string(),
            0,
        )
        .await;

        match result {
            Err(ImportCandidateListError::Messages(messages)) => {
                assert_eq!(messages.len(), 2);
                assert!(messages.iter().any(|message| message.contains("line 2")));
                assert!(messages.iter().any(|message| message.contains("line 3")));
            }
            other => panic!("expected validation messages, got {other:?}"),
        }

        assert_eq!(store.snapshot().get_person_count(), 0);

        Ok(())
    }

    #[tokio::test]
    async fn accepts_reordered_and_mangled_columns() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let list_id = CandidateListId::new();
        let mut list = sample_candidate_list(list_id);
        list.create(&store).await?;

        let csv = "Achternaam; Voorletters ;roepnaam;Geboortedatum;correspondentie postcode;Lijst Nummer\r\n\
                   Jansen; H.A.H.A. ;Henk; 2/1/1990 ;1234AB;3\r\n";

        let outcome = import_candidate_list_csv(
            &mut list,
            &store,
            Bytes::from(csv),
            Locale::En,
            "test.csv".to_string(),
            0,
        )
        .await
        .expect("import should succeed");

        assert!(!outcome.capped);
        assert_eq!(outcome.ignored_columns, vec!["lijst_nummer".to_string()]);
        assert!(outcome.has_warnings());

        let data = store.snapshot();
        let candidate_id = data.get_candidate_list(list_id)?.candidates[0];
        let person = data.get_person(candidate_id)?;
        assert_eq!(
            person.name.initials.as_ref().map(ToString::to_string),
            Some("H.A.H.A.".to_string())
        );
        assert_eq!(person.name.last_name.to_string(), "Jansen");
        assert_eq!(
            person.address.postal_code.as_ref().map(ToString::to_string),
            Some("1234AB".to_string())
        );
        assert_eq!(
            person
                .personal_data
                .date_of_birth
                .as_ref()
                .map(ToString::to_string),
            Some("1990-02-01".to_string())
        );

        Ok(())
    }

    #[test]
    fn check_headers_names_every_problem() {
        let headers = |names: &[&str]| names.iter().map(ToString::to_string).collect::<Vec<_>>();

        assert_eq!(
            check_headers(&headers(&CSV_HEADERS), Locale::En),
            HeaderCheck::default()
        );
        assert_eq!(
            check_headers(&headers(&["voorletters", "achternaam"]), Locale::En),
            HeaderCheck::default()
        );
        assert_eq!(
            check_headers(
                &headers(&["voorletters", "bsn", "geboortedatm", "bsn", "achter naam"]),
                Locale::En
            ),
            HeaderCheck {
                errors: vec![
                    "The following columns appear more than once: 'bsn'. Keep one of each."
                        .to_string(),
                    "The following required columns are missing: 'achternaam'.".to_string(),
                ],
                ignored_columns: vec!["achter naam".to_string(), "geboortedatm".to_string()],
            }
        );

        // A data row in place of a header row.
        assert_eq!(
            check_headers(&headers(&["H.", "Henk", "", "Jansen"]), Locale::Nl),
            HeaderCheck {
                errors: vec![
                    "De eerste regel van het bestand bevat niet de verwachte kolomnamen. Download het CSV-sjabloon en gebruik dit als uitgangspunt.".to_string()
                ],
                ignored_columns: vec![],
            }
        );
        assert_eq!(check_headers(&[], Locale::Nl).errors.len(), 1);
    }

    /// A header line past the parser's bounds is reported like any other
    /// unusable header, before any of its fields is materialised.
    #[test]
    fn oversized_header_line_is_an_invalid_header() {
        let data = ",".repeat(1_000);
        let Err(ImportCandidateListError::Messages(errors)) =
            ensure_expected_headers(data.as_bytes(), Locale::En)
        else {
            panic!("should be rejected");
        };
        assert_eq!(errors, check_headers(&[], Locale::En).errors);
    }

    /// An EML round trip reuses the candidates and replaces the target list's districts.
    #[tokio::test]
    async fn imports_the_eml_export_of_a_list() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let person = sample_person(PersonId::new());
        person.create(&store).await?;

        let districts = BTreeSet::from([ElectoralDistrict::Groningen, ElectoralDistrict::Fryslan]);
        let eml = export_eml(&store, person.id, districts.clone()).await?;

        let mut list = sample_candidate_list(CandidateListId::new());
        list.create(&store).await?;
        let before = store.current_event_id();

        import_candidate_list_eml(
            &mut list,
            &store,
            Bytes::copy_from_slice(&eml),
            Locale::En,
            "eml210.eml.xml".to_string(),
            eml.len(),
        )
        .await
        .expect("import should succeed");

        assert_eq!(store.current_event_id(), before + 1);
        assert_eq!(list.electoral_districts, districts);
        assert_eq!(
            store
                .snapshot()
                .get_candidate_list(list.id)?
                .electoral_districts,
            districts
        );

        // The candidate matches the person that was exported, so no second
        // person is created.
        assert_eq!(store.snapshot().get_person_count(), 1);
        assert_eq!(
            store.snapshot().get_candidate_list(list.id)?.candidates,
            vec![person.id]
        );

        assert_same_candidate(store.snapshot().get_person(person.id)?, &person);

        // EML 210 has no equivalent of the "candidate has no BSN"
        // confirmation, so that confirmation does not survive the round trip.
        assert_eq!(
            person.personal_data.bsn,
            Some(BsnOrNoneConfirmed::NoneConfirmed)
        );
        assert_eq!(
            store.snapshot().get_person(person.id)?.personal_data.bsn,
            None
        );

        Ok(())
    }

    /// Export a candidate list holding one person as EML 2.10.
    async fn export_eml(
        store: &PgStore,
        person_id: PersonId,
        districts: BTreeSet<ElectoralDistrict>,
    ) -> Result<Vec<u8>, AppError> {
        use crate::{
            ElectionConfig, core::ModelLocale, structs::list_submitters::ListSubmitterId,
            test_utils::sample_list_submitter,
        };

        sample_list_submitter(ListSubmitterId::new())
            .update(store)
            .await?;

        let mut list = sample_candidate_list(CandidateListId::new());
        list.electoral_districts = districts;
        list.candidates.push(person_id);
        list.create(store).await?;

        let data = store.snapshot();
        crate::models::eml::eml210::eml210(
            &data,
            &ElectionConfig::EK27,
            data.get_political_group(),
            list.id,
            ModelLocale::Nl,
        )
    }

    /// Everything about a candidate that EML 2.10 carries, compared by value.
    #[track_caller]
    fn assert_same_candidate(imported: &Person, expected: &Person) {
        use crate::test_utils::display_opt;

        assert_eq!(imported.name, expected.name);
        assert_eq!(
            imported.personal_data.date_of_birth,
            expected.personal_data.date_of_birth
        );
        assert_eq!(imported.personal_data.gender, expected.personal_data.gender);
        assert_eq!(
            display_opt(&imported.personal_data.place_of_residence),
            display_opt(&expected.personal_data.place_of_residence)
        );
        assert_eq!(
            display_opt(&imported.personal_data.country),
            display_opt(&expected.personal_data.country)
        );
        assert_eq!(
            display_opt(&imported.address.street_name),
            display_opt(&expected.address.street_name)
        );
        assert_eq!(
            display_opt(&imported.address.house_number),
            display_opt(&expected.address.house_number)
        );
        assert_eq!(
            display_opt(&imported.address.house_number_addition),
            display_opt(&expected.address.house_number_addition)
        );
        assert_eq!(
            display_opt(&imported.address.postal_code),
            display_opt(&expected.address.postal_code)
        );
        assert_eq!(
            display_opt(&imported.address.locality),
            display_opt(&expected.address.locality)
        );
    }

    #[tokio::test]
    async fn unknown_eml_district_rejects_the_whole_import() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let mut list = sample_candidate_list(CandidateListId::new());
        list.create(&store).await?;
        let before = store.current_event_id();
        let xml = NOMINATION.replace("</kr:Contests>", r#"<kr:Contest Id="99"/></kr:Contests>"#);
        let result = import_candidate_list_eml(
            &mut list,
            &store,
            Bytes::from(xml),
            Locale::En,
            "eml210.eml.xml".to_string(),
            0,
        )
        .await;

        let Err(ImportCandidateListError::Messages(messages)) = result else {
            panic!("expected an invalid district error");
        };
        assert!(messages[0].contains("invalid electoral district"));
        assert_eq!(store.current_event_id(), before);
        Ok(())
    }

    #[test]
    fn eml_without_list_contests_uses_the_nomination_identifier() {
        let start = NOMINATION.find("<kr:Contests>").unwrap();
        let end = NOMINATION.find("</kr:Contests>").unwrap() + "</kr:Contests>".len();
        let mut xml = NOMINATION.to_string();
        xml.replace_range(start..end, "");
        let election = ElectionConfig::EK27;
        let districts = |id: &str| {
            let xml = xml.replace(
                r#"ContestIdentifier Id="7""#,
                &format!(r#"ContestIdentifier Id="{id}""#),
            );
            parse_eml_records(xml.as_bytes(), 1, election, Locale::En)
                .unwrap()
                .electoral_districts
        };
        assert_eq!(
            districts("7"),
            Some(BTreeSet::from([ElectoralDistrict::Utrecht]))
        );
        assert_eq!(
            districts("alle"),
            Some(election.electoral_districts().iter().copied().collect())
        );
        assert_eq!(districts("geen"), None);
    }

    #[tokio::test]
    async fn reports_eml_field_errors_by_candidate_position() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let mut list = sample_candidate_list(CandidateListId::new());
        list.electoral_districts = BTreeSet::from([ElectoralDistrict::Groningen]);
        list.create(&store).await?;
        let before = store.current_event_id();

        let result = import_candidate_list_eml(
            &mut list,
            &store,
            Bytes::from(invalid_eml()),
            Locale::En,
            "eml210.eml.xml".to_string(),
            0,
        )
        .await;

        match result {
            Err(ImportCandidateListError::Messages(messages)) => {
                assert!(
                    messages
                        .iter()
                        .any(|message| message.contains("position 1")
                            && message.contains("Initials")),
                    "{messages:?}"
                );
                assert!(
                    messages.iter().any(|message| message.contains("position 2")
                        && message.contains("Date of birth")),
                    "{messages:?}"
                );
            }
            other => panic!("expected validation messages, got {other:?}"),
        }

        assert_eq!(store.current_event_id(), before);
        assert_eq!(store.snapshot().get_person_count(), 0);

        Ok(())
    }

    #[tokio::test]
    async fn rejects_an_eml_document_that_is_not_a_nomination() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let mut list = sample_candidate_list(CandidateListId::new());
        list.create(&store).await?;

        let result = import_candidate_list_eml(
            &mut list,
            &store,
            Bytes::from_static(POLLING_STATIONS.as_bytes()),
            Locale::En,
            "eml110b.eml.xml".to_string(),
            0,
        )
        .await;

        match result {
            Err(ImportCandidateListError::Messages(messages)) => {
                assert_eq!(messages.len(), 1);
                assert!(messages[0].contains("not an EML 210"), "{messages:?}");
                assert!(messages[0].contains("110b"), "{messages:?}");
            }
            other => panic!("expected a document type message, got {other:?}"),
        }

        Ok(())
    }

    #[tokio::test]
    async fn rejects_a_file_that_is_not_eml_xml() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let mut list = sample_candidate_list(CandidateListId::new());
        list.create(&store).await?;

        let result = import_candidate_list_eml(
            &mut list,
            &store,
            Bytes::from_static(b"not xml at all"),
            Locale::En,
            "eml210.eml.xml".to_string(),
            0,
        )
        .await;

        match result {
            Err(ImportCandidateListError::Messages(messages)) => {
                assert_eq!(messages.len(), 1);
                assert!(
                    messages[0].contains("The EML file could not be read"),
                    "{messages:?}"
                );
            }
            other => panic!("expected a read error message, got {other:?}"),
        }

        Ok(())
    }

    #[tokio::test]
    async fn rejects_an_eml_file_that_is_not_utf8() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let mut list = sample_candidate_list(CandidateListId::new());
        list.create(&store).await?;

        let result = import_candidate_list_eml(
            &mut list,
            &store,
            Bytes::from_static(&[0xff, 0xfe, 0x00]),
            Locale::En,
            "eml210.eml.xml".to_string(),
            0,
        )
        .await;

        match result {
            Err(ImportCandidateListError::Messages(messages)) => {
                assert_eq!(messages.len(), 1);
                assert!(messages[0].contains("UTF-8"), "{messages:?}");
            }
            other => panic!("expected an encoding message, got {other:?}"),
        }

        Ok(())
    }

    const NOMINATION: &str = include_str!("testdata/nomination.eml.xml");
    const POLLING_STATIONS: &str = include_str!("testdata/polling_stations.eml.xml");

    /// The first candidate loses its initials, and both candidates get a date
    /// of birth that is not a date.
    fn invalid_eml() -> String {
        NOMINATION.replacen(">H.A.H.A.<", "><", 1).replace(
            "<DateOfBirth>1990-02-01</DateOfBirth>",
            "<DateOfBirth>gisteren</DateOfBirth>",
        )
    }

    const CSV_HEADER: &str = include_str!("testdata/csv_header.csv");

    fn csv_headers() -> &'static str {
        CSV_HEADER.trim_end_matches('\n').trim_end_matches('\r')
    }

    fn valid_csv() -> String {
        format!(
            "{}\r\n{}",
            csv_headers(),
            "H.A.H.A.,Henk,,Jansen,Juinen,NL,kandidaat heeft geen BSN,01-02-1990,v,1234AB,10,A,Stationsstraat,Juinen,,,,,,,,\r\n"
        )
    }

    fn no_bsn_csv_with_different_first_name() -> String {
        format!(
            "{}\r\n{}",
            csv_headers(),
            "H.A.H.A.,Henk,,Jansen,Juinen,NL,,01-02-1990,v,1234AB,10,A,Stationsstraat,Juinen,,,,,,,,\r\n"
        )
    }

    fn mixed_bsn_duplicate_name_csv() -> String {
        format!(
            "{}\r\n{}{}",
            csv_headers(),
            "H.A.H.A.,Henk,,Jansen,Juinen,NL,123456782,01-02-1990,v,1234AB,10,A,Stationsstraat,Juinen,,,,,,,,\r\n",
            "H.A.H.A.,Hendrik,,Jansen,Juinen,NL,,01-02-1990,v,1234AB,10,A,Stationsstraat,Juinen,,,,,,,,\r\n"
        )
    }

    fn duplicate_no_bsn_csv() -> String {
        format!(
            "{}\r\n{}{}",
            csv_headers(),
            "H.A.H.A.,Henk,,Jansen,Juinen,NL,,01-02-1990,v,1234AB,10,A,Stationsstraat,Juinen,,,,,,,,\r\n",
            "H.A.H.A.,Hendrik,,Jansen,Juinen,NL,,01-02-1990,v,1234AB,10,A,Stationsstraat,Juinen,,,,,,,,\r\n"
        )
    }

    fn duplicate_bsn_csv() -> String {
        format!(
            "{}\r\n{}{}",
            csv_headers(),
            "H.A.H.A.,Henk,,Jansen,Juinen,NL,123456782,01-02-1990,v,1234AB,10,A,Stationsstraat,Juinen,,,,,,,,\r\n",
            "H.A.H.A.,Hendrik,,Jansen,Juinen,NL,123456782,01-02-1990,v,1234AB,10,A,Stationsstraat,Juinen,,,,,,,,\r\n"
        )
    }

    fn multiple_invalid_rows_csv() -> String {
        format!(
            "{}\r\n{}{}",
            csv_headers(),
            ",Henk,,Jansen,Juinen,NL,kandidaat heeft geen BSN,01-02-1990,v,1234AB,10,A,Stationsstraat,Juinen,,,,,,,,\r\n",
            "H.A.H.A.,Henk,,,Juinen,NL,kandidaat heeft geen BSN,01-02-1990,v,1234AB,10,A,Stationsstraat,Juinen,,,,,,,,\r\n"
        )
    }
}
