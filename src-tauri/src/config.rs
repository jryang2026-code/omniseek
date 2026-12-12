use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ScanMode {
    Standard,
    NtfsMft,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub watched_dirs: Vec<String>,
    pub scan_mode: ScanMode,
    pub ntfs_drives: Vec<String>,
    pub model_dir: String,
    pub mrl_dim: usize,
    pub idle_unload_secs: u64,
    pub enable_ocr_fallback: bool,
    pub max_pdf_visual_pages: usize,
    pub threads: usize,
    pub shortcut: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        let mut watched_dirs = Vec::new();
        for dir in [dirs::desktop_dir(), dirs::document_dir(), dirs::download_dir()]
            .into_iter()
            .flatten()
        {
            if dir.exists() {
                watched_dirs.push(dir.to_string_lossy().to_string());
            }
        }
        // Auto-detect WeChat desktop file folders if present
        if let Some(docs) = dirs::document_dir() {
            for candidate in ["WeChat Files", "xwechat_files"] {
                let p = docs.join(candidate);
                if p.exists() {
                    let s = p.to_string_lossy().to_string();
                    if !watched_dirs.contains(&s) {
                        watched_dirs.push(s);
                    }
                }
            }
        }

        let threads = std::thread::available_parallelism()
            .map(|n| (n.get() / 2).clamp(2, 6))
            .unwrap_or(4);

        Self {
            watched_dirs,
            scan_mode: ScanMode::Standard,
            ntfs_drives: vec!["C".to_string()],
            model_dir: discover_default_model_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default(),
            mrl_dim: 256,
            idle_unload_secs: 180,
            enable_ocr_fallback: true,
            max_pdf_visual_pages: 5,
            threads,
            shortcut: "Alt+Space".to_string(),
        }
    }
}

pub fn app_data_dir() -> PathBuf {
    let base = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join("OmniSeek")
}

pub fn discover_default_model_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(env_dir) = std::env::var("OMNISEEK_MODEL_DIR") {
        candidates.push(PathBuf::from(env_dir));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.join("models").join("WeMM-Embedding-Omni-0.9B-GGUF"));
            if let Some(p2) = parent.parent() {
                candidates.push(p2.join("models").join("WeMM-Embedding-Omni-0.9B-GGUF"));
                if let Some(p3) = p2.parent() {
                    candidates.push(p3.join("models").join("WeMM-Embedding-Omni-0.9B-GGUF"));
                }
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("models").join("WeMM-Embedding-Omni-0.9B-GGUF"));
        if let Some(parent) = cwd.parent() {
            candidates.push(parent.join("models").join("WeMM-Embedding-Omni-0.9B-GGUF"));
        }
    }
    candidates.push(
        app_data_dir()
            .join("models")
            .join("WeMM-Embedding-Omni-0.9B-GGUF"),
    );

    for c in candidates {
        if has_wemm_model_files(&c) {
            return Some(c);
        }
    }
    None
}

pub fn has_wemm_model_files(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let has_mmproj = dir.join("mmproj.gguf").is_file();
    let has_lang = ["language-Q6_K.gguf", "language-Q4_K_M.gguf", "language-Q8_0.gguf"]
        .iter()
        .any(|f| dir.join(f).is_file());
    has_mmproj && has_lang
}

pub fn resolve_language_gguf(dir: &Path) -> Option<PathBuf> {
    for name in ["language-Q6_K.gguf", "language-Q4_K_M.gguf", "language-Q8_0.gguf"] {
        let p = dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

pub fn discover_llama_server_exe(resource_dir: Option<&Path>) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(env_exe) = std::env::var("OMNISEEK_LLAMA_SERVER") {
        candidates.push(PathBuf::from(env_exe));
    }
    if let Some(rd) = resource_dir {
        candidates.push(rd.join("llama-server.exe"));
        candidates.push(rd.join("resources").join("llama-server.exe"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.join("llama-server.exe"));
            candidates.push(parent.join("resources").join("llama-server.exe"));
            if let Some(p2) = parent.parent() {
                candidates.push(p2.join("resources").join("llama-server.exe"));
                if let Some(p3) = p2.parent() {
                    candidates.push(p3.join("resources").join("llama-server.exe"));
                    candidates.push(p3.join("build").join("llama-server").join("bin").join("llama-server.exe"));
                }
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("src-tauri").join("resources").join("llama-server.exe"));
        candidates.push(cwd.join("resources").join("llama-server.exe"));
        candidates.push(cwd.join("build").join("llama-server").join("bin").join("llama-server.exe"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

impl AppConfig {
    pub fn load(config_path: &Path) -> Self {
        if let Ok(raw) = std::fs::read_to_string(config_path) {
            if let Ok(mut cfg) = serde_json::from_str::<AppConfig>(&raw) {
                if cfg.model_dir.is_empty() || !has_wemm_model_files(Path::new(&cfg.model_dir)) {
                    if let Some(found) = discover_default_model_dir() {
                        cfg.model_dir = found.to_string_lossy().to_string();
                    }
                }
                return cfg;
            }
        }
        Self::default()
    }

    pub fn save(&self, config_path: &Path) -> Result<()> {
        if let Some(parent) = config_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(config_path, json)?;
        Ok(())
    }
}
