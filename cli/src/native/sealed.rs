//! Sealed fields (fork-only): a value a trusted caller fills through the
//! daemon, which the page keeps and no read hands back.
//!
//! A caller that holds a secret, such as a password or an identity number, and
//! drives the browser for someone who must not see it fills the field with
//! `fill <selector> --sealed --origin <origin>`. The value travels on the CLI's
//! stdin and in the socket's JSON, never in argv. Before it fills, the daemon
//! checks the origin of the field's frame and that the field takes the pointer
//! where it is drawn; `get origin <selector>` reports both beforehand.
//!
//! After the fill, the field is sealed:
//! - the snapshot shows `[sealed]` instead of its value;
//! - reads of it (`get value`, `get text`, `get html`, `get attr`) are refused
//!   with the code `sealed`;
//! - script on the page (`eval`, `wait --fn` and the like) is refused with the
//!   code `sealed_page` until the main frame navigates;
//! - screenshots and the renderer draw it masked;
//! - every response the daemon gives, a HAR it writes, a value a flow records,
//!   the tabs and address the stream sends and what a stream client copies or
//!   cuts have the value replaced, literally and in the URL and JSON encodings a
//!   form submission or a log carries it in.
//!
//! The values live only in this process's memory, until the tab they were filled
//! in closes or the session does.
//! Hooks: `actions.rs` (`execute_command` gate and redaction, HAR, flow
//! values), `stream/` (tab list, address and clipboard), `snapshot.rs`,
//! `render/mod.rs`, `element.rs` (password values), `commands.rs` (`get origin`,
//! `fill --sealed`), `main.rs` (stdin), `output.rs`, `mcp.rs`.

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use serde_json::{json, Value};

use super::actions::DaemonState;
use super::cdp::client::CdpClient;

/// The daemon action of `get origin <selector>`.
pub(crate) const FIELD_ORIGIN_ACTION: &str = "fieldorigin";

/// The attribute a sealed field carries, which the renderer's serializer masks.
pub(crate) const SEALED_ATTR: &str = "data-agent-browser-sealed";

/// What replaces a sealed value in a response, a HAR, a flow, or the tabs and
/// address the stream sends. The dashboard looks for it (`sealed-address.ts`).
pub(crate) const REDACTED: &str = "[sealed]";

/// Values shorter than this are not searched for: a one- or two-character
/// value would blank unrelated text everywhere. Line breaks do not count, since
/// one also matches a space and may be dropped.
const MIN_REDACTED_LEN: usize = 4;

pub(crate) const CODE_SEALED: &str = "sealed";
pub(crate) const CODE_SEALED_PAGE: &str = "sealed_page";
pub(crate) const CODE_ORIGIN_MISMATCH: &str = "origin_mismatch";
pub(crate) const CODE_NOT_VISIBLE: &str = "not_visible";
pub(crate) const CODE_NOT_FILLABLE: &str = "not_fillable";
pub(crate) const CODE_STALE_REF: &str = "stale_ref";
pub(crate) const CODE_NO_VALUE: &str = "no_value";
pub(crate) const CODE_UNSUPPORTED: &str = "unsupported";

const SEALED_READ_MESSAGE: &str = "this field holds a sealed value, which reads do not return";
const SEALED_PAGE_MESSAGE: &str =
    "this page holds a sealed field: scripts on it are refused until the page navigates";
const UNSUPPORTED_MESSAGE: &str =
    "a sealed fill needs a Chrome or Lightpanda session; this backend has no sealed fields";
const NO_VALUE_MESSAGE: &str = "a sealed fill got no value: pass it on stdin";

/// Seals of one tab: the fields sealed in its current document and every value
/// filled sealed in it, kept for redaction until the tab closes (a form posts
/// the value on the navigation that ends the document).
#[derive(Default)]
struct SealedTab {
    /// The main frame's document the nodes belong to.
    document: String,
    nodes: HashSet<i64>,
    values: Vec<String>,
}

/// Seals by tab (CDP target id). One daemon serves one session, so this is
/// the session's.
static TABS: LazyLock<Mutex<HashMap<String, SealedTab>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn tabs() -> MutexGuard<'static, HashMap<String, SealedTab>> {
    TABS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether a snapshot node is a sealed field. Backend node ids do not repeat
/// within a renderer, so one sealed in any tab masks nothing it should not.
pub(crate) fn is_sealed_node(backend_node_id: Option<i64>) -> bool {
    backend_node_id.is_some_and(|id| tabs().values().any(|tab| tab.nodes.contains(&id)))
}

/// Forgets every seal and value: the session's browser closed.
pub(crate) fn forget_all() {
    tabs().clear();
}

/// Every form of every sealed value to search for.
fn redacted_forms() -> Vec<String> {
    #[allow(unused_mut)]
    let mut values: Vec<String> = tabs()
        .values()
        .flat_map(|tab| tab.values.iter().cloned())
        .collect();
    #[cfg(test)]
    values.extend(tests::SEALED_HERE.with_borrow(Clone::clone));
    forms_of(&values)
}

