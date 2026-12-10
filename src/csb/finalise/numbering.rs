//! The numbering of the candidate lists (Kieswet Art. I 14). The lists of the
//! political groups that obtained one or more seats at the previous election
//! come first, in the order of their votes, a combined list on the votes of
//! its seated parties added up; the remaining lists follow in the order drawn
//! by lot during the public session. That is the starting order on the
//! finalise page, where the committee records the final order.

use crate::{
    AppError, CsbMainAction, CsbMainStore, CsbMainStream, CsbStoreData, StreamId,
    csb::examination::extractors::CsbPoliticalGroup,
    store::StoreRegistry,
    structs::csb::{PreviousResult, RegisteredPoliticalGroup},
};

/// One political group in the numbering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NumberedGroup {
    pub stream_id: StreamId,
    pub appellation: String,
    /// The list number; `None` while the order is not recorded yet and the
    /// group is not numbered on votes.
    pub position: Option<usize>,
    /// Whether the group obtained a seat at the previous election, which
    /// numbers its lists on votes (the I 4's first numbering table).
    pub numbered_on_votes: bool,
    /// Votes at the previous election, for a combined list those of its
    /// seated parties added up; `None` for an unregistered group.
    pub previous_votes: Option<u64>,
    /// Seats at the previous election; `None` for an unregistered group.
    pub previous_seats: Option<u32>,
    /// The districts the group still has a valid list in.
    pub district_count: usize,
}

/// The numbering of every political group with a valid list.
#[derive(Debug, Default)]
pub struct ListNumbering {
    /// In list order: the recorded order, followed by the groups not in it in
    /// their starting order (on votes, then most districts first).
    pub groups: Vec<NumberedGroup>,
}

impl ListNumbering {
    /// Numbers `groups`, matching them to the `registered` groups on
    /// appellation and ordering them by the recorded `list_order`.
    pub fn new(
        groups: &[CsbPoliticalGroup],
        registered: &[RegisteredPoliticalGroup],
        list_order: &[StreamId],
    ) -> Self {
        let mut remaining: Vec<NumberedGroup> = groups
            .iter()
            .filter(|group| !group.is_deleted)
            .filter_map(|group| {
                let district_count = group.valid_districts().len();
                if district_count == 0 {
                    return None;
                }
                let result = group.previous_result(registered);
                Some(NumberedGroup {
                    stream_id: group.stream_id,
                    appellation: group.numbering_appellation(),
                    position: None,
                    numbered_on_votes: result.is_some_and(PreviousResult::is_seated),
                    previous_votes: result.map(|r| r.votes.value()),
                    previous_seats: result.map(|r| r.seats.value()),
                    district_count,
                })
            })
            .collect();

        // The starting order: on votes first (most votes first), then by lot
        // (most districts first). Ties, decided by lot during the session,
        // are listed alphabetically for a stable order.
        remaining.sort_by(|a, b| {
            b.numbered_on_votes
                .cmp(&a.numbered_on_votes)
                .then_with(|| {
                    if a.numbered_on_votes {
                        b.previous_votes.cmp(&a.previous_votes)
                    } else {
                        b.district_count.cmp(&a.district_count)
                    }
                })
                .then_with(|| a.appellation.cmp(&b.appellation))
        });

        let mut ordered: Vec<NumberedGroup> = list_order
            .iter()
            .filter_map(|stream_id| {
                remaining
                    .iter()
                    .position(|group| group.stream_id == *stream_id)
                    .map(|index| remaining.remove(index))
            })
            .collect();
        ordered.append(&mut remaining);

        // Without a recorded order only the groups numbered on votes have
        // their number; the I 4 leaves the others blank for the session.
        let recorded = !list_order.is_empty();
        for (index, group) in ordered.iter_mut().enumerate() {
            if recorded || group.numbered_on_votes {
                group.position = Some(index + 1);
            }
        }

        Self { groups: ordered }
    }

