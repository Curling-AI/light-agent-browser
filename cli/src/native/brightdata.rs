//! Fork: the Bright Data Browser API as a browser provider (`-p brightdata`).
//!
//! The Browser API is a remote Chrome that Bright Data runs on its residential
//! network, with its own fingerprints and unblocking. A client attaches to it
//! over CDP at `wss://brd.superproxy.io:9222`, authenticating with the Browser
//! API zone's username and password.
//!
//! The panel shows the endpoint with the credentials inside the URL. The CDP
//! client does not send URL credentials, so they move to an
//! `Authorization: Basic` header ([`endpoint`]). An endpoint without
//! credentials is used as given, for a gateway that adds them itself (Maestro
//! keeps provider credentials out of the assistants' pods).
//!
//! What the Browser API does differently from a local Chrome, from Bright Data's
//! docs: one session browses one domain (navigating to another domain fails);
//! a session ends after 5 minutes without CDP commands or network activity,
//! and after 60 minutes at most; without KYC, only pages the site's robots.txt
//! allows open; and it solves CAPTCHAs by default unless the zone turns that
//! off.

use std::env;

use base64::Engine;

/// The provider's names for `-p` and `AGENT_BROWSER_PROVIDER`.
pub fn is_provider(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "brightdata" | "bright-data" | "bright_data"
    )
}

const DEFAULT_HOST: &str = "brd.superproxy.io:9222";

/// Where and how to attach.
#[derive(Debug, PartialEq)]
pub struct Endpoint {
    /// The CDP WebSocket URL, without credentials.
    pub ws_url: String,
    /// The handshake headers: `Authorization: Basic` when there are credentials.
    pub headers: Option<Vec<(String, String)>>,
}

