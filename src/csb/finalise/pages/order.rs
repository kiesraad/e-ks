use std::collections::HashMap;

use axum::{http::StatusCode, response::IntoResponse};

use crate::{
    AppError, CsbMainAction, CsbMainStore, Json, ReorderPayload, StreamId,
    csb::{
        examination::extractors::CsbPoliticalGroups,
        finalise::{numbering::ListNumbering, paths::CsbListOrderPath},
    },
};

/// Records the list order posted by the sortable table. The order has to name
/// exactly the groups currently numbered; a stale page is refused.
pub async fn update_order(
    _: CsbListOrderPath,
    main_store: CsbMainStore,
    CsbPoliticalGroups(political_groups): CsbPoliticalGroups,
    Json(payload): Json<ReorderPayload<StreamId>>,
) -> Result<impl IntoResponse, AppError> {
    let numbering = ListNumbering::new(
        &political_groups,
        &main_store.registered_political_groups(),
        &main_store.list_order(),
    );

    if payload.previous != numbering.stream_ids() {
        return Err(AppError::Conflict);
    }

    if !is_permutation(&payload.order, &numbering.stream_ids()) {
        return Err(AppError::UserError(
            "The order does not match the numbered lists".to_string(),
        ));
    }

    main_store
        .update(CsbMainAction::UpdateListOrder(payload.order))
        .await?;

    Ok(StatusCode::NO_CONTENT)
}

/// Whether `given` names every stream in `expected` exactly once.
fn is_permutation(given: &[StreamId], expected: &[StreamId]) -> bool {
    let mut counts = HashMap::new();

    given
        .iter()
        .for_each(|s_id| *counts.entry(s_id).or_insert(0) += 1);
    expected
        .iter()
        .for_each(|s_id| *counts.entry(s_id).or_insert(0) -= 1);

    counts.values().all(|&v| v == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::csb::examination::extractors::CsbPoliticalGroup;

    #[tokio::test]
    async fn update_order_records_the_posted_order() -> Result<(), AppError> {
        let main_store = CsbMainStore::new_for_test();

        let first = CsbPoliticalGroup::sample("Eerste");
        let first_stream_id = first.stream_id;

        let second = CsbPoliticalGroup::sample("Tweede");
        let second_stream_id = second.stream_id;

        let order = vec![second.stream_id, first.stream_id];

        let response = update_order(
            CsbListOrderPath,
            main_store.clone(),
            CsbPoliticalGroups(vec![first, second]),
            Json(ReorderPayload {
                previous: vec![first_stream_id, second_stream_id],
                order: order.clone(),
            }),
        )
        .await?
        .into_response();

        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert_eq!(main_store.list_order(), order);
        Ok(())
    }

    /// An order naming other groups than the numbered ones is a stale page
    /// and is refused without recording anything.
    #[tokio::test]
    async fn update_order_refuses_an_order_over_other_groups() {
        let main_store = CsbMainStore::new_for_test();
        let known = CsbPoliticalGroup::sample("Bekend");

        for stream_ids in [
            vec![],
            vec![StreamId::new()],
            vec![known.stream_id, StreamId::new()],
            vec![known.stream_id, known.stream_id],
        ] {
            let known_pg = CsbPoliticalGroup::sample("Bekend");
            let stream_id = known_pg.stream_id;

            let result = update_order(
                CsbListOrderPath,
                main_store.clone(),
                CsbPoliticalGroups(vec![known_pg]),
                Json(ReorderPayload {
                    previous: vec![stream_id],
                    order: stream_ids,
                }),
            )
            .await;

            assert!(matches!(result, Err(AppError::UserError(_))));
        }
        assert!(main_store.list_order().is_empty());
    }

    /// A page showing another order than the stored one is stale: the change
    /// is refused as a conflict and nothing is recorded.
    #[tokio::test]
    async fn update_order_refuses_a_stale_previous_order() -> Result<(), AppError> {
        let main_store = CsbMainStore::new_for_test();
        let first = StreamId::new();
        let second = StreamId::new();

        // An order recorded earlier
        main_store
            .update(CsbMainAction::UpdateListOrder(vec![first, second]))
            .await?;

        for previous in [vec![second, first], vec![second], vec![]] {
            let groups = vec![
                CsbPoliticalGroup {
                    stream_id: first,
                    ..CsbPoliticalGroup::sample("Eerste")
                },
                CsbPoliticalGroup {
                    stream_id: second,
                    ..CsbPoliticalGroup::sample("Tweede")
                },
            ];

            let result = update_order(
                CsbListOrderPath,
                main_store.clone(),
                CsbPoliticalGroups(groups),
                Json(ReorderPayload {
                    previous,
                    order: vec![first, second],
                }),
            )
            .await;

            assert!(matches!(result, Err(AppError::Conflict)));
        }
        assert_eq!(main_store.list_order(), vec![first, second]);

        Ok(())
    }

    #[test]
    fn permutation_ignores_order_but_not_duplicates_or_extras() {
        let a = StreamId::new();
        let b = StreamId::new();

        assert!(is_permutation(&[b, a], &[a, b]));
        assert!(is_permutation(&[], &[]));
        assert!(!is_permutation(&[a, a], &[a, b]));
        assert!(!is_permutation(&[a], &[a, b]));
        assert!(!is_permutation(&[a, b, StreamId::new()], &[a, b]));
    }
}
