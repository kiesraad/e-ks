use crate::{
    Locale, id_newtype,
    structs::{
        audit_log::audit_fields,
        common::{FullName, LegalName, PotentialProblems, Problematic, Problems, Severity},
        list_designation::ListDesignationKind,
    },
    trans,
};
use serde::{Deserialize, Serialize};

id_newtype!(pub struct NameAuthorisationId);

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(PartialEq))]
pub struct NameAuthorisation {
    pub id: NameAuthorisationId,
    pub name: FullName,
    pub legal_name: LegalName,
}

audit_fields!(NameAuthorisation {
    id: skip,
    name: flatten,
    legal_name: leaf(LegalName),
});

impl Problematic<()> for NameAuthorisation {
    fn get_problems(&self, _: ()) -> Problems {
        Problems::merge(vec![
            self.name.get_problems(Severity::Warn),
            self.legal_name.get_problems(()),
        ])
    }
}

impl NameAuthorisation {
    pub fn get_duplicate_name_problem<'a>(
        name_authorisations: impl IntoIterator<Item = &'a Self>,
    ) -> Option<PotentialProblems> {
        let mut seen = std::collections::HashSet::new();
        name_authorisations
            .into_iter()
            .filter(|na| !na.legal_name.is_empty())
            .any(|na| !seen.insert(na.legal_name.to_lowercase()))
            .then_some(PotentialProblems::DuplicateLegalNames)
    }

    pub fn get_size_problems(
        list_designation: Option<ListDesignationKind>,
        name_authorisation_count: usize,
    ) -> Option<PotentialProblems> {
        match list_designation.unwrap_or(ListDesignationKind::Standalone) {
            ListDesignationKind::Standalone if name_authorisation_count > 1 => {
                Some(PotentialProblems::TooManyAuthorizedNames {
                    count: name_authorisation_count - 1,
                })
            }
            ListDesignationKind::Standalone if name_authorisation_count < 1 => {
                Some(PotentialProblems::NoAuthorisedName)
            }
            ListDesignationKind::Combined if name_authorisation_count < 2 => {
                Some(PotentialProblems::TooFewAuthorizedNames {
                    count: 2 - name_authorisation_count,
                })
            }
            _ => None,
        }
    }

    pub fn display(&self, locale: &Locale) -> String {
        format!(
            "{} ({})",
            self.name.display(),
            trans!("political_group.authorised_agent", locale)
        )
    }
}