/// The endpoint from the environment:
///
/// - `BRIGHTDATA_BROWSER_WS`: the zone's endpoint as the panel shows it
///   (`wss://USER:PASS@brd.superproxy.io:9222`), or an endpoint without
///   credentials.
/// - `BRIGHTDATA_BROWSER_AUTH`: `USER:PASS` for the default endpoint, used when
///   `BRIGHTDATA_BROWSER_WS` is unset.
/// - `BRIGHTDATA_BROWSER_COUNTRY`: a two-letter country the session exits from,
///   added to the username as `-country-<cc>`.
pub fn endpoint() -> Result<Endpoint, String> {
    let read = |name: &str| {
        env::var(name)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    endpoint_from(
        read("BRIGHTDATA_BROWSER_WS").as_deref(),
        read("BRIGHTDATA_BROWSER_AUTH").as_deref(),
        read("BRIGHTDATA_BROWSER_COUNTRY").as_deref(),
    )
}

fn endpoint_from(
    ws: Option<&str>,
    auth: Option<&str>,
    country: Option<&str>,
) -> Result<Endpoint, String> {
    let country = country
        .map(|country| {
            let country = country.to_ascii_lowercase();
            if country.len() == 2 && country.bytes().all(|b| b.is_ascii_lowercase()) {
                Ok(country)
            } else {
                Err(format!(
                    "BRIGHTDATA_BROWSER_COUNTRY must be a two-letter country code, got '{country}'"
                ))
            }
        })
        .transpose()?;
    let (mut url, credentials) = match (ws, auth) {
        (Some(ws), _) => {
            let mut url = url::Url::parse(ws)
                .map_err(|e| format!("BRIGHTDATA_BROWSER_WS is not a URL: {e}"))?;
            if !matches!(url.scheme(), "ws" | "wss") || url.host_str().is_none() {
                return Err(
                    "BRIGHTDATA_BROWSER_WS must be a ws:// or wss:// URL with a host".to_string(),
                );
            }
            let credentials = (!url.username().is_empty()).then(|| {
                let user = percent_decode(url.username());
                let pass = url.password().map(percent_decode).unwrap_or_default();
                (user, pass)
            });
            let _ = url.set_username("");
            let _ = url.set_password(None);
            (url, credentials)
        }
        (None, Some(auth)) => {
            let (user, pass) = auth
                .split_once(':')
                .filter(|(user, pass)| !user.is_empty() && !pass.is_empty())
                .ok_or("BRIGHTDATA_BROWSER_AUTH must be USER:PASS, as the zone's panel shows")?;
            let url = url::Url::parse(&format!("wss://{DEFAULT_HOST}"))
                .map_err(|e| format!("Bright Data endpoint: {e}"))?;
            (url, Some((user.to_string(), pass.to_string())))
        }
        (None, None) => {
            return Err(
                "The brightdata provider needs BRIGHTDATA_BROWSER_WS (the Browser API endpoint from the zone's panel) or BRIGHTDATA_BROWSER_AUTH (USER:PASS)"
                    .to_string(),
            )
        }
    };
    let headers = match credentials {
        Some((user, pass)) => {
            let user = match &country {
                Some(country) if !user.contains("-country-") => {
                    format!("{user}-country-{country}")
                }
                _ => user,
            };
            let token = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
            Some(vec![("Authorization".to_string(), format!("Basic {token}"))])
        }
        None if country.is_some() => {
            return Err(
                "BRIGHTDATA_BROWSER_COUNTRY needs the zone credentials, in BRIGHTDATA_BROWSER_WS or BRIGHTDATA_BROWSER_AUTH"
                    .to_string(),
            )
        }
        None => None,
    };
    // A root path keeps the URL in the form the CDP client expects.
    if url.path().is_empty() {
        url.set_path("/");
    }
    Ok(Endpoint {
        ws_url: url.to_string(),
        headers,
    })
}

fn percent_decode(value: &str) -> String {
    urlencoding::decode(value)
        .map(|decoded| decoded.into_owned())
        .unwrap_or_else(|_| value.to_string())
}

/// How long the CLI waits for the daemon's answer to a command that names
/// this provider. Attaching to the Browser API and loading the first page took
/// 9 to 28 seconds in tests, past the CLI's usual 30-second floor once a slow
/// page is added; the command still ran, but the CLI reported its outcome as
/// unknown. None for other commands.
pub fn read_floor_ms(cmd: &serde_json::Value) -> Option<u64> {
    provider_read_floor_ms(
        cmd.get("settings")
            .and_then(|settings| settings.get("provider"))
            .and_then(serde_json::Value::as_str),
    )
}

/// [`read_floor_ms`] for a provider name, such as the one a session's daemon
/// was started with.
pub fn provider_read_floor_ms(provider: Option<&str>) -> Option<u64> {
    provider
        .filter(|provider| is_provider(provider))
        .map(|_| 90_000)
}

/// How long each CDP command of a Browser API session waits for its answer.
/// `Page.navigate` answers only once the page has loaded; through Maestro's
/// gateway in a Kind test it took more than the 30-second default, so the
/// command failed although the page loaded. None for other providers.
pub fn command_timeout(provider: &str) -> Option<std::time::Duration> {
    is_provider(provider).then(|| std::time::Duration::from_secs(85))
}

/// What to do about a refusal the Browser API names with a string CDP error
/// code (decoded by `cdp/error_compat.rs`). None for other codes.
pub fn refusal_hint(code: &str) -> Option<&'static str> {
    match code {
        "navigate_domains_limit" => Some("A Bright Data Browser API session browses one domain: run `close`, then open the other site, or use another `--session` for it"),
        "brob" => Some("Until the Bright Data account passes KYC, the Browser API only opens pages the site's robots.txt allows"),
        "brul" => Some("Bright Data's compliance rules restrict this site; access needs a KYC-verified account and a request to Bright Data"),
        _ => None,
    }
}

/// Usage of `captcha solve`, for its parse errors and the help.
pub const CAPTCHA_SOLVE_USAGE: &str = "captcha solve [--timeout <ms>]";