    /// The groups numbered on votes, in list order.
    pub fn on_votes(&self) -> impl Iterator<Item = &NumberedGroup> {
        self.groups.iter().filter(|group| group.numbered_on_votes)
    }

    /// The groups numbered by lot, in list order.
    pub fn by_lot(&self) -> impl Iterator<Item = &NumberedGroup> {
        self.groups.iter().filter(|group| !group.numbered_on_votes)
    }

    /// Whether a group numbered on votes is listed below one numbered by lot,
    /// which Kieswet Art. I 14 does not allow.
    pub fn has_seated_group_below_lot(&self) -> bool {
        self.groups
            .iter()
            .skip_while(|group| group.numbered_on_votes)
            .any(|group| group.numbered_on_votes)
    }

    /// The streams of the numbered groups, in their current order.
    pub fn stream_ids(&self) -> Vec<StreamId> {
        self.groups.iter().map(|group| group.stream_id).collect()
    }

    /// Returns true if all groups are numbered, false otherwise
    pub fn is_complete(&self) -> bool {
        self.groups.iter().all(|group| group.position.is_some())
    }

    /// Record the current order on `main_store` if it has not been recorded
    /// before. This occurs when a document is first downloaded before any
    /// drag event has taken place.
    pub async fn record_if_incomplete(
        &mut self,
        main_store: &CsbMainStore,
    ) -> Result<(), AppError> {
        if !self.is_complete() {
            main_store
                .update(CsbMainAction::UpdateListOrder(self.stream_ids()))
                .await?;

            self.groups
                .iter_mut()
                .zip(1..)
                .for_each(|(group, position)| group.position = Some(position));
        }

        Ok(())
    }
}

