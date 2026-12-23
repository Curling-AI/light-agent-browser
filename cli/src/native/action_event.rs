//! Fork: the stream's `action` message, sent just before the agent acts on the
//! page. It says what kind of action comes and where, so a viewer can draw a
//! cursor. It never carries what is typed, pressed, or selected, nor the
//! selector.
//!
//! The handler that knows the target sits below upstream signatures, so the
//! announcement travels in a task local: [`begin`] opens it, [`run`] scopes it
//! around the dispatch, and the hooks do nothing outside that scope.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use super::actions::{DaemonState, FIND_SUBACTION_COMMANDS};
use super::cdp::client::CdpClient;
use super::dom_walk::DOM_ACCESS_JS;
use super::screenshot::{get_box_model_rect_for_object, session_viewport_transform, Rect};
use super::stream::StreamServer;

/// Longest one measurement may hold the action back.
const MEASURE_LIMIT: Duration = Duration::from_millis(250);

/// An action still to be announced.
pub(super) struct Pending {
    server: Arc<StreamServer>,
    kind: &'static str,
    /// Messages still to send: a drag has two, any other action one.
    left: u8,
    /// Boxes of the resolved targets, in their session's viewport.
    boxes: VecDeque<Option<Rect>>,
}

tokio::task_local! {
    static PENDING: RefCell<Pending>;
}

/// The kind a command is announced as. Only fixed words come out of here.
pub(super) fn kind_of(cmd: &Value) -> Option<&'static str> {
    let field = |key: &str| cmd.get(key).and_then(Value::as_str);
    Some(match field("action")? {
        "click" | "dblclick" | "tap" | "check" | "uncheck" | "mousedown" => "click",
        "fill" | "type" | "inserttext" => "type",
        "press" | "keydown" => "key",
        "scroll" | "wheel" => "scroll",
        "snapshot" => "read",
        "hover" | "mousemove" => "hover",
        "select" => "select",
        "drag" => "drag",
        "keyboard" => match (field("subaction"), field("eventType")) {
            (Some("type" | "insertText"), _) => "type",
            (_, Some("keyUp")) => return None,
            _ => "key",
        },
        "mouse" => match field("eventType").unwrap_or("mouseMoved") {
            "mouseMoved" => "hover",
            "mousePressed" => "click",
            "mouseWheel" => "scroll",
            _ => return None,
        },
        find if FIND_SUBACTION_COMMANDS.contains(&find) => {
            match field("subaction").unwrap_or("click") {
                "click" | "check" => "click",
                "fill" => "type",
                "hover" => "hover",
                _ => return None,
            }
        }
        _ => return None,
    })
}

/// Announces an action whose target is known before it is dispatched, or
/// returns the announcement for the hooks to send. `None` without a viewer, so
/// an unwatched session makes no extra browser call.
pub(super) async fn begin(cmd: &Value, state: &DaemonState) -> Option<Pending> {
    let kind = kind_of(cmd)?;
    let server = state.stream_server.clone()?;
    if !server.has_clients().await {
        return None;
    }
    let mgr = state.browser.as_ref()?;
    let page = mgr.active_session_id().ok()?;
    let action = cmd.get("action").and_then(Value::as_str)?;
    let selector = cmd.get("selector").and_then(Value::as_str);
    let at = |key: &str| cmd.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    let rect = match (action, kind) {
        ("mousemove" | "mouse", "hover" | "click") => Some(point(at("x"), at("y"))),
        ("mousedown", _) => Some(point(state.mouse_state.x, state.mouse_state.y)),
        ("keyboard" | "inserttext", _) | (_, "key") => {
            let (client, page) = (mgr.client.clone(), page.to_string());
            to_the_end(async move { focused_box(&client, &page).await }).await
        }
        // Human mode scrolls the element into view first (human.rs).
        ("scroll", _) if selector.is_some() && super::human::enabled() => {
            return Some(Pending::new(server, kind))
        }
        (_, "scroll" | "read") => match selector {
            // shortcut: the whole viewport even with a frame selected, measure
            // the frame when a viewer needs to point at it.
            None => {
                let body = "return [0, 0, innerWidth, innerHeight];";
                bounded(page_box(&mgr.client, page, body)).await
            }
            Some(selector) if kind == "read" => {
                bounded(snapshot_box(&mgr.client, page, selector)).await
            }
            Some(selector) => {
                let (client, page) = (mgr.client.clone(), page.to_string());
                let (refs, selector) = (state.ref_map.clone(), selector.to_string());
                let frames = state.iframe_sessions.clone();
                to_the_end(async move {
                    let (object_id, session) = super::element::resolve_element_object_id(
                        &client, &page, &refs, &selector, &frames,
                    )
                    .await
                    .ok()?;
                    let rect = object_box(&client, &page, &session, &object_id, &frames).await;
                    release(&client, &session, &object_id).await;
                    rect
                })
                .await
            }
        },
        _ => return Some(Pending::new(server, kind)),
    };
    server.broadcast_action(kind, rect.as_ref());
    None
}

