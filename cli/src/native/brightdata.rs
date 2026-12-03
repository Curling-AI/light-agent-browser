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

#[cfg(test)]
mod tests {
    use super::*;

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