/// What is searched for: each value as typed and JSON-escaped, with `\n` for
/// every line break (see [`break_lens`]). An address drops the breaks, a title
/// makes a run of them one space, and a single-line field cuts those at the end
/// (the space it may keep for one at the start is not hidden).
fn forms_of(values: &[String]) -> Vec<String> {
    let mut forms: Vec<String> = Vec::new();
    for value in values {
        let kept = value.chars().filter(|c| !matches!(c, '\r' | '\n'));
        if kept.count() < MIN_REDACTED_LEN {
            continue;
        }
        let value = value.replace("\r\n", "\n").replace('\r', "\n");
        let lines: Vec<&str> = value.split('\n').filter(|line| !line.is_empty()).collect();
        let trimmed = value.trim_matches('\n').to_string();
        let (joined, dropped) = (lines.join("\n"), lines.concat());
        for value in [value, trimmed, joined, dropped] {
            let escaped: Vec<String> = value.split('\n').map(json_escaped).collect();
            for form in [value, escaped.join("\n")] {
                if !form.is_empty() && !forms.contains(&form) {
                    forms.push(form);
                }
            }
        }
    }
    forms
}

/// How many bytes of `text` carry `form`, if `text` starts with it. Each
/// character may stand as itself or as an address carries it, because one
/// address mixes both: a page picks what it encodes, and Chrome titles a page
/// that has no title with its address, decoded in part.
///
/// `ends` is room to work in, kept between calls so that a search does not
/// allocate.
fn carried_len(text: &str, form: &str, [ends, next]: &mut [Vec<usize>; 2]) -> Option<usize> {
    // More than one end only after a line break, or a `%` that reads both as
    // itself and as `%25`.
    ends.clear();
    ends.push(0);
    for c in form.chars() {
        next.clear();
        for &end in ends.iter() {
            let rest = &text[end..];
            if rest.starts_with(c) || (c == ' ' && rest.starts_with('+')) {
                next.push(end + c.len_utf8());
            }
            if c == '\n' {
                next.extend(break_lens(rest).into_iter().flatten().map(|len| end + len));
            } else {
                next.extend(percent_len(rest, c).map(|len| end + len));
            }
        }
        if next.is_empty() {
            return None;
        }
        next.sort_unstable();
        next.dedup();
        std::mem::swap(ends, next);
    }
    ends.last().copied()
}

/// The lengths of a line break at the start of `text`: CR, LF, CRLF, or the space
/// a single-line field makes of it. A form sends CRLF for a break typed as LF.
fn break_lens(text: &str) -> [Option<usize>; 4] {
    // Where `form` ends if it is at `at`, each character as itself or encoded.
    let read = |at: usize, form: &str| {
        form.chars().try_fold(at, |at, c| {
            let rest = &text[at..];
            let len = rest.starts_with(c).then_some(1);
            Some(at + len.or_else(|| percent_len(rest, c))?)
        })
    };
    let lf = |at| read(at, "\n").or_else(|| read(at, "\\n"));
    let cr = read(0, "\r").or_else(|| read(0, "\\r"));
    let space = text.starts_with('+').then_some(1).or_else(|| read(0, " "));
    [cr, lf(0), cr.and_then(lf), space]
}

/// The length of `c` percent-encoded at the start of `text`, in either case, as
/// UTF-8 or as the one byte a windows-1252 page sends.
#[inline] // The search runs it at every candidate byte.
fn percent_len(text: &str, c: char) -> Option<usize> {
    let byte = |at: usize| match text.as_bytes().get(at * 3..at * 3 + 3)? {
        [b'%', high, low] => {
            let digit = |hex: &u8| char::from(*hex).to_digit(16);
            u8::try_from(digit(high)? * 16 + digit(low)?).ok()
        }
        _ => None,
    };
    let first = [byte(0)?];
    let mut utf8 = [0; 4];
    let utf8 = c.encode_utf8(&mut utf8).as_bytes();
    if (0..utf8.len()).all(|at| byte(at) == Some(utf8[at])) {
        return Some(utf8.len() * 3);
    }
    if c.is_ascii() {
        return None;
    }
    let (sent, _) = encoding_rs::WINDOWS_1252.decode_without_bom_handling(&first);
    sent.starts_with(c).then_some(3)
}

fn json_escaped(value: &str) -> String {
    let quoted = serde_json::to_string(value).unwrap_or_default();
    quoted
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or("")
        .to_string()
}

/// Every match counts, also one that starts inside another, and all are found in
/// `text` itself: a value that ends in `%` takes the `%25` that hides the start
/// of the next one, and `[sealed]` is never searched.
fn redact_with(text: &str, forms: &[String]) -> Option<String> {
    let mut starts = [false; 256];
    starts[usize::from(b'%')] = true;
    for first in forms.iter().filter_map(|form| form.bytes().next()) {
        let bytes: &[u8] = match first {
            b'\n' => b"\r\n\\ +",
            b' ' => b" +",
            _ => &[first],
        };
        for byte in bytes {
            starts[usize::from(*byte)] = true;
        }
    }
    let mut ends = Default::default();
    let mut out = String::new();
    // `text` is copied or hidden up to here.
    let mut done = 0;
    for (at, byte) in text.bytes().enumerate() {
        if !starts[usize::from(byte)] {
            continue;
        }
        let rest = &text[at..];
        let lens = forms
            .iter()
            .filter_map(|form| carried_len(rest, form, &mut ends));
        let Some(len) = lens.max() else {
            continue;
        };
        if at >= done {
            out.push_str(&text[done..at]);
            out.push_str(REDACTED);
        }
        done = done.max(at + len);
    }
    (done > 0).then(|| out + &text[done..])
}

