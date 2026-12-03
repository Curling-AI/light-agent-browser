//! Chrome launched without what only an automated Chrome declares: the headless
//! User-Agent, `navigator.webdriver` and the 800x600 screen, while keeping the
//! client hints a real Chrome sends. `AGENT_BROWSER_COHERENT_CHROME` turns it
//! on. Fork-only, see FORK.md.

use std::path::Path;

use serde_json::{json, Value};

use super::chrome::LaunchOptions;

pub(super) const WINDOW_SIZE: (u32, u32) = (1920, 1080);

/// Arguments that go before the user's, so an explicit one still wins.
pub(super) fn launch_args(options: &LaunchOptions, user_args: &[String]) -> Vec<String> {
    if !options.coherent_fingerprint {
        return Vec::new();
    }
    let mut args = vec!["--disable-blink-features=AutomationControlled".to_string()];
    if options.effectively_headless() {
        // Headless reports an 800x600 screen under any window without this.
        let (width, height) = user_args
            .iter()
            .rev()
            .find_map(|arg| window_size(arg))
            .or(options.viewport_size)
            .unwrap_or(WINDOW_SIZE);
        args.push(format!("--screen-info={{{width}x{height}}}"));
    }
    args
}

fn window_size(arg: &str) -> Option<(u32, u32)> {
    let (width, height) = arg.strip_prefix("--window-size=")?.split_once(',')?;
    Some((width.trim().parse().ok()?, height.trim().parse().ok()?))
}

/// A launch flag because a per-target CDP override misses a popup's first
/// request and service workers, both measured against real Chromium. Headed
/// Chrome already sends its real UA.
///
/// The flag costs the client hints: once its User-Agent is overridden, Chrome
/// sends no `Sec-CH-UA` headers and reports no `navigator.userAgentData`
/// brands, which a real Chrome never does. The returned
/// `Emulation.setUserAgentOverride` parameters put them back on each page
/// target. A User-Agent the user set wins and gets none.
pub(super) fn add_user_agent(options: &mut LaunchOptions, chrome_path: &Path) -> Option<Value> {
    if !options.coherent_fingerprint || !options.effectively_headless() {
        return None;
    }
    let identity = Identity::parse(&crate::doctor::chrome::query_chrome_version(chrome_path)?)?;
    let host = Host::current();
    let user_set = options.user_agent.is_some()
        || options
            .args
            .iter()
            .any(|arg| arg.starts_with("--user-agent="));
    options
        .args
        .insert(0, format!("--user-agent={}", identity.user_agent(&host)));
    (!user_set).then(|| identity.override_params(&host))
}

/// The Chrome build, as its `--version` names it.
#[derive(Debug, PartialEq)]
struct Identity {
    /// `Google Chrome` for Google-branded builds, Chrome for Testing included.
    /// None for Chromium, which reports only the Chromium and greased brands.
    brand: Option<&'static str>,
    major: u32,
    full_version: String,
}

impl Identity {
    /// No version means no flag: the headless UA beats a wrong one.
    fn parse(version_output: &str) -> Option<Self> {
        let words: Vec<&str> = version_output.split_whitespace().collect();
        let at = words.iter().position(|word| is_version(word))?;
        let full_version = words[at].to_string();
        let major = full_version.split('.').next()?.parse().ok()?;
        let brand = words[..at]
            .join(" ")
            .starts_with("Google Chrome")
            .then_some("Google Chrome");
        Some(Self {
            brand,
            major,
            full_version,
        })
    }

    /// The reduced UA of a headed Chrome, which the headless one differs from
    /// only by its product name.
    fn user_agent(&self, host: &Host) -> String {
        format!(
            "Mozilla/5.0 ({}) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{}.0.0.0 Safari/537.36",
            host.ua_platform, self.major
        )
    }

