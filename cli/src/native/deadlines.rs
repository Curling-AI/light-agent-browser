//! Fork: commands that finish before their caller stops waiting.
//!
//! Upstream bounds a navigation and its load by one deadline. When
//! `Page.navigate` itself runs out of time, as against a site that accepted
//! the connection and never answers, the tab still kept loading behind the
//! next command; the fork stops it. An `eval` stuck in a loop held the page
//! for the whole CDP command timeout, and the wedge recovery after it, past the
//! CLI's 30 s read; the fork gives `Runtime.evaluate` V8's run limit.

use std::time::Duration;

use super::cdp::client::CdpClient;

/// How long V8 lets an `eval` script run before it stops it
/// (`Runtime.evaluate` `timeout`): below the CLI's 30 s, so the caller gets
/// the error and the page stays usable.
pub(crate) const EVAL_RUN_LIMIT_MS: u64 = 20_000;

/// How long `Page.stopLoading` may take after a navigation ran out of time.
const STOP_LOADING_WAIT: Duration = Duration::from_secs(2);

/// Stops the tab of `session_id` loading, after its navigation ran out of
/// time. A failure changes nothing for the caller, who already has the
/// navigation's error.
pub(crate) async fn stop_loading(client: &CdpClient, session_id: &str) {
    let _ = tokio::time::timeout(
        STOP_LOADING_WAIT,
        client.send_command_no_params("Page.stopLoading", Some(session_id)),
    )
    .await;
}

/// The error of an eval V8 stopped at the run limit, which Chrome and
/// Lightpanda both report only as "Internal error"; any other error as it is.
pub(crate) fn eval_error(error: String, elapsed: Duration) -> String {
    let limit = Duration::from_millis(EVAL_RUN_LIMIT_MS);
    if elapsed + Duration::from_millis(500) >= limit && error.contains("Internal error") {
        return format!(
            "Evaluation error: the script ran for {}ms and was stopped. Do not wait in a loop inside eval: use 'wait' for an element or text, then eval",
            EVAL_RUN_LIMIT_MS
        );
    }
    error
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_eval_stopped_at_the_limit_says_so() {
        let stopped = eval_error(
            "CDP error (Runtime.evaluate): Internal error".to_string(),
            Duration::from_millis(EVAL_RUN_LIMIT_MS),
        );
        assert!(stopped.contains("was stopped"), "{stopped}");
        let early = eval_error(
            "CDP error (Runtime.evaluate): Internal error".to_string(),
            Duration::from_millis(50),
        );
        assert_eq!(early, "CDP error (Runtime.evaluate): Internal error");
        let other = eval_error(
            "CDP command timed out: Runtime.evaluate".to_string(),
            Duration::from_millis(EVAL_RUN_LIMIT_MS),
        );
        assert_eq!(other, "CDP command timed out: Runtime.evaluate");
    }

    #[test]
    fn the_eval_limit_fits_the_cli_wait() {
        assert!(Duration::from_millis(EVAL_RUN_LIMIT_MS) < Duration::from_secs(30));
    }
}