fn redact_tree_with(value: &mut Value, forms: &[String]) {
    match value {
        Value::String(text) => {
            if let Some(redacted) = redact_with(text, forms) {
                *text = redacted;
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_tree_with(item, forms);
            }
        }
        Value::Object(map) => {
            for item in map.values_mut() {
                redact_tree_with(item, forms);
            }
        }
        _ => {}
    }
}

/// Replaces every sealed value in `value`'s strings.
pub(crate) fn redact_tree(value: &mut Value) {
    let forms = redacted_forms();
    if !forms.is_empty() {
        redact_tree_with(value, &forms);
    }
}

/// `text` with every sealed value replaced.
pub(crate) fn redact_str(text: &str) -> String {
    let forms = redacted_forms();
    redact_with(text, &forms).unwrap_or_else(|| text.to_string())
}

/// A response that refuses, with a stable code a caller can act on.
fn refusal(id: &str, code: &str, message: &str, data: Option<Value>) -> Value {
    let mut resp = json!({ "id": id, "success": false, "error": message, "code": code });
    if let Some(data) = data {
        resp["data"] = data;
    }
    resp
}

/// Why a sealed fill or an origin check did not go on.
struct Refused {
    code: Option<&'static str>,
    message: String,
    data: Option<Value>,
}

impl Refused {
    fn coded(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code: Some(code),
            message: message.into(),
            data: None,
        }
    }

    fn plain(message: impl Into<String>) -> Self {
        Self {
            code: None,
            message: message.into(),
            data: None,
        }
    }

    fn into_response(self, id: &str) -> Value {
        match self.code {
            Some(code) => refusal(id, code, &self.message, self.data),
            None => json!({ "id": id, "success": false, "error": self.message }),
        }
    }
}

/// What the daemon learned about a field: the origin of its frame, what it is,
/// and, when it would not take a fill, why.
struct Field {
    origin: String,
    tag: String,
    kind: String,
    autocomplete: String,
    fillable: bool,
    /// Why the field is not visible, `None` when it takes the pointer.
    hidden_because: Option<&'static str>,
}

impl Field {
    fn data(&self) -> Value {
        let mut data = json!({
            "origin": self.origin,
            "visible": self.hidden_because.is_none(),
            "field": {
                "tag": self.tag,
                "type": self.kind,
                "autocomplete": self.autocomplete,
                "fillable": self.fillable,
            },
        });
        if let Some(reason) = self.hidden_because {
            data["reason"] = json!(reason);
        }
        data
    }
}

/// Reads a field's frame origin and what it is, and the reasons it would not
/// show a value it holds. Runs on the element itself, in its own frame.
const FIELD_PROBE_JS: &str = r#"function() {
  const el = this;
  const doc = el.ownerDocument;
  const win = doc && doc.defaultView;
  let origin = 'null';
  try { origin = String(win ? win.origin : new URL(doc.URL).origin); } catch (e) {}
  const tag = String(el.tagName || '').toLowerCase();
  const kind = tag === 'input' ? String(el.type || 'text').toLowerCase() : '';
  const noText = ['button', 'submit', 'reset', 'image', 'checkbox', 'radio', 'file', 'hidden', 'range', 'color'];
  const fillable = tag === 'textarea' || (tag === 'input' && !noText.includes(kind)) || !!el.isContentEditable;
  let hidden = !el.isConnected;
  for (let node = el; !hidden && node && node.nodeType === 1; node = node.parentElement) {
    const style = win && win.getComputedStyle ? win.getComputedStyle(node) : null;
    if (!style) break;
    if (style.display === 'none' || parseFloat(style.opacity) === 0) hidden = true;
    if (node === el && (style.visibility === 'hidden' || style.visibility === 'collapse')) hidden = true;
  }
  const rect = el.getBoundingClientRect ? el.getBoundingClientRect() : null;
  return {
    origin, tag, kind, fillable, hidden,
    autocomplete: String(el.getAttribute('autocomplete') || '').toLowerCase(),
    zero: !!rect && (rect.width < 1 || rect.height < 1),
    disabled: !!el.disabled,
    readonly: !!el.readOnly,
  };
}"#;

/// Lightpanda lays a page out but does not paint it, and its layout gives an
/// input no width: the next label or button in the line starts on top of the
/// field, so `elementFromPoint` at the field's center names that neighbour. On
/// Lightpanda a field therefore counts as covered only when the element at its
/// center sits in an overlay: it, or an ancestor it does not share with the
/// field, is taken out of the flow (`position: absolute` or `fixed`) and takes
/// pointer events, and it is not the field's own label. Lightpanda misses an
/// overlay its layout does not place over the field, such as a `height: 100%`
/// dialog it lays out 20 px tall, or one a page draws with in-flow tricks such
/// as negative margins; the CSS checks in `FIELD_PROBE_JS` still apply.
/// Chrome gets the browser's own hit test through every frame
/// (`place_object_click_point`).
const LIGHTPANDA_HIT_JS: &str = r#"function() {
  const field = this;
  const doc = field.ownerDocument;
  const win = doc.defaultView;
  const r = field.getBoundingClientRect();
  const hit = doc.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
  if (!hit || hit === field || field.contains(hit)) return 'field';
  for (let node = hit; node && node.nodeType === 1 && !node.contains(field); node = node.parentElement) {
    if (node.tagName === 'LABEL' && node.control === field) return 'field';
    const style = win && win.getComputedStyle ? win.getComputedStyle(node) : null;
    if (!style) break;
    const overlay = style.position === 'absolute' || style.position === 'fixed';
    if (overlay && style.pointerEvents !== 'none') return 'covered';
  }
  return 'field';
}"#;

