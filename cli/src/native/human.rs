//! Fork: human mode. `--human-mode` (or `AGENT_BROWSER_HUMAN_MODE=1`) makes a
//! session's input look like a person at a desktop Chrome to anti-bot checks,
//! which watch how input arrives as much as what the browser reports:
//!
//! - The session runs on Chrome with the coherent fingerprint
//!   (`cdp/coherent.rs`). An unset engine resolves to Chrome; another engine is
//!   refused ([`check_engine`]).
//! - The pointer moves along human paths by default (`--input-mode human`).
//! - A click presses a random point in the middle of the element instead of
//!   its exact center ([`aim`]), pauses before the press and holds the button
//!   for a moment ([`after_click_phase`]).
//! - `type` and `fill` press a key down and up for each character a US
//!   keyboard types, with Shift around shifted characters and a typist's gaps
//!   between keys ([`press_char`], [`Typist`]). Other characters, such as
//!   accented letters, go in as text. Without human mode Chrome gets inserted
//!   text and no key events at all.
//! - `scroll` moves the pointer over the target and turns the wheel in notches
//!   ([`scroll`]) instead of setting the scroll position from page script.
//!
//! The daemon reads the variable once, at start ([`init_from_env`]). The CLI
//! passes `--human-mode` to a new daemon through it and restarts a session's
//! daemon that runs with the other value.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{json, Value};

use super::actions::{DaemonState, PointerMoveOptions};
use super::cdp::client::CdpClient;
use super::cdp::types::DispatchKeyEventParams;
use super::click_point::ClickPoint;

/// The variable that turns human mode on for a daemon.
pub const ENV: &str = "AGENT_BROWSER_HUMAN_MODE";

/// The option name used in engine fallback notices.
pub const FLAG: &str = "--human-mode";

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Whether `value` turns the mode on: `1`, `true`, `yes`, or `on`.
pub fn is_on(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Reads [`ENV`] into the daemon. Called once, when the daemon starts.
pub fn init_from_env() {
    let on = std::env::var(ENV).is_ok_and(|value| is_on(&value));
    ENABLED.store(on, Ordering::Relaxed);
}

/// Whether this daemon runs in human mode.
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Turns the mode on or off for an end-to-end test, which runs the daemon in
/// the test process.
#[cfg(test)]
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

/// The session's default pointer movement.
pub fn default_input_mode() -> &'static str {
    if enabled() {
        "human"
    } else {
        "instant"
    }
}

/// Refuses an engine other than Chrome: human mode relies on Chrome's input
/// events and on the coherent Chrome fingerprint.
pub fn check_engine(engine: &str) -> Result<(), String> {
    engine_check(enabled(), engine)
}

fn engine_check(human: bool, engine: &str) -> Result<(), String> {
    if !human || engine.eq_ignore_ascii_case("chrome") {
        return Ok(());
    }
    Err(format!(
        "--human-mode needs Chrome: it relies on Chrome's input events and fingerprint, which the {engine} engine does not have. Drop --engine {engine} (or AGENT_BROWSER_ENGINE) or turn human mode off."
    ))
}

// Randomness: SplitMix64 over an atomic counter, seeded once from the OS.
// Human timing needs variety, not cryptographic strength.
static RNG: AtomicU64 = AtomicU64::new(0);
const GOLDEN_GAMMA: u64 = 0x9E37_79B9_7F4A_7C15;

