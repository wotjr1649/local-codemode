//! The end-of-session check both Gateway session harnesses use for the serve task.

use std::time::Duration;

use tokio::task::JoinHandle;
use tokio::time::timeout;

/// Waits at most 3 s for the serve task to end after the Host EOF. Ok carries the task's output; Err says why it did
/// not end: it was still running at the bound, or it failed to join. The caller cleans up before it asserts.
pub async fn serve_ended<T>(serve: &mut JoinHandle<T>) -> Result<T, String> {
    match timeout(Duration::from_secs(3), serve).await {
        Ok(Ok(end)) => Ok(end),
        Ok(Err(e)) => Err(format!("the Gateway serve task failed to join: {e}")),
        Err(_) => Err("the Gateway serve task did not end within 3 s".to_owned()),
    }
}