/// Marks a sealed field: the attribute the renderer's serializer masks, and a
/// text security that draws its characters as discs in a screenshot.
const SEAL_JS: &str = r#"function(attr) {
  try { this.setAttribute(attr, ''); } catch (e) {}
  try { this.style.setProperty('-webkit-text-security', 'disc', 'important'); } catch (e) {}
}"#;

async fn call_on(
    client: &CdpClient,
    session: &str,
    object_id: &str,
    function: &str,
    args: Vec<Value>,
) -> Result<Value, String> {
    let arguments: Vec<Value> = args
        .into_iter()
        .map(|value| json!({ "value": value }))
        .collect();
    let reply = client
        .send_command(
            "Runtime.callFunctionOn",
            Some(json!({
                "functionDeclaration": function,
                "objectId": object_id,
                "arguments": arguments,
                "returnByValue": true,
                "awaitPromise": false,
            })),
            Some(session),
        )
        .await?;
    if reply.get("exceptionDetails").is_some() {
        return Err("the page threw while the field was read".to_string());
    }
    Ok(reply
        .pointer("/result/value")
        .cloned()
        .unwrap_or(Value::Null))
}

/// The main frame's current document: its loader, or its URL where the browser
/// reports no loader.
async fn main_document(client: &CdpClient, session: &str) -> Option<String> {
    let tree = client
        .send_command_no_params("Page.getFrameTree", Some(session))
        .await
        .ok()?;
    let frame = tree.pointer("/frameTree/frame")?;
    frame
        .get("loaderId")
        .and_then(Value::as_str)
        .filter(|loader| !loader.is_empty())
        .or_else(|| frame.get("url").and_then(Value::as_str))
        .map(str::to_string)
}