    /// What Chrome itself reports without an override, field by field as
    /// `GetUserAgentMetadata` in Chromium's
    /// `components/embedder_support/user_agent_utils.cc` fills it.
    fn override_params(&self, host: &Host) -> Value {
        let major = self.major.to_string();
        json!({
            "userAgent": self.user_agent(host),
            "userAgentMetadata": {
                "brands": brand_list(self.major, self.brand, &major, false),
                "fullVersionList": brand_list(self.major, self.brand, &self.full_version, true),
                "fullVersion": self.full_version,
                "platform": host.platform,
                "platformVersion": host.platform_version,
                "architecture": host.architecture,
                "model": "",
                "mobile": false,
                "bitness": host.bitness,
                "wow64": false,
                "formFactors": ["Desktop"],
            }
        })
    }
}

fn is_version(word: &str) -> bool {
    let mut parts = word.split('.');
    let numeric = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    parts.clone().count() >= 2 && parts.all(numeric)
}

/// The machine, as a desktop Chrome on it describes itself.
struct Host {
    /// The frozen platform token of the reduced User-Agent.
    ua_platform: &'static str,
    /// `navigator.userAgentData.platform`.
    platform: &'static str,
    platform_version: String,
    architecture: &'static str,
    bitness: &'static str,
}

impl Host {
    fn current() -> Self {
        let (ua_platform, platform) = if cfg!(target_os = "macos") {
            ("Macintosh; Intel Mac OS X 10_15_7", "macOS")
        } else if cfg!(windows) {
            ("Windows NT 10.0; Win64; x64", "Windows")
        } else {
            ("X11; Linux x86_64", "Linux")
        };
        Self {
            ua_platform,
            platform,
            platform_version: platform_version(),
            architecture: if cfg!(any(target_arch = "aarch64", target_arch = "arm")) {
                "arm"
            } else {
                "x86"
            },
            bitness: if cfg!(target_pointer_width = "64") {
                "64"
            } else {
                "32"
            },
        }
    }
}

/// Chrome's `platformVersion`: empty on Linux and the OS version on macOS. On
/// Windows Chrome reads an API contract version from the registry; its own
/// fallback stands in for it here.
fn platform_version() -> String {
    if cfg!(target_os = "macos") {
        std::process::Command::new("sw_vers")
            .arg("-productVersion")
            .output()
            .ok()
            .and_then(|output| String::from_utf8(output.stdout).ok())
            .map(|version| three_part_version(version.trim()))
            .unwrap_or_default()
    } else if cfg!(windows) {
        "19.0.0".to_string()
    } else {
        String::new()
    }
}

fn three_part_version(version: &str) -> String {
    let mut parts: Vec<&str> = version.split('.').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return String::new();
    }
    parts.resize(3, "0");
    parts.join(".")
}

/// Chrome's greased brand list, seeded by the major version
/// (`GenerateBrandVersionList` and `ShuffleBrandList` in Chromium's
/// `components/embedder_support/user_agent_utils.cc`).
fn brand_list(seed: u32, brand: Option<&str>, version: &str, full: bool) -> Vec<Value> {
    const CHARS: [&str; 11] = [" ", "(", ":", "-", ".", "/", ")", ";", "=", "?", "_"];
    const VERSIONS: [&str; 3] = ["8", "99", "24"];
    const ORDERS: [[usize; 3]; 6] = [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ];
    let seed = seed as usize;
    let grease_version = VERSIONS[seed % VERSIONS.len()];
    let mut list = vec![
        (
            format!(
                "Not{}A{}Brand",
                CHARS[seed % CHARS.len()],
                CHARS[(seed + 1) % CHARS.len()]
            ),
            if full {
                format!("{grease_version}.0.0.0")
            } else {
                grease_version.to_string()
            },
        ),
        ("Chromium".to_string(), version.to_string()),
    ];
    if let Some(brand) = brand {
        list.push((brand.to_string(), version.to_string()));
    }
    let order = if list.len() == 2 {
        vec![seed % 2, (seed + 1) % 2]
    } else {
        ORDERS[seed % ORDERS.len()].to_vec()
    };
    let mut shuffled = vec![Value::Null; list.len()];
    for (index, (name, version)) in list.into_iter().enumerate() {
        shuffled[order[index]] = json!({ "brand": name, "version": version });
    }
    shuffled
}

#[cfg(test)]
mod tests {
    use super::super::chrome::build_chrome_args;
    use super::*;

    fn coherent(args: &[&str]) -> LaunchOptions {
        LaunchOptions {
            coherent_fingerprint: true,
            args: args.iter().map(|arg| arg.to_string()).collect(),
            ..Default::default()
        }
    }

