use std::{future::Future, time::Duration};

use tokio::time::{Instant, sleep};

use super::AccessToken;
use crate::{Error, ErrorKind};

/// The wait before each request for the token.
pub(super) const INTERVAL: Duration = Duration::from_secs(5);
/// How long new requests for the token are started.
pub(super) const BUDGET: Duration = Duration::from_secs(600);

/// Calls `fetch` every [`INTERVAL`] until it returns a token or fails.
///
/// The budget is checked before each wait, as in the TypeScript SDK. A request that
/// starts within the budget is awaited to its end, so a token can arrive after the
/// budget has passed. Dropping the returned future stops the wait or the request in
/// progress.
pub(super) async fn poll<F, Fut>(mut fetch: F) -> Result<AccessToken, Error>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Option<AccessToken>, Error>>,
{
    let start = Instant::now();
    while start.elapsed() < BUDGET {
        sleep(INTERVAL).await;
        if let Some(token) = fetch().await? {
            return Ok(token);
        }
    }
    Err(Error::new(
        ErrorKind::AuthorizationTimedOut,
        format!("Polling timed out after {} seconds. User may not have completed authorization.", BUDGET.as_secs()),
    ))
}