/// Resolves `selector` to the element and reads what [`Field`] holds. The
/// visibility check scrolls the field in and asks the browser which node takes
/// a press at its center, through every frame above it.
async fn inspect(state: &DaemonState, selector: &str) -> Result<(Field, String, String), Refused> {
    let mgr = state
        .browser
        .as_ref()
        .ok_or_else(|| Refused::plain("Browser not launched"))?;
    let page_session = mgr.active_session_id().map_err(Refused::plain)?.to_string();
    let (object_id, session) = super::element::resolve_element_object_id(
        &mgr.client,
        &page_session,
        &state.ref_map,
        selector,
        &state.iframe_sessions,
    )
    .await
    .map_err(|error| Refused::coded(CODE_STALE_REF, error))?;
    let probe = call_on(
        &mgr.client,
        &session,
        &object_id,
        FIELD_PROBE_JS,
        Vec::new(),
    )
    .await
    .map_err(|error| Refused::coded(CODE_STALE_REF, error))?;
    let text = |key: &str| {
        probe
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let flag = |key: &str| probe.get(key).and_then(Value::as_bool).unwrap_or(false);
    let fillable = flag("fillable");
    let mut hidden_because = if !fillable {
        Some("not-fillable")
    } else if flag("hidden") {
        Some("hidden")
    } else if flag("zero") {
        Some("zero-size")
    } else if flag("disabled") {
        Some("disabled")
    } else if flag("readonly") {
        Some("readonly")
    } else {
        None
    };
    if hidden_because.is_none() && state.engine == "lightpanda" {
        let hit = call_on(
            &mgr.client,
            &session,
            &object_id,
            LIGHTPANDA_HIT_JS,
            Vec::new(),
        )
        .await
        .map_err(|error| Refused::coded(CODE_STALE_REF, error))?;
        if hit.as_str() != Some("field") {
            hidden_because = Some("covered");
        }
    } else if hidden_because.is_none() {
        let frame_id = super::element::target_frame_id(&state.ref_map, selector);
        if let Err(error) = super::element::place_object_click_point(
            &mgr.client,
            &session,
            frame_id.as_deref(),
            &object_id,
            selector,
        )
        .await
        {
            if error.starts_with("Element not found") {
                return Err(Refused::coded(CODE_STALE_REF, error));
            }
            hidden_because = Some("covered");
        }
    }
    let field = Field {
        origin: text("origin"),
        tag: text("tag"),
        kind: text("kind"),
        autocomplete: text("autocomplete"),
        fillable,
        hidden_because,
    };
    Ok((field, object_id, session))
}

/// Whether the session runs a backend with sealed fields: Chrome or Lightpanda
/// over CDP.
fn supports_seals(state: &DaemonState) -> bool {
    state.browser.is_some() && state.protocol() == Some(super::command_spec::Protocol::Cdp)
}

/// `get origin <selector>`: the origin of the field's frame and whether it is
/// visible, for a caller to check before it fetches a value for it.
async fn field_origin(cmd: &Value, id: &str, state: &mut DaemonState) -> Value {
    let Some(selector) = cmd.get("selector").and_then(Value::as_str) else {
        return Refused::plain("Missing 'selector' parameter").into_response(id);
    };
    if !supports_seals(state) {
        return Refused::coded(CODE_UNSUPPORTED, UNSUPPORTED_MESSAGE).into_response(id);
    }
    if let Err(error) = state.drain_cdp_events_background().await {
        return Refused::plain(error).into_response(id);
    }
    super::element::set_active_frame(state.active_frame_id.as_deref());
    match inspect(state, selector).await {
        Ok((field, _, _)) => json!({ "id": id, "success": true, "data": field.data() }),
        Err(refused) => refused.into_response(id),
    }
}

/// `fill <selector> --sealed --origin <origin>`, the value from the socket.
async fn sealed_fill(cmd: &Value, id: &str, state: &mut DaemonState) -> Value {
    match sealed_fill_steps(cmd, state).await {
        Ok(data) => json!({ "id": id, "success": true, "data": data }),
        Err(refused) => refused.into_response(id),
    }
}

async fn sealed_fill_steps(cmd: &Value, state: &mut DaemonState) -> Result<Value, Refused> {
    if !supports_seals(state) {
        return Err(Refused::coded(CODE_UNSUPPORTED, UNSUPPORTED_MESSAGE));
    }
    let selector = cmd
        .get("selector")
        .and_then(Value::as_str)
        .ok_or_else(|| Refused::plain("Missing 'selector' parameter"))?;
    let value = cmd
        .get("value")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Refused::coded(CODE_NO_VALUE, NO_VALUE_MESSAGE))?;
    let expected = cmd
        .get("expectOrigin")
        .and_then(Value::as_str)
        .filter(|origin| !origin.is_empty())
        .ok_or_else(|| Refused::plain("a sealed fill needs --origin <origin>"))?;
    state
        .drain_cdp_events_background()
        .await
        .map_err(Refused::plain)?;
    super::element::set_active_frame(state.active_frame_id.as_deref());

    // Known before any step can echo it: an error on the way is redacted too.
    let target = {
        let mgr = state
            .browser
            .as_ref()
            .ok_or_else(|| Refused::plain("Browser not launched"))?;
        mgr.active_target_id().map_err(Refused::plain)?.to_string()
    };
    remember_value(&target, value);

    let (field, _, _) = inspect(state, selector).await?;
    if field.origin != expected {
        let mut refused = Refused::coded(
            CODE_ORIGIN_MISMATCH,
            format!(
                "the field's frame has origin {}, not {expected}",
                field.origin
            ),
        );
        refused.data = Some(json!({ "origin": field.origin }));
        return Err(refused);
    }
    match field.hidden_because {
        Some("not-fillable") => {
            return Err(Refused::coded(
                CODE_NOT_FILLABLE,
                "the field does not take text",
            ))
        }
        Some(reason) => {
            let mut refused = Refused::coded(
                CODE_NOT_VISIBLE,
                format!("the field is not visible ({reason})"),
            );
            refused.data = Some(json!({ "reason": reason }));
            return Err(refused);
        }
        None => {}
    }

    let mgr = state
        .browser
        .as_ref()
        .ok_or_else(|| Refused::plain("Browser not launched"))?;
    let page_session = mgr.active_session_id().map_err(Refused::plain)?.to_string();
    let mut control = super::interaction::CdpControl::resolve(
        &mgr.client,
        &page_session,
        &state.ref_map,
        selector,
        &state.iframe_sessions,
    )
    .await
    .map_err(|error| Refused::coded(CODE_STALE_REF, error))?;
    let outcome = Box::pin(super::forms::fill(&mut control, value))
        .await
        .map_err(Refused::plain)?;

    // Seal the node the fill went to.
    let (object_id, session) = super::element::resolve_element_object_id(
        &mgr.client,
        &page_session,
        &state.ref_map,
        selector,
        &state.iframe_sessions,
    )
    .await
    .map_err(|error| Refused::coded(CODE_STALE_REF, error))?;
    let backend = super::element::object_backend_node(&mgr.client, &session, &object_id)
        .await
        .map_err(|error| Refused::coded(CODE_STALE_REF, error))?;
    let document = main_document(&mgr.client, &page_session)
        .await
        .unwrap_or_default();
    seal_node(&target, &document, backend);
    // The marks are for drawing only: a page that refuses them keeps the seal.
    let _ = call_on(
        &mgr.client,
        &session,
        &object_id,
        SEAL_JS,
        vec![json!(SEALED_ATTR)],
    )
    .await;

    let mut data = json!({ "filled": selector, "sealed": true });
    if outcome.dialog_opened {
        data["dialogOpened"] = json!(true);
    }
    Ok(data)
}

fn remember_value(target: &str, value: &str) {
    let mut tabs = tabs();
    let tab = tabs.entry(target.to_string()).or_default();
    if !tab.values.iter().any(|known| known == value) {
        tab.values.push(value.to_string());
    }
}

fn seal_node(target: &str, document: &str, backend_node_id: i64) {
    let mut tabs = tabs();
    let tab = tabs.entry(target.to_string()).or_default();
    if tab.document != document {
        tab.nodes.clear();
        tab.document = document.to_string();
    }
    tab.nodes.insert(backend_node_id);
}