    fn chrome_args(options: &LaunchOptions) -> Vec<String> {
        build_chrome_args(options).unwrap().args
    }

    fn linux() -> Host {
        Host {
            ua_platform: "X11; Linux x86_64",
            platform: "Linux",
            platform_version: String::new(),
            architecture: "arm",
            bitness: "64",
        }
    }

    fn brands(list: &[Value]) -> Vec<String> {
        list.iter()
            .map(|b| {
                format!(
                    "{}/{}",
                    b["brand"].as_str().unwrap(),
                    b["version"].as_str().unwrap()
                )
            })
            .collect()
    }

    #[test]
    fn identity_reads_the_build() {
        for (output, brand) in [
            ("Chromium 156.0.8078.79 Alpine Linux", None),
            (
                "Google Chrome for Testing 156.0.8078.79",
                Some("Google Chrome"),
            ),
            ("Google Chrome 156.0.8078.79", Some("Google Chrome")),
        ] {
            let identity = Identity::parse(output).unwrap();
            assert_eq!(identity.brand, brand, "{output}");
            assert_eq!(identity.major, 156);
            assert_eq!(identity.full_version, "156.0.8078.79");
            let user_agent = identity.user_agent(&linux());
            assert!(user_agent.contains(" Chrome/156.0.0.0 "), "{user_agent}");
            assert!(user_agent.contains("(X11; Linux x86_64)"), "{user_agent}");
            assert!(!user_agent.contains("Headless"), "{user_agent}");
        }
    }

    #[test]
    fn identity_needs_a_version() {
        for output in ["", "Chromium", "Chromium v1.x", "Chromium 156"] {
            assert_eq!(Identity::parse(output), None, "{output}");
        }
    }

    #[test]
    fn brands_match_what_chrome_158_reports() {
        // Measured on Google Chrome 158 headless, without an override:
        // sec-ch-ua: "Chromium";v="158", "Not.A/Brand";v="24", "Google Chrome";v="158"
        assert_eq!(
            brands(&brand_list(158, Some("Google Chrome"), "158", false)),
            ["Chromium/158", "Not.A/Brand/24", "Google Chrome/158"]
        );
        assert_eq!(
            brands(&brand_list(
                158,
                Some("Google Chrome"),
                "158.0.7339.80",
                true
            )),
            [
                "Chromium/158.0.7339.80",
                "Not.A/Brand/24.0.0.0",
                "Google Chrome/158.0.7339.80"
            ]
        );
    }

    #[test]
    fn chromium_reports_two_brands_in_seeded_order() {
        assert_eq!(
            brands(&brand_list(156, None, "156", false)),
            ["Not:A-Brand/8", "Chromium/156"]
        );
        assert_eq!(
            brands(&brand_list(157, None, "157", false)),
            ["Chromium/157", "Not-A.Brand/99"]
        );
    }

    #[test]
    fn grease_matches_published_chrome_versions() {
        // sec-ch-ua values Chrome 120 and 124 sent.
        assert!(
            brands(&brand_list(120, Some("Google Chrome"), "120", false))
                .contains(&"Not_A Brand/8".to_string())
        );
        assert!(
            brands(&brand_list(124, Some("Google Chrome"), "124", false))
                .contains(&"Not-A.Brand/99".to_string())
        );
    }

