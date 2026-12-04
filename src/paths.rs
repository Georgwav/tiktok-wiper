//! Where the app keeps its files.
//!
//! macOS:  ~/Library/Application Support/dev.tiktok-wiper.TikTok-Wiper/
//! Linux:  ~/.local/share/tiktok-wiper/
//! Windows: %APPDATA%\tiktok-wiper\TikTok Wiper\data\
//! Override with the environment variable TTW_DATA_DIR.

use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct Paths {
    pub data: PathBuf,
}

impl Paths {
    pub fn resolve() -> Self {
        let data = std::env::var_os("TTW_DATA_DIR")
            .map(PathBuf::from)
            .or_else(|| {
                directories::ProjectDirs::from("dev", "tiktok-wiper", "TikTok Wiper")
                    .map(|d| d.data_dir().to_path_buf())
            })
            .unwrap_or_else(|| PathBuf::from("tiktok-wiper-data"));
        Self { data }
    }
    /// One browser profile per browser, inside here.
    pub fn profiles(&self) -> PathBuf {
        self.data.join("tiktok-wiper-profile")
    }
    pub fn backups(&self) -> PathBuf {
        self.data.join("backups")
    }
    pub fn logs(&self) -> PathBuf {
        self.data.join("logs")
    }
    pub fn state(&self) -> PathBuf {
        self.data.join("state.json")
    }
}

/// Open a folder in the system file manager.
pub fn open_folder(p: &std::path::Path) {
    let _ = std::fs::create_dir_all(p);
    #[cfg(target_os = "macos")]
    let cmd = "open";
    #[cfg(windows)]
    let cmd = "explorer";
    #[cfg(all(unix, not(target_os = "macos")))]
    let cmd = "xdg-open";
    let _ = std::process::Command::new(cmd).arg(p).spawn();
}