/// Drops the seals of tabs that closed, and the sealed nodes of the active tab
/// once its main frame navigated to another document. Values stay with their
/// tab: a form posts them on that navigation.
async fn refresh(state: &DaemonState) {
    let Some(mgr) = state.browser.as_ref() else {
        forget_all();
        return;
    };
    let open: HashSet<String> = mgr
        .controlled_pages()
        .into_iter()
        .map(|page| page.target_id)
        .collect();
    tabs().retain(|target, _| open.contains(target));
    let Ok(target) = mgr.active_target_id() else {
        return;
    };
    let target = target.to_string();
    let sealed = tabs()
        .get(&target)
        .map(|tab| (!tab.nodes.is_empty()).then(|| tab.document.clone()))
        .unwrap_or(None);
    let Some(sealed_document) = sealed else {
        return;
    };
    let Ok(session) = mgr.active_session_id() else {
        return;
    };
    let now = main_document(&mgr.client, session).await;
    if now.as_deref() != Some(sealed_document.as_str()) {
        if let Some(tab) = tabs().get_mut(&target) {
            tab.nodes.clear();
        }
    }
}

/// Whether the active tab holds a sealed field.
fn active_tab_sealed(state: &DaemonState) -> bool {
    let Some(target) = state
        .browser
        .as_ref()
        .and_then(|mgr| mgr.active_target_id().ok())
    else {
        return false;
    };
    tabs().get(target).is_some_and(|tab| !tab.nodes.is_empty())
}

/// Actions that run the caller's script on the page.
fn runs_page_script(action: &str) -> bool {
    matches!(
        action,
        "evaluate" | "evalhandle" | "addscript" | "addinitscript" | "waitforfunction"
    )
}

/// Actions that read an element's content.
fn reads_element(action: &str) -> bool {
    matches!(
        action,
        "inputvalue" | "gettext" | "innerhtml" | "getattribute"
    )
}

async fn selector_is_sealed(state: &DaemonState, selector: &str) -> bool {
    let Some(mgr) = state.browser.as_ref() else {
        return false;
    };
    let Ok(page_session) = mgr.active_session_id() else {
        return false;
    };
    let Ok((object_id, session)) = super::element::resolve_element_object_id(
        &mgr.client,
        page_session,
        &state.ref_map,
        selector,
        &state.iframe_sessions,
    )
    .await
    else {
        return false;
    };
    super::element::object_backend_node(&mgr.client, &session, &object_id)
        .await
        .is_ok_and(|backend| is_sealed_node(Some(backend)))
}

/// Runs before a command: a sealed fill and `get origin` are answered here,
/// before the command is broadcast or recorded, and with a sealed field on the
/// active tab, script on the page and reads of that field are refused.
pub(crate) async fn gate(cmd: &Value, id: &str, state: &mut DaemonState) -> Option<Value> {
    let action = cmd.get("action").and_then(Value::as_str).unwrap_or("");
    if action == "fill" && cmd.get("sealed").and_then(Value::as_bool) == Some(true) {
        let announcement = super::action_event::begin(cmd, state).await;
        let fill = sealed_fill(cmd, id, state);
        return Some(Box::pin(super::action_event::run(announcement, fill)).await);
    }
    if action == FIELD_ORIGIN_ACTION {
        return Some(Box::pin(field_origin(cmd, id, state)).await);
    }
    if tabs().is_empty() || !(runs_page_script(action) || reads_element(action)) {
        return None;
    }
    refresh(state).await;
    if !active_tab_sealed(state) {
        return None;
    }
    if runs_page_script(action) {
        return Some(refusal(id, CODE_SEALED_PAGE, SEALED_PAGE_MESSAGE, None));
    }
    super::element::set_active_frame(state.active_frame_id.as_deref());
    let selector = cmd.get("selector").and_then(Value::as_str)?;
    if selector_is_sealed(state, selector).await {
        return Some(refusal(id, CODE_SEALED, SEALED_READ_MESSAGE, None));
    }
    None
}

/// The CLI's line for a sealed fill or an origin check; `None` for any other
/// response (hooked in `output.rs`).
pub fn summary(action: Option<&str>, data: &Value) -> Option<String> {
    if data.get("sealed").and_then(Value::as_bool) == Some(true) {
        let selector = data.get("filled").and_then(Value::as_str).unwrap_or("");
        return Some(format!(
            "{} Filled and sealed {selector}",
            crate::color::success_indicator()
        ));
    }
    if action != Some(FIELD_ORIGIN_ACTION) {
        return None;
    }
    let origin = data.get("origin").and_then(Value::as_str).unwrap_or("null");
    Some(match data.get("reason").and_then(Value::as_str) {
        None => format!("{origin} (visible)"),
        Some(reason) => format!("{origin} (not visible: {reason})"),
    })
}

/// The usage of a sealed fill, for its parse errors and the help.
pub const SEALED_FILL_USAGE: &str = "fill <selector> --sealed --origin <origin>  (value on stdin)";

