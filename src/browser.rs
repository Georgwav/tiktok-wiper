//! Find installed browsers and launch one with a dedicated profile and remote
//! control turned on.
//!
//! - Zen / Firefox: `--remote-debugging-port` + `--profile` → WebDriver BiDi.
//! - Chrome, Brave, Edge, Chromium, Arc, Vivaldi: `--remote-debugging-port` +
//!   `--user-data-dir` → Chrome DevTools Protocol.
//!
//! Why a dedicated profile: Chrome 136+ refuses remote debugging on your normal
//! profile, and a separate profile keeps this tool away from your everyday
//! browsing. You log in to TikTok there once; the session is kept for next time.

use anyhow::{Context, Result, bail};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserInfo {
    /// Display name, e.g. "Brave".
    pub name: String,
    pub engine: Engine,
    /// Short id used for the profile folder, e.g. "brave".
    pub id: String,
    pub path: PathBuf,
}

/// How the app talks to the browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    /// Chrome DevTools Protocol.
    Chromium,
    /// WebDriver BiDi (Zen, Firefox).
    Firefox,
}

struct Candidate {
    name: &'static str,
    engine: Engine,
    id: &'static str,
    #[allow(dead_code)]
    mac: &'static [&'static str],
    #[allow(dead_code)]
    linux: &'static [&'static str],
    #[allow(dead_code)]
    windows: &'static [&'static str],
}

const CANDIDATES: &[Candidate] = &[
    Candidate {
        name: "Zen",
        engine: Engine::Firefox,
        id: "zen",
        mac: &[
            "Zen.app/Contents/MacOS/zen",
            "Zen Browser.app/Contents/MacOS/zen",
        ],
        linux: &[
            "zen",
            "zen-browser",
            "/opt/zen-browser-bin/zen",
            "/opt/zen-browser/zen",
            "/opt/zen/zen",
        ],
        windows: &[r"Zen Browser\zen.exe", r"Zen\zen.exe"],
    },
    Candidate {
        name: "Firefox",
        engine: Engine::Firefox,
        id: "firefox",
        mac: &["Firefox.app/Contents/MacOS/firefox"],
        linux: &["firefox", "firefox-developer-edition"],
        windows: &[r"Mozilla Firefox\firefox.exe"],
    },
    Candidate {
        name: "Google Chrome",
        engine: Engine::Chromium,
        id: "chrome",
        mac: &["Google Chrome.app/Contents/MacOS/Google Chrome"],
        linux: &["google-chrome-stable", "google-chrome"],
        windows: &[r"Google\Chrome\Application\chrome.exe"],
    },
    Candidate {
        name: "Brave",
        engine: Engine::Chromium,
        id: "brave",
        mac: &["Brave Browser.app/Contents/MacOS/Brave Browser"],
        linux: &["brave", "brave-browser", "brave-browser-stable"],
        windows: &[r"BraveSoftware\Brave-Browser\Application\brave.exe"],
    },
    Candidate {
        name: "Microsoft Edge",
        engine: Engine::Chromium,
        id: "edge",
        mac: &["Microsoft Edge.app/Contents/MacOS/Microsoft Edge"],
        linux: &["microsoft-edge-stable", "microsoft-edge"],
        windows: &[r"Microsoft\Edge\Application\msedge.exe"],
    },
    Candidate {
        name: "Chromium",
        engine: Engine::Chromium,
        id: "chromium",
        mac: &["Chromium.app/Contents/MacOS/Chromium"],
        linux: &["chromium", "chromium-browser"],
        windows: &[r"Chromium\Application\chrome.exe"],
    },
    Candidate {
        name: "Arc",
        engine: Engine::Chromium,
        id: "arc",
        mac: &["Arc.app/Contents/MacOS/Arc"],
        linux: &[],
        windows: &[],
    },
    Candidate {
        name: "Vivaldi",
        engine: Engine::Chromium,
        id: "vivaldi",
        mac: &["Vivaldi.app/Contents/MacOS/Vivaldi"],
        linux: &["vivaldi-stable", "vivaldi"],
        windows: &[r"Vivaldi\Application\vivaldi.exe"],
    },
];