/// How long `captcha solve` waits for the solver by default.
const CAPTCHA_DEFAULT_TIMEOUT_MS: u64 = 60_000;

/// How long the solver looks for a captcha on the page before it reports none
/// (`detectTimeout`). Solving one takes longer, up to the command's timeout.
const CAPTCHA_DETECT_MS: u64 = 30_000;

/// The answer of a browser that has no `Captcha` domain, any but the Browser
/// API.
const CAPTCHA_UNSUPPORTED: &str = "captcha solve needs a Bright Data Browser API session (-p brightdata): this browser has no captcha solver";

/// Parses `captcha solve [--timeout <ms>]` (hooked in `commands.rs`).
pub fn parse_captcha(
    rest: &[&str],
    id: &str,
) -> Result<serde_json::Value, crate::commands::ParseError> {
    use crate::commands::ParseError;
    match rest.first().copied() {
        Some("solve") => {
            let mut timeout = CAPTCHA_DEFAULT_TIMEOUT_MS;
            let mut index = 1;
            while index < rest.len() {
                match rest[index] {
                    "--timeout" => {
                        let raw =
                            rest.get(index + 1)
                                .ok_or_else(|| ParseError::MissingArguments {
                                    context: "captcha solve --timeout".to_string(),
                                    usage: CAPTCHA_SOLVE_USAGE,
                                })?;
                        timeout =
                            raw.parse::<u64>()
                                .ok()
                                .filter(|ms| *ms > 0)
                                .ok_or_else(|| ParseError::InvalidValue {
                                    message: format!(
                                        "--timeout expects a number of ms above 0, got '{}'",
                                        raw
                                    ),
                                    usage: CAPTCHA_SOLVE_USAGE,
                                })?;
                        index += 2;
                    }
                    other => {
                        return Err(ParseError::InvalidValue {
                            message: format!("Unknown captcha solve option: {}", other),
                            usage: CAPTCHA_SOLVE_USAGE,
                        })
                    }
                }
            }
            Ok(serde_json::json!({ "id": id, "action": "captcha_solve", "timeout": timeout }))
        }
        Some(other) => Err(ParseError::UnknownSubcommand {
            subcommand: other.to_string(),
            valid_options: &["solve"],
        }),
        None => Err(ParseError::MissingArguments {
            context: "captcha".to_string(),
            usage: CAPTCHA_SOLVE_USAGE,
        }),
    }
}

/// `captcha solve`: asks the Browser API to solve the captcha on the active
/// page with `Captcha.solve`, one of Bright Data's own CDP commands, and
/// reports the solver's answer: `status` is `solve_finished`, `solve_failed`,
/// `not_detected` or `invalid`, with the captcha's `type` and the solver's
/// `error` when it gives them. The solver also works on its own while a page
/// loads; this is for a captcha a page shows after it loaded, such as a
/// script sending the visitor to a captcha page. Once it solves one, Bright
/// Data submits the captcha's form, so the page usually moves on.
pub async fn handle_captcha_solve(
    cmd: &serde_json::Value,
    state: &super::actions::DaemonState,
) -> Result<serde_json::Value, String> {
    let timeout_ms = cmd
        .get("timeout")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(CAPTCHA_DEFAULT_TIMEOUT_MS);
    let mgr = state.browser.as_ref().ok_or("Browser not launched")?;
    let session_id = mgr.active_session_id()?.to_string();
    // The command waits for the solver, not for the client's usual answer.
    let previous = mgr.client.command_timeout();
    mgr.client
        .set_command_timeout(std::time::Duration::from_millis(timeout_ms).max(previous));
    let reply = mgr
        .client
        .send_command(
            "Captcha.solve",
            Some(serde_json::json!({ "detectTimeout": timeout_ms.min(CAPTCHA_DETECT_MS) })),
            Some(&session_id),
        )
        .await;
    mgr.client.set_command_timeout(previous);
    let reply = reply.map_err(|error| {
        if captcha_domain_missing(&error) {
            CAPTCHA_UNSUPPORTED.to_string()
        } else {
            error
        }
    })?;
    Ok(serde_json::json!({
        "status": reply.get("status").cloned().unwrap_or(serde_json::Value::Null),
        "type": reply.get("type").cloned().unwrap_or(serde_json::Value::Null),
        "error": reply.get("error").cloned().unwrap_or(serde_json::Value::Null),
    }))
}

