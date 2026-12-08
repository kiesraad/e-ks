//! Background tasks that also work in the browser build, which has neither a
//! tokio runtime nor threads.

use crate::AppError;

/// Run `task` in the background.
pub(crate) fn spawn(task: impl Future<Output = ()> + Send + 'static) {
    #[cfg(not(web))]
    tokio::spawn(task);
    #[cfg(web)]
    wasm_bindgen_futures::spawn_local(task);
}

/// Run CPU-bound `work` off the async workers; inline in the browser.
pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, AppError> {
    #[cfg(not(web))]
    return tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| AppError::InternalServerError);
    #[cfg(web)]
    Ok(work())
}