/// Parses `fill <selector> --sealed --origin <origin>`; `None` when `args`
/// (what follows the selector) do not ask for a sealed fill. The value is not
/// read here: the CLI reads it from stdin before it sends the command
/// ([`take_stdin_value`]), and no other caller of the parser does, so a
/// sealed fill from anywhere else arrives without a value and is refused.
pub fn parse_fill(
    selector: &str,
    args: &[&str],
    id: &str,
) -> Result<Option<Value>, crate::commands::ParseError> {
    let flags_end = args
        .iter()
        .position(|arg| *arg == "--")
        .unwrap_or(args.len());
    if !args[..flags_end].contains(&"--sealed") {
        return Ok(None);
    }
    let mut origin: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--sealed" => {}
            "--origin" => {
                i += 1;
                origin = Some(args.get(i).copied().ok_or_else(|| {
                    crate::commands::ParseError::MissingArguments {
                        context: "fill --sealed --origin".to_string(),
                        usage: SEALED_FILL_USAGE,
                    }
                })?);
            }
            other => {
                return Err(crate::commands::ParseError::InvalidValue {
                    message: format!(
                        "a sealed fill takes its value on stdin, not as an argument (got '{other}')"
                    ),
                    usage: SEALED_FILL_USAGE,
                })
            }
        }
        i += 1;
    }
    let origin = origin.ok_or_else(|| crate::commands::ParseError::MissingArguments {
        context: "fill --sealed".to_string(),
        usage: SEALED_FILL_USAGE,
    })?;
    Ok(Some(json!({
        "id": id,
        "action": "fill",
        "selector": selector,
        "sealed": true,
        "expectOrigin": origin,
    })))
}

/// Reads a sealed fill's value from the CLI's stdin into `cmd`: the whole
/// input, less one trailing line break. Any other command is left alone.
pub fn take_stdin_value(cmd: &mut Value) -> Result<(), String> {
    take_value_from(cmd, || {
        std::io::read_to_string(std::io::stdin())
            .map_err(|error| format!("could not read the sealed value from stdin: {error}"))
    })
}