// macOS finds browsers in /Applications and never searches PATH.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn find_in_path(exe: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|d| d.join(exe))
        .find(|p| p.is_file())
}

/// All supported browsers found on this computer.
pub fn detect() -> Vec<BrowserInfo> {
    let mut out = Vec::new();
    for c in CANDIDATES {
        if let Some(path) = locate(c) {
            out.push(BrowserInfo {
                name: c.name.to_string(),
                engine: c.engine,
                id: c.id.to_string(),
                path,
            });
        }
    }
    out
}

#[cfg(target_os = "macos")]
fn locate(c: &Candidate) -> Option<PathBuf> {
    let mut roots = vec![PathBuf::from("/Applications")];
    if let Some(home) = std::env::var_os("HOME") {
        roots.push(PathBuf::from(home).join("Applications"));
    }
    roots
        .iter()
        .flat_map(|r| c.mac.iter().map(move |rel| r.join(rel)))
        .find(|p| p.is_file())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn locate(c: &Candidate) -> Option<PathBuf> {
    c.linux.iter().find_map(|exe| {
        if exe.starts_with('/') {
            Some(PathBuf::from(exe)).filter(|p| p.is_file())
        } else {
            find_in_path(exe)
        }
    })
}

#[cfg(windows)]
fn locate(c: &Candidate) -> Option<PathBuf> {
    let roots: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
        .iter()
        .filter_map(|v| std::env::var_os(v).map(PathBuf::from))
        .collect();
    roots
        .iter()
        .flat_map(|r| c.windows.iter().map(move |rel| r.join(rel)))
        .find(|p| p.is_file())
        .or_else(|| find_in_path(&format!("{}.exe", c.id)))
}

/// Is something listening on the debugging port already?
pub fn port_open(port: u16) -> bool {
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
}

/// Extra launch settings, only used by the test harness.
#[derive(Debug, Clone, Default)]
pub struct LaunchOptions {
    pub extra_args: Vec<String>,
    /// Firefox/Zen preferences written to the profile's `user.js`.
    pub extra_prefs: Vec<(String, String)>,
    pub start_url: Option<String>,
}

/// Preferences for the dedicated Zen/Firefox profile: no first-run or
/// default-browser nags. (`user.js` is re-applied at every start.)
const FIREFOX_PREFS: &[(&str, &str)] = &[
    ("browser.shell.checkDefaultBrowser", "false"),
    ("browser.aboutwelcome.enabled", "false"),
    ("datareporting.policy.dataSubmissionEnabled", "false"),
    ("browser.startup.homepage_override.mstone", "\"ignore\""),
    ("startup.homepage_welcome_url", "\"\""),
    ("browser.tabs.warnOnClose", "false"),
];

/// Quit the browser that runs with the app's own profile (and only that one:
/// it is found by its profile folder, so your everyday browser is untouched).
pub fn quit_app_browser(b: &BrowserInfo, profile_root: &Path) {
    let profile = profile_root.join(&b.id);
    #[cfg(unix)]
    {
        let pattern = regex::escape(&profile.to_string_lossy());
        let _ = Command::new("pkill")
            .arg("-f")
            .arg(pattern)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    let _ = profile;
}

/// Launch the browser with its own profile and the debugging port.
/// The browser is NOT killed when the app exits, so your session survives.
pub fn launch(b: &BrowserInfo, profile_root: &Path, port: u16) -> Result<Child> {
    launch_with(b, profile_root, port, &LaunchOptions::default())
}

pub fn launch_with(
    b: &BrowserInfo,
    profile_root: &Path,
    port: u16,
    opts: &LaunchOptions,
) -> Result<Child> {
    let profile = profile_root.join(&b.id);
    std::fs::create_dir_all(&profile).with_context(|| format!("creating {}", profile.display()))?;
    let url = opts
        .start_url
        .clone()
        .unwrap_or_else(|| "https://www.tiktok.com/".into());
    let mut cmd = Command::new(&b.path);
    match b.engine {
        Engine::Chromium => {
            cmd.arg(format!("--remote-debugging-port={port}"))
                .arg("--remote-debugging-address=127.0.0.1")
                .arg(format!("--user-data-dir={}", profile.display()))
                .arg("--no-first-run")
                .arg("--no-default-browser-check");
        }
        Engine::Firefox => {
            let mut js = String::from("// Written by TikTok Wiper for its own profile.\n");
            for (k, v) in FIREFOX_PREFS {
                js.push_str(&format!("user_pref(\"{k}\", {v});\n"));
            }
            for (k, v) in &opts.extra_prefs {
                js.push_str(&format!("user_pref(\"{k}\", {v});\n"));
            }
            std::fs::write(profile.join("user.js"), js)?;
            // --new-instance: never hand over to your everyday Zen window.
            cmd.arg("--remote-debugging-port")
                .arg(port.to_string())
                .arg("--profile")
                .arg(&profile)
                .arg("--new-instance");
        }
    }
    cmd.args(&opts.extra_args)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.spawn()
        .with_context(|| format!("starting {}", b.path.display()))
}

/// Wait until something listens on the port (Zen/Firefox).
pub fn wait_for_port(port: u16, timeout: Duration) -> Result<()> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if port_open(port) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    bail!(
        "the browser did not open its remote-control port {port}. If it was already open \
         with this profile, close all its windows and press Launch again."
    )
}

/// Minimal HTTP GET to 127.0.0.1 (avoids any system proxy settings).
fn local_get(port: u16, path: &str) -> Result<String> {
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2))?;
    s.set_read_timeout(Some(Duration::from_secs(3)))?;
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )?;
    // Chrome's DevTools server may keep the connection open, so read until
    // Content-Length bytes of body have arrived instead of waiting for EOF.
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e)
                if !buf.is_empty()
                    && matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
            {
                break;
            }
            Err(e) => return Err(e.into()),
        };
        buf.extend_from_slice(&chunk[..n]);
        if let Some(body) = complete_body(&buf) {
            return Ok(body);
        }
    }
    let text = String::from_utf8_lossy(&buf);
    Ok(text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or_default())
}

