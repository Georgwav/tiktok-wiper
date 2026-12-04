//! Find installed Chromium-based browsers and launch one with a dedicated
//! profile and remote debugging turned on.
//!
//! Why a dedicated profile: Chrome 136+ refuses `--remote-debugging-port` on
//! your normal profile. A separate `--user-data-dir` also keeps this tool away
//! from your everyday browsing data. You log in to TikTok there once; the
//! session is kept for next time.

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
    /// Short id used for the profile folder, e.g. "brave".
    pub id: String,
    pub path: PathBuf,
}

struct Candidate {
    name: &'static str,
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
        name: "Google Chrome",
        id: "chrome",
        mac: &["Google Chrome.app/Contents/MacOS/Google Chrome"],
        linux: &["google-chrome-stable", "google-chrome"],
        windows: &[r"Google\Chrome\Application\chrome.exe"],
    },
    Candidate {
        name: "Brave",
        id: "brave",
        mac: &["Brave Browser.app/Contents/MacOS/Brave Browser"],
        linux: &["brave", "brave-browser", "brave-browser-stable"],
        windows: &[r"BraveSoftware\Brave-Browser\Application\brave.exe"],
    },
    Candidate {
        name: "Microsoft Edge",
        id: "edge",
        mac: &["Microsoft Edge.app/Contents/MacOS/Microsoft Edge"],
        linux: &["microsoft-edge-stable", "microsoft-edge"],
        windows: &[r"Microsoft\Edge\Application\msedge.exe"],
    },
    Candidate {
        name: "Chromium",
        id: "chromium",
        mac: &["Chromium.app/Contents/MacOS/Chromium"],
        linux: &["chromium", "chromium-browser"],
        windows: &[r"Chromium\Application\chrome.exe"],
    },
    Candidate {
        name: "Arc",
        id: "arc",
        mac: &["Arc.app/Contents/MacOS/Arc"],
        linux: &[],
        windows: &[],
    },
    Candidate {
        name: "Vivaldi",
        id: "vivaldi",
        mac: &["Vivaldi.app/Contents/MacOS/Vivaldi"],
        linux: &["vivaldi-stable", "vivaldi"],
        windows: &[r"Vivaldi\Application\vivaldi.exe"],
    },
];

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
    c.linux.iter().find_map(|exe| find_in_path(exe))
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

/// Launch the browser with its own profile and the debugging port.
/// The browser is NOT killed when the app exits, so your session survives.
pub fn launch(b: &BrowserInfo, profile_root: &Path, port: u16) -> Result<Child> {
    let profile = profile_root.join(&b.id);
    std::fs::create_dir_all(&profile).with_context(|| format!("creating {}", profile.display()))?;
    let child = Command::new(&b.path)
        .arg(format!("--remote-debugging-port={port}"))
        .arg("--remote-debugging-address=127.0.0.1")
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("https://www.tiktok.com/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("starting {}", b.path.display()))?;
    Ok(child)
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