fn take_value_from(
    cmd: &mut Value,
    read: impl FnOnce() -> Result<String, String>,
) -> Result<(), String> {
    let sealed_fill = cmd.get("action").and_then(Value::as_str) == Some("fill")
        && cmd.get("sealed").and_then(Value::as_bool) == Some(true);
    if !sealed_fill {
        return Ok(());
    }
    let mut value = read()?;
    if value.ends_with('\n') {
        value.pop();
        if value.ends_with('\r') {
            value.pop();
        }
    }
    if value.is_empty() {
        return Err(NO_VALUE_MESSAGE.to_string());
    }
    cmd["value"] = json!(value);
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    thread_local! {
        /// Values sealed for one test, on its own thread. A command that any
        /// other test runs may clear `TABS`, which the whole process shares.
        pub(crate) static SEALED_HERE: std::cell::RefCell<Vec<String>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    pub(crate) fn seal_here(value: &str) {
        SEALED_HERE.with_borrow_mut(|values| values.push(value.to_string()));
    }

    fn forms(values: &[&str]) -> Vec<String> {
        forms_of(&values.iter().map(|v| v.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn a_value_is_redacted_in_every_form_a_request_carries_it() {
        let forms = forms(&["s3cr t&é\"x"]);
        let mut response = json!({
            "data": {
                "literal": "password=s3cr t&é\"x;",
                "form": "user=a&password=s3cr+t%26%C3%A9%22x",
                "percent": "/login?p=s3cr%20t%26%C3%A9%22x",
                "lower": "p=s3cr%20t%26%c3%a9%22x",
                "json": "{\"password\":\"s3cr t&é\\\"x\"}",
                "list": ["keep me", "s3cr t&é\"x"],
            }
        });
        redact_tree_with(&mut response, &forms);
        let text = response.to_string();
        for leak in ["s3cr", "%C3%A9", "%c3%a9"] {
            assert!(!text.contains(leak), "{leak} left in {text}");
        }
        assert_eq!(response["data"]["list"][0], "keep me");
        assert_eq!(response["data"]["form"], "user=a&password=[sealed]");
    }

    /// The mixes seen in addresses and titles of Chrome 156 and Lightpanda 1.0.6.
    #[test]
    fn a_value_is_redacted_when_an_address_encodes_part_of_it() {
        let forms = forms(&["S3nhã a&b%25!\"x"]);
        for carried in [
            "127.0.0.1/r?p=S3nhã a%26b%2525!\"x",
            "127.0.0.1/r?p=S3nhã+a%26b%2525%21\"x",
            "http://a.test/r?p=S3nh%C3%A3%20a&b%25!%22x",
            "http://a.test/r?p=S3nh%E3+a%26b%2525%21%22x",
            "http://a.test/r#S3nhã a&b%25!\"x",
        ] {
            let shown = redact_with(carried, &forms).unwrap_or_default();
            assert!(shown.ends_with("[sealed]"), "{carried} became {shown}");
        }
        assert_eq!(redact_with("100%, S3nhã a+b", &forms), None);
        assert_eq!(
            redact_with("p=5%80+ok", &self::forms(&["5€ ok"])).as_deref(),
            Some("p=[sealed]")
        );
    }

    /// What Chrome 156 and Lightpanda 1.0.6 make of the line breaks in a value.
    #[test]
    fn a_value_with_line_breaks_is_redacted_however_they_are_sent() {
        for typed in ["\nab\n\ncd\n", "\r\nab\r\n\r\ncd\r\n", "\rab\r\rcd\r"] {
            let forms = forms(&[typed]);
            for carried in [
                "\r\nab\r\n\r\ncd\r\n",
                // A form, a script that encodes, and a mix of both.
                "%0D%0Aab%0D%0A%0D%0Acd%0D%0A",
                "%0aab%0a%0acd%0a",
                "%0D\nab\r%0A%0Dcd\n",
                // JSON, also inside an address.
                r"\nab\n\ncd\n",
                r"\r\nab\r\n\r\ncd\r\n",
                "%5Cnab%5Cr%5Cn%5Cncd%5Cn",
                // A single-line field, as a form sends it.
                "ab++cd",
                "ab%20%20cd",
                // A title, and an address a script did not encode.
                "ab cd",
                "abcd",
            ] {
                assert_eq!(
                    redact_with(&format!("p={carried};"), &forms).as_deref(),
                    Some("p=[sealed];"),
                    "{carried:?} for {typed:?}"
                );
            }
            assert_eq!(redact_with("ab;cd ab%20;cd", &forms), None);
        }
    }

    #[test]
    fn values_that_overlap_are_hidden_whole() {
        for (values, text, shown) in [
            // `example%` also reads the `%25` that hides the start of the next value.
            (
                &["example%", "25&abc="][..],
                "p=example%25%26abc%3D;",
                "p=[sealed];",
            ),
            // A `\\` that ends one value and starts the next, JSON-escaped.
            (&["pass\\", "\\word"], r"pass\\word", "[sealed]"),
            // A value that overlaps itself.
            (&["abab"], "ababab", "[sealed]"),
            // Two that only touch stay two.
            (&["1234", "5678"], "12345678", "[sealed][sealed]"),
            // A value inside the mark is not looked for there.
            (&["abcdefgh", "sealed"], "abcdefgh", "[sealed]"),
            // One inside another, whichever comes first.
            (&["abcdefgh", "cdef"], "abcdefgh", "[sealed]"),
            (&["1234", "12345678"], "12345678", "[sealed]"),
        ] {
            assert_eq!(redact_with(text, &forms(values)).as_deref(), Some(shown));
        }
    }

    #[test]
    fn short_values_are_not_searched_for() {
        assert!(forms(&["ab", "x", "12\r\n", "\nabc\n\n"]).is_empty());
        assert_eq!(forms(&["1234"]), vec!["1234".to_string()]);
    }

    #[test]
    fn a_plus_reads_as_a_space_or_as_itself() {
        let forms = forms(&["a b+c"]);
        assert_eq!(
            redact_with("q=a+b%2Bc", &forms).as_deref(),
            Some("q=[sealed]")
        );
        assert_eq!(
            redact_with("p=+abc", &self::forms(&[" abc"])).as_deref(),
            Some("p=[sealed]")
        );
    }

    #[test]
    fn a_sealed_fill_parses_without_a_value() {
        let cmd = parse_fill("@e3", &["--sealed", "--origin", "https://a.example"], "1")
            .unwrap()
            .unwrap();
        assert_eq!(cmd["sealed"], true);
        assert_eq!(cmd["expectOrigin"], "https://a.example");
        assert!(cmd.get("value").is_none());
        for args in [
            vec!["--sealed"],
            vec!["--sealed", "--origin"],
            vec!["--sealed", "--origin", "https://a.example", "hunter2"],
        ] {
            assert!(parse_fill("@e3", &args, "1").is_err(), "{args:?}");
        }
        // After `--`, the words are text to fill.
        assert!(parse_fill("@e3", &["--", "--sealed"], "1")
            .unwrap()
            .is_none());
        assert!(parse_fill("@e3", &["hello"], "1").unwrap().is_none());
    }

    #[test]
    fn the_value_comes_from_stdin_less_one_line_break() {
        let mut cmd = json!({ "action": "fill", "sealed": true });
        take_value_from(&mut cmd, || Ok("hunter2\r\n".to_string())).unwrap();
        assert_eq!(cmd["value"], "hunter2");
        let mut cmd = json!({ "action": "fill", "sealed": true });
        assert!(take_value_from(&mut cmd, || Ok("\n".to_string())).is_err());
        let mut plain = json!({ "action": "fill", "value": "x" });
        take_value_from(&mut plain, || panic!("read stdin for a plain fill")).unwrap();
    }

    #[test]
    fn a_password_value_reads_as_a_fixed_mask() {
        let js = super::super::element::ELEMENT_INPUT_VALUE_JS;
        assert!(
            js.contains("'password'") && js.contains("'********'"),
            "{js}"
        );
    }

    #[test]
    fn summaries_name_the_outcome() {
        let filled = summary(Some("fill"), &json!({ "filled": "@e3", "sealed": true })).unwrap();
        assert!(filled.contains("Filled and sealed @e3"));
        assert_eq!(
            summary(
                Some(FIELD_ORIGIN_ACTION),
                &json!({ "origin": "https://a.example", "visible": false, "reason": "covered" })
            )
            .as_deref(),
            Some("https://a.example (not visible: covered)")
        );
        assert!(summary(Some("fill"), &json!({ "filled": "@e3" })).is_none());
    }
}