/// The line `captcha solve` prints for its answer (hooked in `output.rs`);
/// None for other actions.
pub fn captcha_solve_summary(action: Option<&str>, data: &serde_json::Value) -> Option<String> {
    if action != Some("captcha_solve") {
        return None;
    }
    let field = |name: &str| {
        data.get(name)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
    };
    let kind = match field("type") {
        "" => String::new(),
        kind => format!(" ({})", kind),
    };
    Some(match field("status") {
        "solve_finished" => format!(
            "{} Captcha solved{}",
            crate::color::success_indicator(),
            kind
        ),
        "not_detected" => "No captcha found on the page".to_string(),
        status => {
            let error = match field("error") {
                "" => String::new(),
                error => format!(": {}", error),
            };
            format!(
                "{} Captcha not solved ({}){}{}",
                crate::color::error_indicator(),
                status,
                kind,
                error
            )
        }
    })
}

/// Whether a CDP error says the browser has no `Captcha.solve`.
fn captcha_domain_missing(error: &str) -> bool {
    error.contains("wasn't found") || error.contains("-32601")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captcha_solve_parses_its_timeout() {
        let command = parse_captcha(&["solve"], "1").unwrap();
        assert_eq!(command["action"], "captcha_solve");
        assert_eq!(command["timeout"], CAPTCHA_DEFAULT_TIMEOUT_MS);
        let command = parse_captcha(&["solve", "--timeout", "5000"], "1").unwrap();
        assert_eq!(command["timeout"], 5000);
        for bad in [
            vec!["solve", "--timeout"],
            vec!["solve", "--timeout", "0"],
            vec!["solve", "--timeout", "soon"],
            vec!["solve", "--wait"],
            vec!["check"],
            vec![],
        ] {
            assert!(parse_captcha(&bad, "1").is_err(), "{:?}", bad);
        }
    }

    #[test]
    fn captcha_solve_summary_names_the_outcome() {
        let line =
            |data: serde_json::Value| captcha_solve_summary(Some("captcha_solve"), &data).unwrap();
        assert!(
            line(serde_json::json!({"status": "solve_finished", "type": "usercaptcha"}))
                .contains("Captcha solved (usercaptcha)")
        );
        assert_eq!(
            line(serde_json::json!({"status": "not_detected"})),
            "No captcha found on the page"
        );
        assert!(
            line(serde_json::json!({"status": "solve_failed", "error": "timeout"}))
                .contains("Captcha not solved (solve_failed): timeout")
        );
        assert!(captcha_solve_summary(Some("cookies_get"), &serde_json::json!({})).is_none());
    }

    #[test]
    fn a_browser_without_the_captcha_domain_is_named() {
        assert!(captcha_domain_missing(
            "CDP error (Captcha.solve): 'Captcha.solve' wasn't found"
        ));
        assert!(!captcha_domain_missing("CDP command timed out after 85s"));
    }

    fn basic(user: &str, pass: &str) -> Option<Vec<(String, String)>> {
        let token = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
        Some(vec![(
            "Authorization".to_string(),
            format!("Basic {token}"),
        )])
    }

    #[test]
    fn panel_url_moves_credentials_to_a_header() {
        let endpoint = endpoint_from(
            Some("wss://brd-customer-hl_1-zone-browser:s3cr3t@brd.superproxy.io:9222"),
            None,
            None,
        )
        .unwrap();
        assert_eq!(endpoint.ws_url, "wss://brd.superproxy.io:9222/");
        assert_eq!(
            endpoint.headers,
            basic("brd-customer-hl_1-zone-browser", "s3cr3t")
        );
        assert!(!endpoint.ws_url.contains("s3cr3t"));
    }

    #[test]
    fn auth_uses_the_default_endpoint() {
        let endpoint = endpoint_from(None, Some("user:pass"), None).unwrap();
        assert_eq!(endpoint.ws_url, "wss://brd.superproxy.io:9222/");
        assert_eq!(endpoint.headers, basic("user", "pass"));
    }

    #[test]
    fn the_url_wins_over_auth() {
        let endpoint =
            endpoint_from(Some("wss://a:b@example.test:9222"), Some("c:d"), None).unwrap();
        assert_eq!(endpoint.ws_url, "wss://example.test:9222/");
        assert_eq!(endpoint.headers, basic("a", "b"));
    }

    #[test]
    fn country_is_added_to_the_username_once() {
        let endpoint = endpoint_from(None, Some("user:pass"), Some("BR")).unwrap();
        assert_eq!(endpoint.headers, basic("user-country-br", "pass"));
        let endpoint = endpoint_from(None, Some("user-country-us:pass"), Some("br")).unwrap();
        assert_eq!(endpoint.headers, basic("user-country-us", "pass"));
    }

    #[test]
    fn a_gateway_url_without_credentials_is_used_as_given() {
        let endpoint = endpoint_from(
            Some("ws://browser-proxy.browser-proxy.svc:9222"),
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            endpoint.ws_url,
            "ws://browser-proxy.browser-proxy.svc:9222/"
        );
        assert_eq!(endpoint.headers, None);
        assert!(endpoint_from(Some("ws://gateway:9222"), None, Some("br")).is_err());
    }

    #[test]
    fn encoded_credentials_are_decoded() {
        let endpoint = endpoint_from(Some("wss://us%3Aer:p%40ss@host:9222"), None, None).unwrap();
        assert_eq!(endpoint.headers, basic("us:er", "p@ss"));
    }

    #[test]
    fn bad_settings_are_refused() {
        assert!(endpoint_from(None, None, None).is_err());
        assert!(endpoint_from(Some("https://host"), None, None).is_err());
        assert!(endpoint_from(Some("not a url"), None, None).is_err());
        assert!(endpoint_from(None, Some("no-password"), None).is_err());
        assert!(endpoint_from(None, Some("user:pass"), Some("bra")).is_err());
    }

    #[test]
    fn commands_naming_the_provider_wait_longer() {
        let cmd = serde_json::json!({"action": "navigate", "settings": {"provider": "brightdata"}});
        assert_eq!(read_floor_ms(&cmd), Some(90_000));
        let cmd =
            serde_json::json!({"action": "navigate", "settings": {"provider": "browserless"}});
        assert_eq!(read_floor_ms(&cmd), None);
        assert_eq!(read_floor_ms(&serde_json::json!({"action": "title"})), None);
        assert_eq!(provider_read_floor_ms(Some("bright-data")), Some(90_000));
        assert_eq!(provider_read_floor_ms(None), None);
    }

    #[test]
    fn browser_api_commands_wait_longer() {
        assert_eq!(
            command_timeout("brightdata"),
            Some(std::time::Duration::from_secs(85))
        );
        assert_eq!(command_timeout("browserless"), None);
    }

    #[test]
    fn provider_names() {
        for name in ["brightdata", "BrightData", "bright-data", "bright_data"] {
            assert!(is_provider(name), "{name}");
        }
        assert!(!is_provider("browserless"));
    }

    #[test]
    fn explains_known_refusals_only() {
        assert!(refusal_hint("navigate_domains_limit")
            .unwrap()
            .contains("one domain"));
        assert!(refusal_hint("brob").unwrap().contains("robots.txt"));
        assert!(refusal_hint("brul").unwrap().contains("compliance"));
        assert_eq!(refusal_hint("other"), None);
    }
}
