//! Fork: several tabs on Lightpanda.
//!
//! Lightpanda 1.0.4 and newer serve several page targets on one CDP
//! connection, so `tab new` and `click --new-tab` work as they do on Chrome.
//! Three differences remain, and this module holds the fork's answer to each:
//!
//! - When browser-level `Target.setAutoAttach` is on (the daemon turns it on
//!   for `--allowed-domains` and proxy credentials), Lightpanda attaches a new
//!   target on its own. A second `Target.attachToTarget` gets a second session,
//!   but Lightpanda sends the page's `Page.*` events, and even the reply to
//!   `Page.navigate`, only to the first one, so a load wait on the second
//!   session never ends. `tab_new` adopts the auto-attached session instead.
//! - Older Lightpanda builds refuse a second target with `TargetAlreadyLoaded`;
//!   [`explain_create_target_error`] says to upgrade.
//! - Every Lightpanda page reports itself visible and keeps running in the
//!   background, so a tab cannot be frozen ([`FROZEN_TAB_ERROR`]).
//! - Lightpanda target ids (`FID-0000000002`) are shaped like tab labels, so
//!   `tab <targetId>` falls back to them when no label matches
//!   ([`is_target_id`]).
//! - Lightpanda has one browser context, so `window new`, which opens a
//!   window with its own cookies and storage, cannot work
//!   ([`explain_create_context_error`]).

use serde_json::Value;
use tokio::sync::mpsc;

use super::cdp::types::CdpEvent;

/// Events that announce an auto-attached session.
pub const ATTACH_EVENTS: &[&str] = &["Target.attachedToTarget"];

/// Returns the session Lightpanda auto-attached to `target_id`, from the
/// events received so far. Lightpanda emits `Target.attachedToTarget` before it
/// answers `Target.createTarget`, so the event is already queued when this runs.
pub fn auto_attached_session(
    events: &mut mpsc::UnboundedReceiver<CdpEvent>,
    target_id: &str,
) -> Option<String> {
    let mut found = None;
    while let Ok(event) = events.try_recv() {
        if found.is_none() {
            found = attached_session_for(&event.params, target_id);
        }
    }
    found
}

fn attached_session_for(params: &Value, target_id: &str) -> Option<String> {
    let info = params.get("targetInfo")?;
    if info.get("targetId").and_then(Value::as_str) != Some(target_id)
        || info.get("type").and_then(Value::as_str) != Some("page")
    {
        return None;
    }
    params
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Replaces Lightpanda's `TargetAlreadyLoaded` refusal of a second page with
/// what to do about it. Other errors pass through.
pub fn explain_create_target_error(error: String) -> String {
    if error.contains("TargetAlreadyLoaded") {
        "This Lightpanda build opens one page per session, so it cannot open a second tab. Lightpanda 1.0.4 and newer open several; run `agent-browser install` to get the pinned release. Until then, use `open <url>` to replace the page, a separate `--session` for a page in parallel, or `--engine chrome`.".to_string()
    } else {
        error
    }
}

/// Whether `s` is a Lightpanda page target id, such as `FID-0000000002`.
pub fn is_target_id(s: &str) -> bool {
    s.strip_prefix("FID-")
        .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

/// Replaces Lightpanda's refusal of a second browser context, which
/// `window new` needs, with what to do instead. Other errors pass through.
pub fn explain_create_context_error(error: String) -> String {
    if error.contains("more than one browser context") {
        "Lightpanda has one browser context per session, so `window new` cannot open a window with its own cookies and storage. Use `tab new` for another page that shares them, a separate `--session` for isolated state, or `--engine chrome`.".to_string()
    } else {
        error
    }
}

/// Lightpanda pages report themselves visible and keep running in the
/// background, so `tab keep frozen` has nothing to freeze.
pub const FROZEN_TAB_ERROR: &str = "Lightpanda cannot freeze a tab: its background tabs keep running. Use `tab keep live` or the default mode, or `--engine chrome` to freeze tabs.";

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn attached(session_id: &str, target_id: &str, target_type: &str) -> CdpEvent {
        CdpEvent {
            method: "Target.attachedToTarget".to_string(),
            params: json!({
                "sessionId": session_id,
                "targetInfo": { "targetId": target_id, "type": target_type },
                "waitingForDebugger": false,
            }),
            session_id: None,
        }
    }

    #[test]
    fn adopts_the_session_attached_to_the_new_page() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        tx.send(attached("SID-1", "FID-1", "page")).unwrap();
        tx.send(attached("SID-2", "FID-2", "page")).unwrap();
        tx.send(attached("SID-3", "FID-2", "page")).unwrap();
        assert_eq!(
            auto_attached_session(&mut rx, "FID-2").as_deref(),
            Some("SID-2")
        );
        assert!(rx.try_recv().is_err(), "the queue is drained");
    }

    #[test]
    fn ignores_other_targets_and_non_pages() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        tx.send(attached("SID-1", "FID-1", "page")).unwrap();
        tx.send(attached("SID-2", "FID-2", "iframe")).unwrap();
        assert_eq!(auto_attached_session(&mut rx, "FID-2"), None);
        assert_eq!(auto_attached_session(&mut rx, "FID-3"), None);
    }

    #[test]
    fn recognizes_lightpanda_target_ids() {
        assert!(is_target_id("FID-0000000002"));
        assert!(!is_target_id("FID-"));
        assert!(!is_target_id("FID-12a"));
        assert!(!is_target_id("docs"));
    }

    #[test]
    fn explains_the_single_browser_context() {
        let explained = explain_create_context_error(
            "CDP error (Target.createBrowserContext): Cannot have more than one browser context at a time".to_string(),
        );
        assert!(explained.contains("`tab new`"), "{explained}");
        assert_eq!(
            explain_create_context_error("CDP error: other".to_string()),
            "CDP error: other"
        );
    }

    #[test]
    fn explains_target_already_loaded_only() {
        let explained = explain_create_target_error(
            "CDP error (Target.createTarget): TargetAlreadyLoaded".to_string(),
        );
        assert!(explained.contains("1.0.4"), "{explained}");
        assert!(explained.contains("agent-browser install"), "{explained}");
        assert_eq!(
            explain_create_target_error("CDP error: other".to_string()),
            "CDP error: other"
        );
    }
}
