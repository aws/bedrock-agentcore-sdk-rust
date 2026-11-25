use std::{future::Future, time::Duration};

use tokio::time::{Instant, sleep_until};

use super::AccessToken;
use crate::{Error, ErrorKind};

/// The default wait before each request for the token.
pub(super) const INTERVAL: Duration = Duration::from_secs(5);
/// The default time during which new requests for the token are started.
pub(super) const BUDGET: Duration = Duration::from_secs(600);

/// Calls `fetch` every `interval` until it returns a token or fails.
///
/// No request starts after the budget has passed: when the next request would start
/// later, the wait ends with the budget. A request that starts within the budget is
/// awaited to its end, so a token can arrive after the budget has passed. Dropping
/// the returned future stops the wait or the request in progress.
pub(super) async fn poll<F, Fut>(interval: Duration, budget: Duration, mut fetch: F) -> Result<AccessToken, Error>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Option<AccessToken>, Error>>,
{
    // A budget that cannot be added to the clock has no end.
    let deadline = Instant::now().checked_add(budget);
    loop {
        let next = Instant::now() + interval;
        if let Some(deadline) = deadline.filter(|deadline| next > *deadline) {
            sleep_until(deadline).await;
            break;
        }
        sleep_until(next).await;
        if let Some(token) = fetch().await? {
            return Ok(token);
        }
    }
    Err(Error::new(
        ErrorKind::AuthorizationTimedOut,
        format!("Polling timed out after {} seconds. User may not have completed authorization.", budget.as_secs()),
    ))
}
