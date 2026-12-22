use crate::AppRequestState;
use axum::Router;
use axum_extra::routing::RouterExt;

use super::paths::{
    DeletePersonPath, PersonsCreatePath, PersonsPath, UpdatePersonAddressPath, UpdatePersonPath,
    UpdateRepresentativePath,
};

mod create;
mod delete;
mod list;
mod update;
mod update_address;
mod update_representative;

pub fn router<S: AppRequestState>() -> Router<S> {
    Router::new()
        .typed_get(list::list_persons)
        .typed_post(create::create_person_submit)
        .typed_get(create::create_person)
        .typed_get(update::update_person)
        .typed_post(update::update_person_submit)
        .typed_get(update_address::update_person_address)
        .typed_post(update_address::update_person_address_submit)
        .typed_get(update_representative::update_representative)
        .typed_post(update_representative::update_representative_submit)
        .typed_get(delete::delete_person_confirm)
        .typed_post(delete::delete_person)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        structs::{
            common::CountryCode,
            persons::{Person, PersonId},
        },
        test_utils::sample_person,
    };

    #[test]
    fn person_paths_match_expected_routes() {
        let person = sample_person(PersonId::new());

        assert_eq!(Person::list_path().to_string(), "/persons");
        assert_eq!(Person::create_path().to_string(), "/persons/create");
        assert_eq!(
            person.update_path().to_string(),
            format!("/persons/{}/update", person.id)
        );
        assert_eq!(
            person.delete_path().to_string(),
            format!("/persons/{}/delete", person.id)
        );
        assert_eq!(
            person.update_address_path().to_string(),
            format!("/persons/{}/address", person.id)
        );
        assert_eq!(
            person.update_representative_path().to_string(),
            format!("/persons/{}/representative", person.id)
        );
    }

    #[test]
    fn person_after_create_path_depends_on_residence() {
        let mut dutch = sample_person(PersonId::new());
        dutch.personal_data.country = "NL".parse::<CountryCode>().expect("country code");
        let mut foreign = sample_person(PersonId::new());
        foreign.personal_data.country = "BE".parse::<CountryCode>().expect("country code");

        let expected_dutch = format!("/persons/{}/address?&initial=true&success=true", dutch.id);
        let expected_foreign = format!(
            "/persons/{}/representative?&initial=true&success=true",
            foreign.id
        );

        assert_eq!(dutch.after_create_path(), expected_dutch);
        assert_eq!(foreign.after_create_path(), expected_foreign);
    }

    #[test]
    fn person_router_builds() {
        let _router = router::<crate::AppState>();
    }
}
