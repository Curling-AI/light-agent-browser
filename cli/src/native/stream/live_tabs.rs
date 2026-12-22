//! Fork: keeps the stream's `tabs` message current between commands.
//!
//! The end of every command broadcasts the tab list. A popup, a navigation, or a
//! title change that happens on its own reaches the daemon's list through the
//! 100 ms background tick, and `sync` broadcasts it from there.

use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::native::actions::DaemonState;
use crate::native::browser::{should_track_target, BrowserManager};
use crate::native::cdp::types::GetTargetsResult;

const TITLE_INTERVAL: Duration = Duration::from_secs(1);
/// The tick holds the state lock, so this is what a command may wait for it.
const TITLE_DEADLINE: Duration = Duration::from_millis(250);

/// What `sync` remembers between ticks. It lives in the server, so a restarted
/// stream starts over.
#[derive(Default)]
pub(super) struct Sent {
    /// The last list sent for a CDP browser. `last_tabs` cannot stand in for it:
    /// the CDP loop also writes URLs there.
    pub(super) tabs: Vec<Value>,
    titles_read: Option<Instant>,
}

/// Broadcasts the tab list if it differs from the last one the daemon sent.
/// Leaves every notice the agent has yet to receive in its queue.
pub(crate) async fn sync(state: &mut DaemonState) {
    let (Some(server), Some(browser)) = (&state.stream_server, &mut state.browser) else {
        return;
    };
    if !server.has_clients().await {
        return;
    }
    let mut sent = server.sent.lock().await;
    if sent
        .titles_read
        .is_none_or(|at| at.elapsed() >= TITLE_INTERVAL)
    {
        sent.titles_read = Some(Instant::now());
        read_titles(browser).await;
    }
    let tabs = browser.tab_list();
    if sent.tabs == tabs {
        return;
    }
    drop(sent);
    let session_id = browser.active_session_id().ok().map(str::to_string);
    server
        .bind_cdp_session_and_broadcast_tabs(session_id, &tabs)
        .await;
}

/// Chrome announces a navigation before the document has a title and sends nothing
/// when it gets one. The browser process answers, so a page blocked by a dialog
/// does not hold this up.
// shortcut: a remote browser slower than the deadline keeps the announced title, raise it if one is streamed
async fn read_titles(browser: &mut BrowserManager) {
    let no_params = json!({});
    let request = browser.client.send_command_typed::<_, GetTargetsResult>(
        "Target.getTargets",
        &no_params,
        None,
    );
    let Ok(Ok(targets)) = tokio::time::timeout(TITLE_DEADLINE, request).await else {
        return;
    };
    for target in &targets.target_infos {
        if should_track_target(target) && !target.title.is_empty() {
            browser.update_page_target_info(target);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::actions::tests::mock_cdp;
    use crate::native::cdp::client::CdpClient;
    use crate::native::stream::{IdleActivity, StreamServer};
    use std::sync::Arc;
    use tokio::sync::broadcast::Receiver;

    /// A session with one tab, `T-S1`, and `clients` stream clients.
    async fn session(client: CdpClient, clients: usize) -> (DaemonState, Receiver<String>) {
        let idle = Arc::new(IdleActivity::new());
        let (server, _slot) = StreamServer::start_without_client(0, "live".into(), true, idle)
            .await
            .unwrap();
        *server.client_count.lock().await = clients;
        let messages = server.frame_tx.subscribe();
        let mut browser = BrowserManager::for_test(client, String::new());
        browser.seed_page("S1");
        let mut state = DaemonState::new();
        state.stream_server = Some(Arc::new(server));
        state.browser = Some(browser);
        (state, messages)
    }

    fn target(url: &str, title: &str) -> Value {
        json!({ "targetId": "T-S1", "type": "page", "url": url, "title": title })
    }

    fn change_tab(state: &mut DaemonState, url: &str, title: &str) {
        let info = serde_json::from_value(target(url, title)).unwrap();
        let browser = state.browser.as_mut().unwrap();
        assert!(browser.update_page_target_info(&info));
    }

    /// The first tab of the one `tabs` message waiting in the stream.
    fn only_message(messages: &mut Receiver<String>) -> Value {
        let message: Value = serde_json::from_str(&messages.try_recv().unwrap()).unwrap();
        assert!(messages.is_empty(), "one change, one message");
        assert_eq!(message["type"], "tabs");
        message["tabs"][0].clone()
    }

    #[tokio::test]
    async fn a_changed_list_is_sent_once() {
        let (client, _) = mock_cdp(|_| Ok(json!({ "targetInfos": [] }))).await;
        let (mut state, mut messages) = session(client, 1).await;
        change_tab(&mut state, "https://a.test/", "A");
        sync(&mut state).await;
        assert_eq!(only_message(&mut messages)["title"], "A");

        // The CDP loop writes the URL it saw into `last_tabs` (publish_url).
        let server = state.stream_server.clone().unwrap();
        server.last_tabs.write().await[0]["url"] = json!("https://a.test/#newer");
        sync(&mut state).await;
        assert!(messages.is_empty(), "the daemon's list did not change");

        change_tab(&mut state, "https://b.test/", "B");
        sync(&mut state).await;
        assert_eq!(only_message(&mut messages)["url"], "https://b.test/");
    }

    #[tokio::test]
    async fn without_a_client_nothing_is_asked_or_sent() {
        let (client, calls) = mock_cdp(|_| Ok(json!({ "targetInfos": [] }))).await;
        let (mut state, messages) = session(client, 0).await;
        sync(&mut state).await;
        assert!(messages.is_empty());
        assert!(calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn titles_are_read_once_a_second_and_an_empty_one_is_ignored() {
        let answers = std::sync::Mutex::new(vec!["", "Own title"]);
        let (client, calls) = mock_cdp(move |_| {
            let title = answers.lock().unwrap().pop().unwrap();
            Ok(json!({ "targetInfos": [target("https://a.test/", title)] }))
        })
        .await;
        let (mut state, mut messages) = session(client, 1).await;
        change_tab(&mut state, "https://a.test/", "a.test");
        sync(&mut state).await;
        assert_eq!(only_message(&mut messages)["title"], "Own title");
        sync(&mut state).await;
        assert_eq!(
            calls.lock().unwrap().len(),
            1,
            "asked again within a second"
        );

        let server = state.stream_server.clone().unwrap();
        server.sent.lock().await.titles_read = None;
        sync(&mut state).await;
        assert_eq!(calls.lock().unwrap().len(), 2);
        assert!(messages.is_empty(), "an empty title replaced the known one");
    }

    #[tokio::test]
    async fn a_browser_that_does_not_answer_delays_the_tick_only_briefly() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let mute = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let _ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            std::future::pending::<()>().await
        });
        let client = CdpClient::connect(&url).await.unwrap();
        let (mut state, mut messages) = session(client, 1).await;
        change_tab(&mut state, "https://a.test/", "A");
        tokio::time::timeout(Duration::from_secs(5), sync(&mut state))
            .await
            .expect("the tick gives up long before the CDP command timeout");
        assert_eq!(only_message(&mut messages)["title"], "A");
        mute.abort();
    }
}