impl Pending {
    fn new(server: Arc<StreamServer>, kind: &'static str) -> Self {
        Self {
            server,
            kind,
            left: if kind == "drag" { 2 } else { 1 },
            boxes: VecDeque::new(),
        }
    }
}

/// Runs the dispatch with its announcement in reach of the hooks.
pub(super) async fn run<F: Future>(pending: Option<Pending>, dispatch: F) -> F::Output {
    match pending {
        Some(pending) => PENDING.scope(RefCell::new(pending), dispatch).await,
        None => dispatch.await,
    }
}

/// Keeps the box of a target whose press point was just placed, while its
/// handle is alive. `None` when the press goes through a label instead.
pub(super) async fn measure(client: &CdpClient, session: &str, object_id: Option<&str>) {
    if !waiting() {
        return;
    }
    let rect = bounded(async {
        get_box_model_rect_for_object(client, session, object_id?)
            .await
            .ok()?
    })
    .await;
    let _ = PENDING.try_with(|pending| pending.borrow_mut().boxes.push_back(rect));
}

/// Announces a pointer action: the box [`measure`] kept, or the press point.
pub(super) async fn emit_point(
    client: &CdpClient,
    page: &str,
    session: &str,
    iframe_sessions: &HashMap<String, String>,
    (x, y): (f64, f64),
) {
    if !waiting() {
        return;
    }
    let rect = PENDING
        .try_with(|pending| pending.borrow_mut().boxes.pop_front())
        .ok()
        .flatten()
        .flatten()
        .unwrap_or_else(|| point(x, y));
    emit(bounded(to_page(client, page, session, iframe_sessions, rect)).await);
}

/// Announces an action on a resolved element.
pub(super) async fn emit_object(
    client: &CdpClient,
    page: &str,
    session: &str,
    object_id: &str,
    iframe_sessions: &HashMap<String, String>,
) {
    if waiting() {
        emit(
            bounded(object_box(
                client,
                page,
                session,
                object_id,
                iframe_sessions,
            ))
            .await,
        );
    }
}

fn waiting() -> bool {
    PENDING
        .try_with(|pending| pending.borrow().left > 0)
        .unwrap_or(false)
}

fn emit(rect: Option<Rect>) {
    let _ = PENDING.try_with(|pending| {
        let mut pending = pending.borrow_mut();
        pending.left -= 1;
        pending.server.broadcast_action(pending.kind, rect.as_ref());
    });
}

fn point(x: f64, y: f64) -> Rect {
    Rect {
        x,
        y,
        width: 0.0,
        height: 0.0,
    }
}

/// A box that cannot be read in time is no box: the action goes on.
async fn bounded(measurement: impl Future<Output = Option<Rect>>) -> Option<Rect> {
    tokio::time::timeout(MEASURE_LIMIT, measurement)
        .await
        .ok()
        .flatten()
}

/// [`bounded`] for a measurement that opens its own handle. Past the limit the
/// action goes on and the measurement still runs to its end, where it releases
/// the handle: cancelling it would leave the element pinned in the page.
async fn to_the_end(
    measurement: impl Future<Output = Option<Rect>> + Send + 'static,
) -> Option<Rect> {
    let task = tokio::spawn(measurement);
    bounded(async { task.await.ok().flatten() }).await
}

