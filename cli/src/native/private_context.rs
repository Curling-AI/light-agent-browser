//! Fork: the pages of a Chrome session on a fresh profile open off the record.
//!
//! Chrome writes what a page sends into its profile directory: the body of a
//! POST into the session file (`Sessions/`) so it can repost it, the fields of
//! a form into the autofill database (`Web Data`), a GET form's URL into
//! `History`, and the pages it received into the HTTP cache. It leaves out the
//! forms with a password field, and nothing else. When agent-browser launches
//! Chrome without `--profile`, that directory is a fresh one under the temp
//! dir, where anyone who can read the temp dir can read it while the browser
//! runs, including a value `fill --sealed` kept out of every response.
//!
//! A browser context created over CDP is off the record: Chrome keeps its
//! history, cache, cookies, and sessions in memory and writes none of them to
//! the profile. So on a fresh profile agent-browser creates one such context
//! at launch, opens the session's first page in it, and closes the empty tab
//! Chrome opened in its default context. Every page agent-browser opens later
//! names the context (`tab new`, a replacement for a closed last tab, the
//! scratch page `state save` reads storage with), and so do the browser-wide
//! download and permission settings. Pages a page opens stay in it. `window
//! new` already creates a context of its own, off the record too.
//!
//! A `--profile` launch keeps Chrome's default context, because keeping what
//! the browser writes is the point of a profile, and so does a launch with
//! extensions, which do not run off the record unless allowed there.

use serde_json::{json, Value};

use super::cdp::client::CdpClient;
use super::cdp::types::{GetTargetsResult, TargetInfo};

