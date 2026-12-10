//! Fork: e2e checks that a command ends before the CLI stops waiting
//! (deadlines.rs). Ignored like the other e2e tests; the Lightpanda one needs
//! `LIGHTPANDA_BIN`.

use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::actions::{execute_command, DaemonState};
use super::deadlines::EVAL_RUN_LIMIT_MS;

/// The CLI's read of a reply (connection.rs, `read_timeout_for`).
const CLI_WAIT: Duration = Duration::from_secs(30);

async fn run(state: &mut DaemonState, id: &str, mut cmd: Value) -> (Value, Duration) {
    cmd["id"] = json!(id);
    let started = Instant::now();
    let resp = execute_command(&cmd, state).await;
    (resp, started.elapsed())
}

fn error_of(resp: &Value) -> String {
    resp.get("error")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn succeeded(resp: &Value) -> bool {
    resp.get("success").and_then(Value::as_bool) == Some(true)
}

/// A listener that accepts connections and never answers.
async fn silent_site() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((conn, _)) = listener.accept().await {
            held.push(conn);
        }
    });
    port
}

async fn eval_loop_scenario(launch: Value) {
    let mut state = DaemonState::new();
    let (resp, _) = run(&mut state, "1", launch).await;
    assert!(succeeded(&resp), "launch: {resp}");
    let (resp, _) = run(
        &mut state,
        "2",
        json!({ "action": "navigate", "url": "data:text/html,<h1>a</h1>" }),
    )
    .await;
    assert!(succeeded(&resp), "navigate: {resp}");

    let (resp, took) = run(
        &mut state,
        "3",
        json!({ "action": "evaluate", "script": "while (true) {}" }),
    )
    .await;
    assert!(
        !succeeded(&resp),
        "a script that never ends succeeded: {resp}"
    );
    assert!(error_of(&resp).contains("was stopped"), "error: {resp}");
    assert!(
        took < CLI_WAIT,
        "the eval took {took:?}, past the CLI's wait"
    );
    assert!(
        took >= Duration::from_millis(EVAL_RUN_LIMIT_MS - 1_000),
        "stopped early: {took:?}"
    );

    let (resp, took) = run(
        &mut state,
        "4",
        json!({ "action": "evaluate", "script": "1 + 1" }),
    )
    .await;
    assert!(
        succeeded(&resp),
        "the page did not answer after the stop: {resp}"
    );
    assert!(took < Duration::from_secs(5), "the next eval took {took:?}");

    let _ = run(&mut state, "5", json!({ "action": "close" })).await;
}

#[tokio::test]
#[ignore]
async fn e2e_deadline_eval_loop_is_stopped_chrome() {
    eval_loop_scenario(json!({ "action": "launch", "headless": true })).await;
}

#[tokio::test]
#[ignore]
async fn e2e_deadline_eval_loop_is_stopped_lightpanda() {
    let lightpanda_bin = match std::env::var("LIGHTPANDA_BIN") {
        Ok(path) if !path.is_empty() => path,
        _ => return,
    };
    eval_loop_scenario(json!({
        "action": "launch",
        "headless": true,
        "engine": "lightpanda",
        "executablePath": lightpanda_bin,
    }))
    .await;
}

/// Chrome waits on a site that accepted the connection and never answers for
/// longer than the CLI does; the navigation's budget ends it first, and the
/// next command runs at once.
#[tokio::test]
#[ignore]
async fn e2e_deadline_navigation_to_a_silent_site_chrome() {
    let port = silent_site().await;
    let mut state = DaemonState::new();
    let (resp, _) = run(
        &mut state,
        "1",
        json!({ "action": "launch", "headless": true }),
    )
    .await;
    assert!(succeeded(&resp), "launch: {resp}");

    let url = format!("http://127.0.0.1:{port}/");
    let (resp, took) = run(&mut state, "2", json!({ "action": "navigate", "url": url })).await;
    assert!(
        !succeeded(&resp),
        "a site that never answered loaded: {resp}"
    );
    assert!(error_of(&resp).contains("Timed out after"), "error: {resp}");
    assert!(
        took < CLI_WAIT,
        "the navigation took {took:?}, past the CLI's wait"
    );

    let (resp, took) = run(
        &mut state,
        "3",
        json!({ "action": "navigate", "url": "data:text/html,<h1>b</h1>" }),
    )
    .await;
    assert!(succeeded(&resp), "the next navigation failed: {resp}");
    assert!(
        took < Duration::from_secs(10),
        "the next navigation took {took:?}"
    );

    let _ = run(&mut state, "4", json!({ "action": "close" })).await;
}
