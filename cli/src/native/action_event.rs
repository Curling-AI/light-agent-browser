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
            bounded(focused_box(&mgr.client, page, &state.iframe_sessions)).await
        }
        // Human mode scrolls the element into view first (human.rs).
        ("scroll", _) if selector.is_some() && super::human::enabled() => {
            return Some(Pending::new(server, kind))
        }
        (_, "scroll" | "read") => {
            bounded(async {
                let Some(selector) = selector else {
                    // shortcut: the whole viewport even with a frame selected,
                    // measure the frame when a viewer needs to point at it.
                    let (width, height) =
                        super::human::viewport_size(&mgr.client, page).await.ok()?;
                    return Some(Rect {
                        width,
                        height,
                        ..point(0.0, 0.0)
                    });
                };
                let (object_id, session) = super::element::resolve_element_object_id(
                    &mgr.client,
                    page,
                    &state.ref_map,
                    selector,
                    &state.iframe_sessions,
                )
                .await
                .ok()?;
                let rect = object_box(
                    &mgr.client,
                    page,
                    &session,
                    &object_id,
                    &state.iframe_sessions,
                )
                .await;
                release(&mgr.client, &session, &object_id).await;
                rect
            })
            .await
        }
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

async fn release(client: &CdpClient, session: &str, object_id: &str) {
    let _ = client
        .send_command(
            "Runtime.releaseObject",
            Some(json!({ "objectId": object_id })),
            Some(session),
        )
        .await;
}

/// The focused element, through open shadow roots and same-origin frames. A
/// frame of another origin stands for whatever is focused inside it.
const FOCUSED_JS: &str = "(() => {
    const focused = (root) => {
        const el = root && root.activeElement;
        return el && el !== root.body && el !== root.documentElement ? el : null;
    };
    let el = focused(document);
    for (let next = el; next; next = focused(el.shadowRoot) || focused(el.contentDocument)) el = next;
    return el;
})()";

async fn focused_box(
    client: &CdpClient,
    page: &str,
    iframe_sessions: &HashMap<String, String>,
) -> Option<Rect> {
    let found = client
        .send_command(
            "Runtime.evaluate",
            Some(json!({ "expression": FOCUSED_JS })),
            Some(page),
        )
        .await
        .ok()?;
    let object_id = found.pointer("/result/objectId")?.as_str()?;
    let rect = object_box(client, page, page, object_id, iframe_sessions).await;
    release(client, page, object_id).await;
    rect
}