fn next_u64() -> u64 {
    if RNG.load(Ordering::Relaxed) == 0 {
        let mut seed = [0u8; 8];
        let _ = getrandom::getrandom(&mut seed);
        let seed = u64::from_le_bytes(seed) | 1;
        let _ = RNG.compare_exchange(0, seed, Ordering::Relaxed, Ordering::Relaxed);
    }
    let mut z = RNG
        .fetch_add(GOLDEN_GAMMA, Ordering::Relaxed)
        .wrapping_add(GOLDEN_GAMMA);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A uniform sample in `[0, 1)`.
fn unit() -> f64 {
    (next_u64() >> 11) as f64 / (1u64 << 53) as f64
}

/// A uniform integer in `lo..=hi`.
fn between(lo: u64, hi: u64) -> u64 {
    lo + next_u64() % (hi - lo + 1)
}

/// A sample in `[0, 1)` that favors the middle, as aiming does.
fn centered() -> f64 {
    (unit() + unit()) / 2.0
}

fn millis(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

// Pointer.

/// A point in the middle 40% of a content quad (four corners, clockwise from
/// the top left), off the exact center a script computes. None without human
/// mode, so the caller keeps the center.
pub fn aim(quad: &[f64; 8]) -> Option<ClickPoint> {
    if !enabled() {
        return None;
    }
    Some(point_in_quad(
        quad,
        0.3 + 0.4 * centered(),
        0.3 + 0.4 * centered(),
    ))
}

/// The point at fractions `u` across and `v` down a quad.
fn point_in_quad(quad: &[f64; 8], u: f64, v: f64) -> ClickPoint {
    let lerp = |a: f64, b: f64, t: f64| a + (b - a) * t;
    let top = (lerp(quad[0], quad[2], u), lerp(quad[1], quad[3], u));
    let bottom = (lerp(quad[6], quad[4], u), lerp(quad[7], quad[5], u));
    ClickPoint {
        x: lerp(top.0, bottom.0, v),
        y: lerp(top.1, bottom.1, v),
    }
}

/// The pause after one phase of a click: the pointer settles before the press,
/// and the button stays down for a moment before the release.
pub async fn after_click_phase(pressed: bool) {
    if !enabled() {
        return;
    }
    let ms = if pressed {
        between(55, 140)
    } else {
        between(25, 90)
    };
    tokio::time::sleep(millis(ms)).await;
}

// Keyboard.

/// The US-layout key that types a character.
#[derive(Debug, PartialEq)]
struct Key {
    key: String,
    code: String,
    key_code: i32,
    shift: bool,
}

const SHIFT_MODIFIER: i32 = 8;

/// The key that types `ch` on a US keyboard, or None for a character no key
/// types there (accented letters, symbols outside ASCII), which goes in as
/// text.
fn key_for(ch: char) -> Option<Key> {
    const SHIFTED_DIGITS: [(char, char); 10] = [
        ('!', '1'),
        ('@', '2'),
        ('#', '3'),
        ('$', '4'),
        ('%', '5'),
        ('^', '6'),
        ('&', '7'),
        ('*', '8'),
        ('(', '9'),
        (')', '0'),
    ];
    if let Some(&(_, digit)) = SHIFTED_DIGITS.iter().find(|(shifted, _)| *shifted == ch) {
        return Some(Key {
            key: ch.to_string(),
            code: format!("Digit{digit}"),
            key_code: digit as i32,
            shift: true,
        });
    }
    if !ch.is_ascii() || ch.is_ascii_control() {
        return None;
    }
    let (key, code, key_code) = super::interaction::char_to_key_info(ch);
    if key_code == 0 || code.is_empty() {
        return None;
    }
    Some(Key {
        key,
        code,
        key_code,
        shift: ch.is_ascii_uppercase() || ":+<_>?~{|}\"".contains(ch),
    })
}

/// Pace for one `type` or `fill`: a quick typist's key holds and gaps, longer
/// after a word or a sentence and now and then a pause, scaled down for long
/// text so it stays within about eight seconds.
pub struct Typist {
    explicit_gap: Option<u64>,
    scale: f64,
}

/// Longest a human-paced text takes to type, leaving room in a command's
/// timeout.
const TYPING_BUDGET_MS: f64 = 8_000.0;
/// Average time per character at the unscaled pace.
const AVERAGE_CHAR_MS: f64 = 140.0;

impl Typist {
    /// `explicit_gap` is a `--delay`, which wins over the human gap.
    pub fn new(chars: usize, explicit_gap: Option<u64>) -> Self {
        let expected = chars as f64 * AVERAGE_CHAR_MS;
        Self {
            explicit_gap,
            scale: if expected > TYPING_BUDGET_MS {
                TYPING_BUDGET_MS / expected
            } else {
                1.0
            },
        }
    }

    fn scaled(&self, ms: u64) -> Duration {
        millis((ms as f64 * self.scale).round() as u64)
    }

    /// How long a key stays down.
    fn hold(&self) -> Duration {
        self.scaled(between(20, 60))
    }

    /// The pause after typing `ch`. Without human mode it is the explicit
    /// delay or nothing, as before.
    pub fn gap(&self, ch: char) -> Duration {
        if let Some(ms) = self.explicit_gap {
            return millis(ms);
        }
        if !enabled() {
            return Duration::ZERO;
        }
        let mut ms = between(40, 120);
        if ch == ' ' {
            ms += between(0, 110);
        }
        if matches!(ch, '.' | ',' | ';' | ':' | '!' | '?') {
            ms += between(80, 280);
        }
        if unit() < 0.03 {
            ms += between(200, 600);
        }
        self.scaled(ms)
    }
}

/// Types `ch` with a key down and up, holding Shift around a shifted character.
/// Returns false, sending nothing, when human mode is off or no US key types
/// `ch`; the caller then inserts it as text.
pub async fn press_char(
    client: &CdpClient,
    session_id: &str,
    ch: char,
    typist: &Typist,
) -> Result<bool, String> {
    if !enabled() {
        return Ok(false);
    }
    let Some(key) = key_for(ch) else {
        return Ok(false);
    };
    let modifiers = key.shift.then_some(SHIFT_MODIFIER);
    if key.shift {
        send_key(client, session_id, shift_event("keyDown")).await?;
    }
    let text = Some(ch.to_string());
    send_key(
        client,
        session_id,
        DispatchKeyEventParams {
            event_type: "keyDown".to_string(),
            key: Some(key.key.clone()),
            code: Some(key.code.clone()),
            text: text.clone(),
            unmodified_text: text,
            windows_virtual_key_code: Some(key.key_code),
            modifiers,
            location: None,
            commands: None,
        },
    )
    .await?;
    tokio::time::sleep(typist.hold()).await;
    send_key(
        client,
        session_id,
        DispatchKeyEventParams {
            event_type: "keyUp".to_string(),
            key: Some(key.key),
            code: Some(key.code),
            text: None,
            unmodified_text: None,
            windows_virtual_key_code: Some(key.key_code),
            modifiers,
            location: None,
            commands: None,
        },
    )
    .await?;
    if key.shift {
        send_key(client, session_id, shift_event("keyUp")).await?;
    }
    Ok(true)
}

fn shift_event(event_type: &str) -> DispatchKeyEventParams {
    DispatchKeyEventParams {
        event_type: event_type.to_string(),
        key: Some("Shift".to_string()),
        code: Some("ShiftLeft".to_string()),
        text: None,
        unmodified_text: None,
        windows_virtual_key_code: Some(16),
        modifiers: (event_type == "keyDown").then_some(SHIFT_MODIFIER),
        location: Some(1),
        commands: None,
    }
}

async fn send_key(
    client: &CdpClient,
    session_id: &str,
    params: DispatchKeyEventParams,
) -> Result<(), String> {
    client
        .send_command_typed::<_, Value>("Input.dispatchKeyEvent", &params, Some(session_id))
        .await
        .map(|_| ())
}

/// Whether `fill` types `value` key by key. A value with line breaks or tabs
/// is inserted as text even in human mode: typed, a line break is Enter, which
/// submits a form from a single-line field.
pub fn fill_types(value: &str) -> bool {
    enabled() && types_as_keys(value)
}

fn types_as_keys(value: &str) -> bool {
    !value.contains(['\n', '\r', '\t'])
}

// Wheel.

/// One wheel notch, as Chrome on Linux and Windows scrolls a mouse wheel.
const NOTCH: f64 = 100.0;

/// Splits a scroll distance into wheel notches, the last one taking the rest.
fn notches(total: f64) -> Vec<f64> {
    let mut left = total.abs();
    let mut steps = Vec::new();
    while left > 0.0 {
        let step = left.min(NOTCH);
        steps.push(step.copysign(total));
        left -= step;
    }
    steps
}

/// `scroll` in human mode: moves the pointer over the target (the element, or
/// for the page the spot where the pointer already is) and turns the wheel.
pub async fn scroll(
    state: &mut DaemonState,
    selector: Option<&str>,
    delta_x: f64,
    delta_y: f64,
) -> Result<Value, String> {
    let mgr = state.browser.as_ref().ok_or("Browser not launched")?;
    let client = mgr.client.clone();
    let page_session = mgr.active_session_id()?.to_string();
    let (x, y, session, offset) = match selector {
        Some(selector) => {
            let (x, y, session) = super::element::resolve_element_center(
                &client,
                &page_session,
                &state.ref_map,
                selector,
                &state.iframe_sessions,
                false,
            )
            .await?;
            let offset = super::element::session_viewport_offset(
                &client,
                &page_session,
                &session,
                &state.iframe_sessions,
            )
            .await?;
            super::action_event::emit_point(
                &client,
                &page_session,
                &session,
                &state.iframe_sessions,
                (x, y),
            )
            .await;
            (x, y, session, offset)
        }
        None => {
            let (width, height) = viewport_size(&client, &page_session).await?;
            let (px, py) = (state.mouse_state.x, state.mouse_state.y);
            let (x, y) = if px > 0.0 && py > 0.0 && px < width && py < height {
                (px, py)
            } else {
                (
                    width * (0.35 + 0.3 * unit()),
                    height * (0.35 + 0.3 * unit()),
                )
            };
            (x, y, page_session, (0.0, 0.0))
        }
    };
    super::actions::move_mouse_interpolated(
        &client,
        &session,
        &mut state.mouse_state,
        x,
        y,
        &PointerMoveOptions {
            mode: "human".to_string(),
            seed: next_u64(),
            duration_ms: 0,
            steps: None,
        },
        0,
        offset,
        &state.recording_state.shared_cursor,
    )
    .await?;
    let (xs, ys) = (notches(delta_x), notches(delta_y));
    for index in 0..xs.len().max(ys.len()) {
        client
            .send_command(
                "Input.dispatchMouseEvent",
                Some(json!({
                    "type": "mouseWheel",
                    "x": x,
                    "y": y,
                    "deltaX": xs.get(index).copied().unwrap_or(0.0),
                    "deltaY": ys.get(index).copied().unwrap_or(0.0),
                })),
                Some(&session),
            )
            .await?;
        tokio::time::sleep(millis(between(30, 90))).await;
    }
    // Chrome animates wheel scrolls; let it settle before the next read.
    tokio::time::sleep(millis(250)).await;
    Ok(json!({ "scrolled": true }))
}

pub(super) async fn viewport_size(
    client: &CdpClient,
    session_id: &str,
) -> Result<(f64, f64), String> {
    let result = client
        .send_command(
            "Runtime.evaluate",
            Some(json!({
                "expression": "[innerWidth, innerHeight]",
                "returnByValue": true,
            })),
            Some(session_id),
        )
        .await?;
    let size = result
        .get("result")
        .and_then(|r| r.get("value"))
        .and_then(Value::as_array)
        .ok_or("Cannot read the viewport size")?;
    let read = |index: usize| size.get(index).and_then(Value::as_f64).unwrap_or(0.0);
    Ok((read(0), read(1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_switch() {
        for value in ["1", "true", "YES", " on "] {
            assert!(is_on(value), "{value}");
        }
        for value in ["", "0", "false", "off", "human"] {
            assert!(!is_on(value), "{value}");
        }
    }

    #[test]
    fn keys_for_a_us_keyboard() {
        let key = key_for('a').unwrap();
        assert_eq!(
            (key.code.as_str(), key.key_code, key.shift),
            ("KeyA", 65, false)
        );
        let key = key_for('A').unwrap();
        assert_eq!(
            (key.key.as_str(), key.code.as_str(), key.shift),
            ("A", "KeyA", true)
        );
        let key = key_for('!').unwrap();
        assert_eq!(
            (key.code.as_str(), key.key_code, key.shift),
            ("Digit1", '1' as i32, true)
        );
        let key = key_for('?').unwrap();
        assert_eq!((key.code.as_str(), key.shift), ("Slash", true));
        let key = key_for(' ').unwrap();
        assert_eq!((key.code.as_str(), key.shift), ("Space", false));
        let key = key_for('.').unwrap();
        assert_eq!(
            (key.code.as_str(), key.key_code, key.shift),
            ("Period", 190, false)
        );
    }

    #[test]
    fn characters_without_a_us_key_go_in_as_text() {
        for ch in ['ç', 'é', 'ã', '€', '😀', '\n', '\t'] {
            assert_eq!(key_for(ch), None, "{ch:?}");
        }
    }

    #[test]
    fn aim_stays_in_the_middle_of_the_box() {
        let quad = [10.0, 20.0, 110.0, 20.0, 110.0, 60.0, 10.0, 60.0];
        for _ in 0..1000 {
            let point = point_in_quad(&quad, 0.3 + 0.4 * centered(), 0.3 + 0.4 * centered());
            assert!((40.0..=80.0).contains(&point.x), "{point:?}");
            assert!((32.0..=48.0).contains(&point.y), "{point:?}");
        }
        assert_eq!(
            point_in_quad(&quad, 0.5, 0.5),
            ClickPoint { x: 60.0, y: 40.0 }
        );
    }

    #[test]
    fn aim_is_off_without_human_mode() {
        let quad = [0.0, 0.0, 10.0, 0.0, 10.0, 10.0, 0.0, 10.0];
        assert_eq!(aim(&quad), None);
    }

    #[test]
    fn explicit_delay_wins_and_no_gap_without_human_mode() {
        assert_eq!(Typist::new(5, Some(70)).gap('a'), millis(70));
        assert_eq!(Typist::new(5, None).gap('a'), Duration::ZERO);
    }

    #[test]
    fn long_text_is_paced_within_the_budget() {
        assert_eq!(Typist::new(10, None).scale, 1.0);
        let long = Typist::new(400, None);
        assert!(long.scale < 1.0);
        assert!(400.0 * AVERAGE_CHAR_MS * long.scale <= TYPING_BUDGET_MS + 1.0);
    }

    #[test]
    fn wheel_notches_add_up() {
        assert_eq!(notches(0.0), Vec::<f64>::new());
        assert_eq!(notches(250.0), vec![100.0, 100.0, 50.0]);
        assert_eq!(notches(-120.0), vec![-100.0, -20.0]);
        assert_eq!(notches(300.0).iter().sum::<f64>(), 300.0);
    }

    #[test]
    fn fill_keeps_line_breaks_as_text() {
        assert!(types_as_keys("Hello World!"));
        for value in ["line\nbreak", "tab\there", "cr\r"] {
            assert!(!types_as_keys(value), "{value:?}");
        }
        // Off in unit tests, so nothing is typed.
        assert!(!fill_types("hello"));
    }

    #[test]
    fn other_engines_are_refused_only_in_human_mode() {
        assert!(engine_check(true, "chrome").is_ok());
        assert!(engine_check(true, "Chrome").is_ok());
        for engine in ["lightpanda", "obscura", "firefox"] {
            let error = engine_check(true, engine).unwrap_err();
            assert!(error.contains("--human-mode needs Chrome"), "{error}");
            assert!(engine_check(false, engine).is_ok());
        }
        assert_eq!(default_input_mode(), "instant");
    }

    #[test]
    fn samples_stay_in_range() {
        for _ in 0..1000 {
            let sample = unit();
            assert!((0.0..1.0).contains(&sample));
            assert!((5..=9).contains(&between(5, 9)));
        }
    }
}