/// The numbering of the election's imported groups, as recorded on the main
/// store.
pub async fn list_numbering(
    registry: &StoreRegistry<CsbStoreData>,
    main_store: &CsbMainStream,
) -> Result<ListNumbering, AppError> {
    let groups: Vec<CsbPoliticalGroup> = registry
        .stores_for_election(main_store.election)
        .await?
        .iter()
        .map(CsbPoliticalGroup::new_from_csb_store)
        .collect();

    Ok(ListNumbering::new(
        &groups,
        &main_store.registered_political_groups(),
        &main_store.list_order(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    use crate::{
        ElectoralDistrict,
        structs::{
            candidate_lists::CandidateListId, csb::sample_registered_political_group,
            list_designation::ListDesignation, political_groups::PoliticalGroup,
        },
    };

    /// An undeleted group named `appellation` with one list in `districts`.
    fn group(appellation: &str, districts: Vec<ElectoralDistrict>) -> CsbPoliticalGroup {
        CsbPoliticalGroup {
            candidate_list_districts: HashMap::from([(
                CandidateListId::new(),
                districts.into_iter().collect(),
            )]),
            ..CsbPoliticalGroup::sample(appellation)
        }
    }

    fn names(groups: &[NumberedGroup]) -> Vec<(&str, Option<usize>)> {
        groups
            .iter()
            .map(|group| (group.appellation.as_str(), group.position))
            .collect()
    }

    #[test]
    fn seated_registered_groups_start_first_most_votes_first() {
        let groups = [
            group("Klein", vec![ElectoralDistrict::Groningen]),
            group("groot", vec![ElectoralDistrict::Groningen]),
            group("Nieuw", vec![ElectoralDistrict::Groningen]),
            group("Ongeregistreerd", vec![ElectoralDistrict::Groningen]),
        ];
        let registered = [
            sample_registered_political_group("Klein", 100, 1),
            // Matched ignoring case.
            sample_registered_political_group("Groot", 5000, 7),
            // Registered without a seat: numbered by lot, votes still shown.
            sample_registered_political_group("Nieuw", 50, 0),
        ];

        let numbering = ListNumbering::new(&groups, &registered, &[]);

        assert_eq!(
            names(&numbering.groups),
            [
                ("groot", Some(1)),
                ("Klein", Some(2)),
                ("Nieuw", None),
                ("Ongeregistreerd", None)
            ]
        );
        let results: Vec<_> = numbering
            .groups
            .iter()
            .map(|g| (g.numbered_on_votes, g.previous_votes, g.previous_seats))
            .collect();
        assert_eq!(
            results,
            [
                (true, Some(5000), Some(7)),
                (true, Some(100), Some(1)),
                (false, Some(50), Some(0)),
                (false, None, None)
            ]
        );
        assert_eq!(numbering.on_votes().count(), 2);
        assert_eq!(numbering.by_lot().count(), 2);
    }

    /// A combined list named `appellation` whose name authorisations carry
    /// `legal_names`, with one list in Groningen.
    fn combined(appellation: &str, legal_names: &[&str]) -> CsbPoliticalGroup {
        CsbPoliticalGroup {
            political_group: PoliticalGroup {
                list_designation: Some(ListDesignation::Combined {
                    registrations: Vec::new(),
                }),
                ..group(appellation, vec![ElectoralDistrict::Groningen]).political_group
            },
            legal_names: legal_names
                .iter()
                .map(|name| name.parse().unwrap())
                .collect(),
            ..group(appellation, vec![ElectoralDistrict::Groningen])
        }
    }

    /// A combined list is numbered on the votes of its seated parties added
    /// up (Kieswet Art. I 14, tweede lid); the votes of a party without a
    /// seat do not count, and a combination without any seat goes by lot.
    #[test]
    fn combined_lists_are_numbered_on_the_votes_of_their_seated_parties() {
        let groups = [
            group("Solo", vec![ElectoralDistrict::Groningen]),
            // 300 + 100: more than Solo's 350.
            combined("Beide/Zetels", &["Vereniging Beide", "Vereniging Zetels"]),
            // Only Klein's 40 count: Groot's 500 came without a seat.
            combined("Groot/Klein", &["Vereniging Groot", "Vereniging Klein"]),
            // No seat at all: by lot, however many votes.
            combined("Nieuw/Nieuwer", &["Vereniging Nieuw", "Vereniging Nieuwer"]),
        ];
        let registered = [
            sample_registered_political_group("Solo", 350, 3),
            sample_registered_political_group("Beide", 300, 2),
            sample_registered_political_group("Zetels", 100, 1),
            sample_registered_political_group("Groot", 500, 0),
            sample_registered_political_group("Klein", 40, 1),
            sample_registered_political_group("Nieuw", 600, 0),
            sample_registered_political_group("Nieuwer", 200, 0),
        ];

        let numbering = ListNumbering::new(&groups, &registered, &[]);

        assert_eq!(
            names(&numbering.groups),
            [
                ("Beide/Zetels", Some(1)),
                ("Solo", Some(2)),
                ("Groot/Klein", Some(3)),
                ("Nieuw/Nieuwer", None),
            ]
        );
        let results: Vec<_> = numbering
            .groups
            .iter()
            .map(|g| (g.previous_votes, g.previous_seats))
            .collect();
        assert_eq!(
            results,
            [
                (Some(400), Some(3)),
                (Some(350), Some(3)),
                (Some(40), Some(1)),
                (Some(800), Some(0)),
            ]
        );
    }

    #[test]
    fn unrecorded_lot_order_is_most_districts_first_then_alphabetical() {
        let groups = [
            group("Beta", vec![ElectoralDistrict::Groningen]),
            group(
                "Alpha",
                vec![ElectoralDistrict::Groningen, ElectoralDistrict::Drenthe],
            ),
            group("Gamma", vec![ElectoralDistrict::Groningen]),
        ];

        let numbering = ListNumbering::new(&groups, &[], &[]);

        assert_eq!(
            names(&numbering.groups),
            [("Alpha", None), ("Beta", None), ("Gamma", None)]
        );
        assert_eq!(numbering.groups[0].district_count, 2);
    }

    /// The recorded order wins over the starting order, seated groups
    /// included; every group then has its number.
    #[test]
    fn recorded_order_numbers_every_group() {
        let seated = group("Zetel", vec![ElectoralDistrict::Groningen]);
        let first = group("Eerste", vec![ElectoralDistrict::Groningen]);
        let second = group("Tweede", vec![ElectoralDistrict::Groningen]);
        let order = [second.stream_id, seated.stream_id, first.stream_id];
        let registered = [sample_registered_political_group("Zetel", 100, 1)];

        let numbering = ListNumbering::new(&[seated, first, second], &registered, &order);

        assert_eq!(
            names(&numbering.groups),
            [("Tweede", Some(1)), ("Zetel", Some(2)), ("Eerste", Some(3))]
        );
        assert_eq!(numbering.stream_ids(), order);
        assert_eq!(
            names(&numbering.on_votes().cloned().collect::<Vec<_>>()),
            [("Zetel", Some(2))]
        );
    }

    #[test]
    fn seated_group_below_a_group_by_lot_is_detected() {
        let seated = group("Zetel", vec![ElectoralDistrict::Groningen]);
        let other_seated = group("Ook zetel", vec![ElectoralDistrict::Groningen]);
        let by_lot = group("Loting", vec![ElectoralDistrict::Groningen]);
        let (a, b, c) = (seated.stream_id, other_seated.stream_id, by_lot.stream_id);
        let groups = [seated, other_seated, by_lot];
        let registered = [
            sample_registered_political_group("Zetel", 100, 1),
            sample_registered_political_group("Ook zetel", 50, 1),
        ];
        let misordered = |order: &[StreamId]| {
            ListNumbering::new(&groups, &registered, order).has_seated_group_below_lot()
        };

        assert!(!misordered(&[]));
        // Seated groups may swap places among themselves.
        assert!(!misordered(&[b, a, c]));
        assert!(misordered(&[a, c, b]));
        assert!(misordered(&[c, a, b]));
        assert!(!ListNumbering::default().has_seated_group_below_lot());
    }

    #[test]
    fn groups_missing_from_the_recorded_order_follow_it() {
        let recorded = group("Opgenomen", vec![ElectoralDistrict::Groningen]);
        let added = group(
            "Nieuw",
            vec![ElectoralDistrict::Groningen, ElectoralDistrict::Drenthe],
        );
        let order = [StreamId::new(), recorded.stream_id];

        let numbering = ListNumbering::new(&[added, recorded], &[], &order);

        assert_eq!(
            names(&numbering.groups),
            [("Opgenomen", Some(1)), ("Nieuw", Some(2))]
        );
    }

    #[test]
    fn deleted_groups_and_groups_without_a_valid_list_are_not_numbered() {
        let deleted = CsbPoliticalGroup {
            is_deleted: true,
            ..group("Weg", vec![ElectoralDistrict::Groningen])
        };
        let without_lists = CsbPoliticalGroup {
            candidate_list_districts: HashMap::new(),
            ..group("Leeg", vec![])
        };
        let registered = [sample_registered_political_group("Weg", 100, 1)];

        let numbering = ListNumbering::new(&[deleted, without_lists], &registered, &[]);

        assert!(numbering.groups.is_empty());
    }

    #[test]
    fn blank_lists_are_numbered_by_lot_even_when_registered() {
        let blank = CsbPoliticalGroup {
            political_group: PoliticalGroup {
                appellation: Some("Blanco Partij".parse().unwrap()),
                list_designation: Some(ListDesignation::Blank),
                ..Default::default()
            },
            ..group("Blanco Partij", vec![ElectoralDistrict::Groningen])
        };
        let registered = [sample_registered_political_group("Blanco Partij", 100, 1)];

        let numbering = ListNumbering::new(&[blank], &registered, &[]);

        assert_eq!(names(&numbering.groups), [("Blanco", None)]);
        assert!(!numbering.groups[0].numbered_on_votes);
        assert_eq!(numbering.groups[0].previous_votes, None);
        assert_eq!(numbering.groups[0].previous_seats, None);
    }
}