async fn to_page(
    client: &CdpClient,
    page: &str,
    session: &str,
    iframe_sessions: &HashMap<String, String>,
    rect: Rect,
) -> Option<Rect> {
    session_viewport_transform(client, page, session, iframe_sessions)
        .await
        .ok()
        .map(|transform| transform.map_rect(&rect))
}

async fn object_box(
    client: &CdpClient,
    page: &str,
    session: &str,
    object_id: &str,
    iframe_sessions: &HashMap<String, String>,
) -> Option<Rect> {
    let rect = get_box_model_rect_for_object(client, session, object_id)
        .await
        .ok()??;
    to_page(client, page, session, iframe_sessions, rect).await
}

/// Does not wait for the reply, which would hold back a box already read.
async fn release(client: &CdpClient, session: &str, object_id: &str) {
    let _ = client
        .send_command_no_wait(
            "Runtime.releaseObject",
            Some(json!({ "objectId": object_id })),
            Some(session),
        )
        .await;
}

/// Evaluates in the page's own world, as selector lookups do: an isolated one
/// takes another round trip out of [`MEASURE_LIMIT`]. The browser stops a script
/// that outlives the limit, so a page cannot hang the action behind it.
async fn evaluate(client: &CdpClient, page: &str, body: &str, by_value: bool) -> Option<Value> {
    client
        .send_command(
            "Runtime.evaluate",
            Some(json!({
                "expression": format!("(() => {{\n{DOM_ACCESS_JS}{body}\n}})()"),
                "returnByValue": by_value,
                "timeout": MEASURE_LIMIT.as_millis() as u64,
            })),
            Some(page),
        )
        .await
        .ok()
        .filter(|found| found.get("exceptionDetails").is_none())
}

/// The focused element, through open shadow roots and same-origin frames. A
/// frame of another origin stands for whatever is focused inside it. The depth
/// is capped because a page can fake an `activeElement` that leads to itself.
const FOCUSED_JS: &str = "
    const focused = (root) => {
        const el = get(root, 'activeElement');
        return el && el !== get(root, 'body') && el !== get(root, 'documentElement') ? el : null;
    };
    let el = focused(document);
    for (let depth = 0, next = el; next && depth < 100; depth++) {
        el = next;
        next = focused(get(el, 'shadowRoot')) || focused(get(el, 'contentDocument'));
    }
    return el;";

async fn focused_box(client: &CdpClient, page: &str) -> Option<Rect> {
    let found = evaluate(client, page, FOCUSED_JS, false).await?;
    let object_id = found.pointer("/result/objectId")?.as_str()?;
    let rect = get_box_model_rect_for_object(client, page, object_id).await;
    release(client, page, object_id).await;
    rect.ok()?
}

/// The box around every element a scoped snapshot reads, found with the
/// snapshot's own lookup. `None` for a selector the snapshot refuses, as a ref.
async fn snapshot_box(client: &CdpClient, page: &str, selector: &str) -> Option<Rect> {
    let body = format!(
        "const rects = {}.map((el) => call(el, 'getBoundingClientRect')).filter((r) => r.width || r.height);
    if (!rects.length) return null;
    const x = Math.min(...rects.map((r) => r.left)), y = Math.min(...rects.map((r) => r.top));
    return [x, y, Math.max(...rects.map((r) => r.right)) - x, Math.max(...rects.map((r) => r.bottom)) - y];",
        super::snapshot::outermost_matches_expression(selector)
    );
    page_box(client, page, &body).await
}

/// A box a script computes, as `[x, y, width, height]`.
async fn page_box(client: &CdpClient, page: &str, body: &str) -> Option<Rect> {
    let found = evaluate(client, page, body, true).await?;
    let side = |index: usize| found.pointer("/result/value")?.get(index)?.as_f64();
    Some(Rect {
        x: side(0)?,
        y: side(1)?,
        width: side(2)?,
        height: side(3)?,
    })
}