/// If `raw` holds a full HTTP response (headers + Content-Length body), return the body.
fn complete_body(raw: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(raw).ok()?;
    let (head, body) = text.split_once("\r\n\r\n")?;
    let len: usize = head.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim()
            .eq_ignore_ascii_case("content-length")
            .then(|| v.trim().parse().ok())?
    })?;
    (body.len() >= len).then(|| body[..len].to_string())
}

/// Wait until the browser's debugging endpoint answers; return its websocket URL.
pub fn wait_for_ws_url(port: u16, timeout: Duration) -> Result<String> {
    let start = Instant::now();
    let mut last_err = None;
    while start.elapsed() < timeout {
        match local_get(port, "/json/version") {
            Ok(body) => {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&body)
                    && let Some(ws) = v.get("webSocketDebuggerUrl").and_then(|w| w.as_str())
                {
                    return Ok(ws.to_string());
                }
                last_err = Some(anyhow::anyhow!(
                    "unexpected answer from debug port: {body:.200}"
                ));
            }
            Err(e) => last_err = Some(e),
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    match last_err {
        Some(e) => bail!(
            "the browser did not open its debugging port {port} ({e}). If the browser was already open \
             with this profile, close all its windows and press Launch again."
        ),
        None => bail!("timed out waiting for the browser"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_have_unique_ids() {
        let mut ids: Vec<_> = CANDIDATES.iter().map(|c| c.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), CANDIDATES.len());
    }

    #[test]
    fn http_body_complete_detection() {
        assert_eq!(
            complete_body(b"HTTP/1.1 200 OK\r\nContent-Length:5\r\n\r\nhello"),
            Some("hello".into())
        );
        assert_eq!(
            complete_body(b"HTTP/1.1 200 OK\r\ncontent-length: 5\r\n\r\nhel"),
            None
        );
        assert_eq!(complete_body(b"HTTP/1.1 200 OK\r\nContent-Len"), None);
    }

    #[test]
    fn detect_does_not_panic() {
        let _ = detect();
    }
}
