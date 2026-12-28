//! Fork: keeps the stream's `tabs` message current between commands.
//!
//! The end of a command broadcasts the tab list, unless the command was refused
//! before it ran or `sealed::gate` answered it (`fill --sealed`, `get origin`). A
//! popup, a navigation, or a title change that happens on its own reaches the
//! daemon's list through the 100 ms background tick, and `sync` broadcasts it
//! from there.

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
///
/// Obscura answers with the title the page had when it loaded, which would undo
/// a newer one that a command read, so only its address is taken: it sends no
/// event for `pushState` or a new fragment.
// shortcut: a remote browser slower than the deadline keeps the announced title, raise it if one is streamed
// shortcut: an Obscura attached over CDP reports itself as Chrome and its title is still taken, keep the known one once it can be told apart
async fn read_titles(browser: &mut BrowserManager) {
    let no_params = json!({});
    let request = browser.client.send_command_typed::<_, GetTargetsResult>(
        "Target.getTargets",
        &no_params,
        None,
    );
    let Ok(Ok(mut targets)) = tokio::time::timeout(TITLE_DEADLINE, request).await else {
        return;
    };
    if browser.owns_obscura_process() {
        for page in browser.pages_list() {
            for target in &mut targets.target_infos {
                if target.target_id == page.target_id {
                    target.title.clone_from(&page.title);
                }
            }
        }
    }
    for target in &targets.target_infos {
        if should_track_target(target) {
            browser.update_page_target_info(target);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::actions::tests::{mock_cdp, silent_key_server};
    use crate::native::cdp::client::CdpClient;
    use crate::native::sealed::tests::seal_here;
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
    async fn titles_are_read_once_a_second_and_a_cleared_one_is_sent() {
        let answers = std::sync::Mutex::new(vec![
            // A page that is leaving and blocks has no address.
            target("", "Leaving"),
            target("https://a.test/#next", ""),
            target("https://a.test/", "Own title"),
        ]);
        let (client, calls) = mock_cdp(move |_| {
            let answer = answers.lock().unwrap().pop().unwrap();
            Ok(json!({ "targetInfos": [answer] }))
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
        let tab = only_message(&mut messages);
        assert_eq!(tab["title"], "");
        assert_eq!(tab["url"], "https://a.test/#next");

        server.sent.lock().await.titles_read = None;
        sync(&mut state).await;
        let tab = only_message(&mut messages);
        assert_eq!(tab["title"], "Leaving");
        assert_eq!(tab["url"], "https://a.test/#next");
    }

    /// Input that waits for the page and a client that stops reading hold no
    /// lock the tick needs: it waits with the daemon's state in hand.
    #[tokio::test]
    async fn a_stuck_page_or_client_does_not_hold_up_the_tick() {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::{tungstenite::Message, MaybeTlsStream};

        use crate::native::stream::token::ws_request;

        let (client, _) = mock_cdp(|_| Ok(json!({ "targetInfos": [] }))).await;
        let (mut state, _messages) = session(client, 1).await;
        let server = state.stream_server.clone().unwrap();
        let address = || ws_request(server.port(), "/", Some(server.token()));
        let (url, asked) = silent_key_server().await;
        *server.client_slot.write().await = Some(Arc::new(CdpClient::connect(&url).await.unwrap()));

        let (mut ws, _) = tokio_tungstenite::connect_async(address()).await.unwrap();
        let cut = json!({ "type": "input_read_clipboard", "cut": true });
        ws.send(Message::Text(cut.to_string())).await.unwrap();
        let deadline = Duration::from_secs(5);
        tokio::time::timeout(deadline, async {
            while !json!(*asked.lock().unwrap())
                .to_string()
                .contains("Runtime.evaluate")
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the clipboard request did not reach the page");
        change_tab(&mut state, "https://a.test/", "A");
        tokio::time::timeout(Duration::from_secs(1), sync(&mut state))
            .await
            .expect("the tick waited for the page");

        // More than the socket buffers hold, so the greeting stops midway.
        *server.last_tabs.write().await = vec![json!({ "title": "x".repeat(32 << 20) })];
        let (mut ws, _) = tokio_tungstenite::connect_async(address()).await.unwrap();
        let status = tokio::time::timeout(deadline, ws.next()).await;
        assert!(status.expect("no status").unwrap().unwrap().is_text());
        let MaybeTlsStream::Plain(socket) = ws.get_ref() else {
            panic!("a plain socket")
        };
        let peeked = tokio::time::timeout(deadline, socket.peek(&mut [0])).await;
        assert_eq!(peeked.expect("no tab list").unwrap(), 1);
        change_tab(&mut state, "https://b.test/", "B");
        tokio::time::timeout(Duration::from_secs(1), sync(&mut state))
            .await
            .expect("the tick waited for the client");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_stale_title_obscura_reports_does_not_replace_the_known_one() {
        use crate::native::browser::BrowserProcess;
        use crate::native::cdp::obscura::ObscuraProcess;

        let answer = |_: &Value| {
            Ok(json!({ "targetInfos": [target("https://a.test/#new", "Title at load")] }))
        };
        let (client, _) = mock_cdp(answer).await;
        let (mut state, mut messages) = session(client, 1).await;
        let (client, _) = mock_cdp(answer).await;
        let child = std::process::Command::new("/bin/sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let process = BrowserProcess::Obscura(ObscuraProcess::for_test(child, String::new()));
        let mut browser = BrowserManager::for_test_with_process(client, String::new(), process);
        browser.seed_page("S1");
        state.browser = Some(browser);
        change_tab(&mut state, "https://a.test/", "Title the script set");
        sync(&mut state).await;
        let tab = only_message(&mut messages);
        assert_eq!(tab["title"], "Title the script set");
        assert_eq!(tab["url"], "https://a.test/#new");
    }

    #[tokio::test]
    async fn a_browser_that_does_not_answer_delays_the_tick_only_briefly() {
        let (url, _) = silent_key_server().await;
        let client = CdpClient::connect(&url).await.unwrap();
        let (mut state, mut messages) = session(client, 1).await;
        change_tab(&mut state, "https://a.test/", "A");
        tokio::time::timeout(Duration::from_secs(5), sync(&mut state))
            .await
            .expect("the tick gives up long before the CDP command timeout");
        assert_eq!(only_message(&mut messages)["title"], "A");
    }

    #[tokio::test]
    async fn the_background_tick_sends_a_changed_list() {
        let (client, _) = mock_cdp(|_| Ok(json!({ "targetInfos": [] }))).await;
        let (mut state, mut messages) = session(client, 1).await;
        change_tab(&mut state, "https://a.test/", "A");
        let state = Arc::new(tokio::sync::Mutex::new(state));
        assert!(crate::native::daemon::spawn_background_tick_if_idle(
            state, 0
        ));
        let message = tokio::time::timeout(Duration::from_secs(5), messages.recv())
            .await
            .expect("the tick sent no list")
            .unwrap();
        assert!(message.contains("https://a.test/"), "{message}");
    }

    #[tokio::test]
    async fn a_sealed_value_is_hidden_and_does_not_make_the_list_look_new() {
        seal_here("live S3cr3t");
        let (client, _) = mock_cdp(|_| Ok(json!({ "targetInfos": [] }))).await;
        let (mut state, mut messages) = session(client, 1).await;
        change_tab(
            &mut state,
            "https://a.test/?p=live+S3cr3t",
            "Hi live S3cr3t",
        );
        sync(&mut state).await;
        let tab = only_message(&mut messages);
        assert_eq!(tab["title"], "Hi [sealed]");
        assert_eq!(tab["url"], "https://a.test/?p=[sealed]");
        sync(&mut state).await;
        assert!(messages.is_empty(), "an unchanged list was sent again");
    }
}