/// Creates the session's off-the-record context and records it on `client`.
pub async fn open(client: &CdpClient) -> Result<(), String> {
    let created = client
        .send_command("Target.createBrowserContext", Some(json!({})), None)
        .await?;
    let context_id = created
        .get("browserContextId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or("Chrome created no browser context for the session's pages")?;
    client.set_page_context(context_id.to_string());
    Ok(())
}

/// For a session that attaches over CDP to a Chrome on this machine: when
/// every page the browser shows sits in one context created over CDP, as in a
/// browser another session launched on a fresh profile, the session's pages
/// open there too, so sessions sharing a browser share its cookies and
/// storage. A remote browser or a provider keeps Chrome's default context.
pub async fn adopt(client: &CdpClient, ws_url: &str) {
    if client.page_context().is_some() || !is_loopback(ws_url) {
        return;
    }
    let Ok(result) = client
        .send_command_typed::<_, GetTargetsResult>("Target.getTargets", &json!({}), None)
        .await
    else {
        return;
    };
    let Ok(contexts) = client
        .send_command_no_params("Target.getBrowserContexts", None)
        .await
    else {
        return;
    };
    let created: Vec<String> = contexts
        .get("browserContextIds")
        .and_then(Value::as_array)
        .map(|ids| {
            ids.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if let Some(context) = shared_context(&result.target_infos, &created) {
        client.set_page_context(context);
    }
}

fn is_loopback(ws_url: &str) -> bool {
    url::Url::parse(ws_url)
        .ok()
        .and_then(|url| {
            url.host().map(|host| match host {
                url::Host::Domain(name) => name.eq_ignore_ascii_case("localhost"),
                url::Host::Ipv4(ip) => ip.is_loopback(),
                url::Host::Ipv6(ip) => ip.is_loopback(),
            })
        })
        .unwrap_or(false)
}

/// The created context every tracked page sits in, if there is one.
fn shared_context(targets: &[TargetInfo], created: &[String]) -> Option<String> {
    let mut pages = targets
        .iter()
        .filter(|target| super::browser::should_track_target(target));
    let context = pages.next()?.browser_context_id.clone()?;
    if !created.contains(&context) {
        return None;
    }
    pages
        .all(|target| target.browser_context_id.as_deref() == Some(context.as_str()))
        .then_some(context)
}

/// Whether a page target is one of the session's: in its context, when it has
/// one.
pub fn owns(client: &CdpClient, target: &TargetInfo) -> bool {
    in_context(client.page_context().as_deref(), target)
}

fn in_context(context: Option<&str>, target: &TargetInfo) -> bool {
    match context {
        Some(context) => target.browser_context_id.as_deref() == Some(context),
        None => true,
    }
}

/// Closes the pages outside the session's context, which at launch is the
/// empty tab Chrome opens in its default context. Run it once the session has
/// a page of its own: Chrome may quit when its last window closes.
pub async fn close_other_pages(client: &CdpClient) {
    if client.page_context().is_none() {
        return;
    }
    let Ok(result) = client
        .send_command_typed::<_, GetTargetsResult>("Target.getTargets", &json!({}), None)
        .await
    else {
        return;
    };
    for target in result.target_infos {
        if target.target_type == "page" && !owns(client, &target) {
            let _ = client
                .send_command(
                    "Target.closeTarget",
                    Some(json!({ "targetId": target.target_id })),
                    None,
                )
                .await;
        }
    }
}

/// Adds `browserContextId` to the parameters of a browser-wide command, such
/// as `Browser.setDownloadBehavior`, when the session has a context: without
/// it the command applies to Chrome's default context, which has no pages.
pub fn with_context(client: &CdpClient, params: Value) -> Value {
    add_context(client.page_context(), params)
}

fn add_context(context: Option<String>, mut params: Value) -> Value {
    if let (Some(context), Some(object)) = (context, params.as_object_mut()) {
        object.insert("browserContextId".to_string(), json!(context));
    }
    params
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(context: Option<&str>) -> TargetInfo {
        TargetInfo {
            target_id: "T".to_string(),
            target_type: "page".to_string(),
            title: String::new(),
            url: "about:blank".to_string(),
            attached: None,
            browser_context_id: context.map(str::to_string),
            opener_id: None,
        }
    }

    #[test]
    fn browser_wide_commands_name_the_context_only_when_there_is_one() {
        assert_eq!(
            add_context(Some("C1".to_string()), json!({ "behavior": "default" })),
            json!({ "behavior": "default", "browserContextId": "C1" })
        );
        assert_eq!(
            add_context(None, json!({ "behavior": "default" })),
            json!({ "behavior": "default" })
        );
    }

    #[test]
    fn create_target_names_the_context_only_when_set() {
        let plain = super::super::cdp::types::CreateTargetParams {
            url: "about:blank".to_string(),
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_value(&plain).unwrap(),
            json!({ "url": "about:blank" })
        );
        let private = super::super::cdp::types::CreateTargetParams {
            url: "about:blank".to_string(),
            browser_context_id: Some("C1".to_string()),
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_value(&private).unwrap(),
            json!({ "url": "about:blank", "browserContextId": "C1" })
        );
    }

    #[test]
    fn a_session_with_a_context_owns_only_the_pages_in_it() {
        assert!(in_context(Some("C1"), &target(Some("C1"))));
        assert!(!in_context(Some("C1"), &target(None)));
        assert!(!in_context(Some("C1"), &target(Some("C2"))));
    }

    #[test]
    fn an_attached_session_adopts_the_one_created_context_holding_every_page() {
        let created = vec!["C1".to_string()];
        assert_eq!(
            shared_context(&[target(Some("C1")), target(Some("C1"))], &created),
            Some("C1".to_string())
        );
        // A page in Chrome's default context (an id Chrome did not list as
        // created) keeps the default.
        assert_eq!(
            shared_context(&[target(Some("C1")), target(Some("D0"))], &created),
            None
        );
        assert_eq!(shared_context(&[target(Some("D0"))], &created), None);
        assert_eq!(shared_context(&[], &created), None);
    }

    #[test]
    fn only_a_browser_on_this_machine_is_adopted_from() {
        assert!(is_loopback("ws://127.0.0.1:9222/devtools/browser/x"));
        assert!(is_loopback("ws://localhost:9222/devtools/browser/x"));
        assert!(is_loopback("ws://[::1]:9222/devtools/browser/x"));
        assert!(!is_loopback("wss://brd.superproxy.io:9222"));
        assert!(!is_loopback("ws://10.0.0.5:9222/devtools/browser/x"));
        assert!(!is_loopback("not a url"));
    }

    #[test]
    fn a_session_without_a_context_owns_every_page() {
        assert!(in_context(None, &target(None)));
        assert!(in_context(None, &target(Some("C2"))));
    }
}
