use std::collections::BTreeSet;

use crate::{
    AppError, Json, PgStore, ReorderPayload,
    candidate_lists::pages::CandidateListReorderPath,
    structs::{candidate_lists::CandidateList, persons::PersonId},
};
use axum::{http::StatusCode, response::IntoResponse};

/// Only permutes the current candidates.
pub async fn reorder_candidate_list(
    _: CandidateListReorderPath,
    mut candidate_list: CandidateList,
    store: PgStore,
    Json(payload): Json<ReorderPayload<PersonId>>,
) -> Result<impl IntoResponse, AppError> {
    let current = &candidate_list.candidates;
    let previous = payload.previous;
    if *current != previous {
        return Err(AppError::Conflict);
    }

    let current: BTreeSet<PersonId> = current.iter().copied().collect();

    let submitted: BTreeSet<PersonId> = payload.order.iter().copied().collect();
    if submitted.len() != payload.order.len() {
        return Err(AppError::DuplicateCandidate);
    }
    if submitted != current {
        return Err(AppError::CandidateSetChanged);
    }

    candidate_list.update_order(&store, &payload.order).await?;

    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        PgStore,
        structs::{
            candidate_lists::{CandidateListId, FullCandidateList},
            persons::PersonId,
        },
        test_utils::{sample_candidate_list, sample_person_with_last_name},
    };

    #[tokio::test]
    async fn reorder_candidate_list_updates_positions() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let list_id = CandidateListId::new();
        let list = sample_candidate_list(list_id);
        let person_a = sample_person_with_last_name(PersonId::new(), "Jansen");
        let person_b = sample_person_with_last_name(PersonId::new(), "Bakker");

        list.create(&store).await?;
        person_a.create(&store).await?;
        person_b.create(&store).await?;
        list.clone()
            .update_order(&store, &[person_a.id, person_b.id])
            .await?;

        let response = reorder_candidate_list(
            CandidateListReorderPath { list_id },
            store.snapshot().get_candidate_list(list_id).cloned()?,
            store.clone(),
            Json(ReorderPayload {
                previous: vec![person_a.id, person_b.id],
                order: vec![person_b.id, person_a.id],
            }),
        )
        .await?
        .into_response();

        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        let full_list = FullCandidateList::get(&store.snapshot(), store.election, list_id)
            .expect("candidate list");
        assert_eq!(full_list.candidates.len(), 2);
        assert_eq!(full_list.candidates[0].data.person.id, person_b.id);
        assert_eq!(full_list.candidates[1].data.person.id, person_a.id);

        Ok(())
    }

    async fn two_candidate_list(
        store: &PgStore,
    ) -> Result<(CandidateList, PersonId, PersonId), AppError> {
        let list = sample_candidate_list(CandidateListId::new());
        let person_a = sample_person_with_last_name(PersonId::new(), "Jansen");
        let person_b = sample_person_with_last_name(PersonId::new(), "Bakker");

        list.create(store).await?;
        person_a.create(store).await?;
        person_b.create(store).await?;
        let data = store.snapshot();
        let mut list = data.get_candidate_list(list.id).cloned()?;
        list.update_order(store, &[person_a.id, person_b.id])
            .await?;

        Ok((list, person_a.id, person_b.id))
    }

    #[tokio::test]
    async fn reorder_rejects_a_repeated_candidate() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let (list, person_a, person_b) = two_candidate_list(&store).await?;

        let Err(err) = reorder_candidate_list(
            CandidateListReorderPath { list_id: list.id },
            list.clone(),
            store.clone(),
            Json(ReorderPayload {
                previous: vec![person_a, person_b],
                order: vec![person_a, person_a],
            }),
        )
        .await
        else {
            panic!("a repeated candidate must be refused");
        };

        assert!(matches!(err, AppError::DuplicateCandidate));
        assert_eq!(
            store.snapshot().get_candidate_list(list.id)?.candidates,
            vec![person_a, person_b]
        );

        Ok(())
    }

    #[tokio::test]
    async fn reorder_rejects_a_changed_candidate_set() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let (list, person_a, person_b) = two_candidate_list(&store).await?;
        let outsider = sample_person_with_last_name(PersonId::new(), "Visser");
        outsider.create(&store).await?;

        // an existing person who is not on the list
        let Err(err) = reorder_candidate_list(
            CandidateListReorderPath { list_id: list.id },
            list.clone(),
            store.clone(),
            Json(ReorderPayload {
                previous: vec![person_a, person_b],
                order: vec![person_b, outsider.id],
            }),
        )
        .await
        else {
            panic!("a person not on the list must be refused");
        };
        assert!(matches!(err, AppError::CandidateSetChanged));

        // dropping a candidate
        let Err(err) = reorder_candidate_list(
            CandidateListReorderPath { list_id: list.id },
            list.clone(),
            store.clone(),
            Json(ReorderPayload {
                previous: vec![person_a, person_b],
                order: vec![person_b],
            }),
        )
        .await
        else {
            panic!("dropping a candidate must be refused");
        };
        assert!(matches!(err, AppError::CandidateSetChanged));

        assert_eq!(
            store.snapshot().get_candidate_list(list.id)?.candidates,
            vec![person_a, person_b]
        );

        Ok(())
    }

    /// A page showing another order than the stored one is stale: the change
    /// is refused as a conflict and nothing is recorded.
    #[tokio::test]
    async fn reorder_refuses_a_stale_previous_order() -> Result<(), AppError> {
        let store = PgStore::new_for_test();
        let (list, person_a, person_b) = two_candidate_list(&store).await?;

        for previous in [vec![person_b, person_a], vec![person_a], vec![]] {
            let Err(err) = reorder_candidate_list(
                CandidateListReorderPath { list_id: list.id },
                list.clone(),
                store.clone(),
                Json(ReorderPayload {
                    previous,
                    order: vec![person_b, person_a],
                }),
            )
            .await
            else {
                panic!("a stale page must be refused");
            };
            assert!(matches!(err, AppError::Conflict));
        }

        assert_eq!(
            store.snapshot().get_candidate_list(list.id)?.candidates,
            vec![person_a, person_b]
        );

        Ok(())
    }
}
