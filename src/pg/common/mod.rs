//! Shared domain primitives and common pages.
//!
//! Scope: re-exports of the shared value types (`src/structs/common`), shared
//! extractors, and common pages such as index and language switching.
mod extractors;
mod forms;
mod pages;
mod paths;

pub use forms::{
    DutchAddressForm, FullNameForm, InternationalAddressForm, MinimalNameForm, SelectElectionForm,
};

pub use pages::{always_public_router, browser_session_router, not_found, router, unreadable_data};
#[cfg(not(web))]
pub use pages::{auth_failure_response, public_router, session_only_router};
pub use paths::{
    HideDownloadWarningPath, LoginStartPath, LogoutPath, PgIndexPath, SelectElectionPath,
    SessionExpiryPath, SwitchElectionPath, SwitchLanguagePath,
};