    #[test]
    fn override_carries_the_user_agent_and_metadata() {
        let identity = Identity::parse("Chromium 156.0.8078.79").unwrap();
        let params = identity.override_params(&linux());
        assert_eq!(params["userAgent"], identity.user_agent(&linux()));
        let metadata = &params["userAgentMetadata"];
        assert_eq!(metadata["platform"], "Linux");
        assert_eq!(metadata["platformVersion"], "");
        assert_eq!(metadata["architecture"], "arm");
        assert_eq!(metadata["bitness"], "64");
        assert_eq!(metadata["mobile"], false);
        assert_eq!(metadata["fullVersion"], "156.0.8078.79");
        assert_eq!(metadata["brands"].as_array().unwrap().len(), 2);
        assert_eq!(metadata["fullVersionList"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn platform_version_has_three_parts() {
        assert_eq!(three_part_version("26.1"), "26.1.0");
        assert_eq!(three_part_version("15.5.1"), "15.5.1");
        assert_eq!(three_part_version(""), "");
    }

    #[test]
    fn off_by_default() {
        let args = chrome_args(&LaunchOptions::default());
        assert!(!args.iter().any(|a| a.contains("AutomationControlled")));
        assert!(!args.iter().any(|a| a.starts_with("--screen-info")));
        assert!(args.iter().any(|a| a == "--window-size=1280,720"));
    }

    #[test]
    fn default_window_and_screen() {
        let args = chrome_args(&coherent(&[]));
        assert!(args
            .iter()
            .any(|a| a == "--disable-blink-features=AutomationControlled"));
        assert!(args.iter().any(|a| a == "--window-size=1920,1080"));
        assert!(args.iter().any(|a| a == "--screen-info={1920x1080}"));
    }

    #[test]
    fn screen_follows_the_last_explicit_window() {
        let args = chrome_args(&coherent(&[
            "--window-size=800,600",
            "--window-size=2560,1440",
        ]));
        assert!(!args.iter().any(|a| a == "--window-size=1920,1080"));
        assert!(args.iter().any(|a| a == "--screen-info={2560x1440}"));
    }

    #[test]
    fn maximized_window_gets_the_default_screen() {
        let args = chrome_args(&coherent(&["--start-maximized"]));
        assert!(args.iter().any(|a| a == "--screen-info={1920x1080}"));
    }

    #[test]
    fn explicit_screen_wins() {
        let args = chrome_args(&coherent(&["--screen-info={1024x768}"]));
        let position = |flag: &str| args.iter().position(|a| a == flag).unwrap();
        assert!(position("--screen-info={1920x1080}") < position("--screen-info={1024x768}"));
    }

    #[test]
    fn headed_keeps_its_real_screen() {
        let options = LaunchOptions {
            headless: false,
            ..coherent(&[])
        };
        let args = launch_args(&options, &[]);
        assert!(!args.iter().any(|a| a.starts_with("--screen-info")));
    }

    #[cfg(unix)]
    fn fake_chrome(script: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!("coherent-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn a_chrome_that_hangs_on_version_gives_no_user_agent() {
        let chrome = fake_chrome("exec sleep 60");
        let started = std::time::Instant::now();
        let mut options = coherent(&[]);
        assert_eq!(add_user_agent(&mut options, &chrome), None);
        assert!(options.args.is_empty());
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
        let _ = std::fs::remove_file(chrome);
    }

    #[cfg(unix)]
    #[test]
    fn user_agent_goes_first_only_when_coherent_and_headless() {
        let chrome = fake_chrome("echo Chromium 156.0.8078.79");
        let mut options = coherent(&[]);
        let params = add_user_agent(&mut options, &chrome).expect("client hints override");
        let flag = options.args[0].strip_prefix("--user-agent=").unwrap();
        assert!(flag.starts_with("Mozilla/5.0 ("), "{flag}");
        assert_eq!(params["userAgent"], flag);

        for mut other in [
            LaunchOptions::default(),
            LaunchOptions {
                headless: false,
                ..coherent(&[])
            },
        ] {
            let before = other.args.clone();
            assert_eq!(add_user_agent(&mut other, &chrome), None);
            assert_eq!(other.args, before);
        }
        let _ = std::fs::remove_file(chrome);
    }

    #[cfg(unix)]
    #[test]
    fn a_user_agent_the_user_set_wins_without_client_hints() {
        let chrome = fake_chrome("echo Chromium 156.0.8078.79");
        let mut options = coherent(&["--user-agent=mine"]);
        assert_eq!(add_user_agent(&mut options, &chrome), None);
        assert!(options.args[0].starts_with("--user-agent=Mozilla"));
        assert_eq!(options.args[1], "--user-agent=mine");

        let mut options = LaunchOptions {
            user_agent: Some("mine".to_string()),
            ..coherent(&[])
        };
        assert_eq!(add_user_agent(&mut options, &chrome), None);
        let _ = std::fs::remove_file(chrome);
    }
}
