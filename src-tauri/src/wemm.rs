use crate::config::{has_wemm_model_files, resolve_language_gguf};
use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ModelRuntimeState {
    Unloaded,
    Starting,
    Ready { port: u16, model_name: String, rss_mb: u64 },
    MissingModel { expected_dir: String },
    Error { message: String },
}

struct ServerProcess {
    child: Child,
    port: u16,
    media_marker: String,
    model_name: String,
    last_used: Instant,
}

#[derive(Clone)]
pub struct WemmClient {
    server_exe: PathBuf,
    model_dir: Arc<Mutex<PathBuf>>,
    mrl_dim: Arc<Mutex<usize>>,
    threads: Arc<Mutex<usize>>,
    idle_unload_secs: Arc<Mutex<u64>>,
    state: Arc<Mutex<Option<ServerProcess>>>,
    start_lock: Arc<tokio::sync::Mutex<()>>,
    http: reqwest::Client,
}

#[derive(Deserialize)]
struct PropsResponse {
    media_marker: Option<String>,
    default_generation_settings: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct EmbeddingItem {
    embedding: Vec<f32>,
}

#[derive(Deserialize)]
struct EmbeddingsResponse {
    data: Vec<EmbeddingItem>,
}

impl WemmClient {
    pub fn new(
        server_exe: PathBuf,
        model_dir: PathBuf,
        mrl_dim: usize,
        threads: usize,
        idle_unload_secs: u64,
    ) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()
            .expect("reqwest client");

        let client = Self {
            server_exe,
            model_dir: Arc::new(Mutex::new(model_dir)),
            mrl_dim: Arc::new(Mutex::new(mrl_dim)),
            threads: Arc::new(Mutex::new(threads)),
            idle_unload_secs: Arc::new(Mutex::new(idle_unload_secs)),
            state: Arc::new(Mutex::new(None)),
            start_lock: Arc::new(tokio::sync::Mutex::new(())),
            http,
        };

        // Background idle watchdog: unloads WeMM-Embedding-Omni-0.9B to free ultrabook RAM
        let watchdog = client.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(15));
                let timeout = *watchdog.idle_unload_secs.lock();
                if timeout == 0 {
                    continue;
                }
                let should_unload = {
                    let guard = watchdog.state.lock();
                    guard
                        .as_ref()
                        .map(|p| p.last_used.elapsed() >= Duration::from_secs(timeout))
                        .unwrap_or(false)
                };
                if should_unload {
                    tracing::info!("WeMM model idle for {}s, unloading to free RAM", timeout);
                    watchdog.unload();
                }
            }
        });

        client
    }

    pub fn update_settings(&self, model_dir: PathBuf, mrl_dim: usize, threads: usize, idle_secs: u64) {
        let changed = *self.model_dir.lock() != model_dir || *self.threads.lock() != threads;
        *self.model_dir.lock() = model_dir;
        *self.mrl_dim.lock() = mrl_dim;
        *self.threads.lock() = threads;
        *self.idle_unload_secs.lock() = idle_secs;
        if changed {
            self.unload();
        }
    }

    pub fn mrl_dim(&self) -> usize {
        *self.mrl_dim.lock()
    }

    pub fn runtime_state(&self) -> ModelRuntimeState {
        let dir = self.model_dir.lock().clone();
        if !has_wemm_model_files(&dir) {
            return ModelRuntimeState::MissingModel {
                expected_dir: dir.to_string_lossy().to_string(),
            };
        }
        let mut guard = self.state.lock();
        if let Some(proc) = guard.as_mut() {
            if let Ok(Some(_)) = proc.child.try_wait() {
                *guard = None;
                return ModelRuntimeState::Unloaded;
            }
            let rss_mb = get_process_rss_mb(proc.child.id());
            return ModelRuntimeState::Ready {
                port: proc.port,
                model_name: proc.model_name.clone(),
                rss_mb,
            };
        }
        ModelRuntimeState::Unloaded
    }

    pub fn unload(&self) {
        let mut guard = self.state.lock();
        if let Some(mut proc) = guard.take() {
            let _ = proc.child.kill();
            let _ = proc.child.wait();
        }
    }

    pub async fn ensure_started(&self) -> Result<(u16, String)> {
        {
            let mut guard = self.state.lock();
            if let Some(proc) = guard.as_mut() {
                if proc.child.try_wait().ok().flatten().is_none() {
                    proc.last_used = Instant::now();
                    return Ok((proc.port, proc.media_marker.clone()));
                } else {
                    *guard = None;
                }
            }
        }

        let _lock = self.start_lock.lock().await;
        // Double-check after acquiring lock
        {
            let mut guard = self.state.lock();
            if let Some(proc) = guard.as_mut() {
                if proc.child.try_wait().ok().flatten().is_none() {
                    proc.last_used = Instant::now();
                    return Ok((proc.port, proc.media_marker.clone()));
                }
            }
        }

        let model_dir = self.model_dir.lock().clone();
        if !self.server_exe.is_file() {
            return Err(anyhow!(
                "找不到本地推理引擎 llama-server.exe: {}",
                self.server_exe.display()
            ));
        }
        let lang_gguf = resolve_language_gguf(&model_dir).ok_or_else(|| {
            anyhow!(
                "未找到 WeMM-Embedding-Omni-0.9B 权重目录: {}",
                model_dir.display()
            )
        })?;
        let mmproj_gguf = model_dir.join("mmproj.gguf");
        if !mmproj_gguf.is_file() {
            return Err(anyhow!("缺少视觉投影文件 mmproj.gguf: {}", mmproj_gguf.display()));
        }

        let port = pick_free_port()?;
        let threads = *self.threads.lock();
        let model_name = lang_gguf
            .file_name()
            .map(|n| format!("WeMM-Omni-0.9B ({})", n.to_string_lossy()))
            .unwrap_or_else(|| "WeMM-Omni-0.9B".to_string());

        let mut cmd = Command::new(&self.server_exe);
        cmd.args([
            "--model",
            &lang_gguf.to_string_lossy(),
            "--mmproj",
            &mmproj_gguf.to_string_lossy(),
            "--embedding",
            "--pooling",
            "last",
            "--embd-normalize",
            "-1",
            "--ctx-size",
            "4096",
            "--image-min-tokens",
            "64",
            "--image-max-tokens",
            "1024",
            "--threads",
            &threads.to_string(),
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = cmd
            .spawn()
            .with_context(|| format!("启动 llama-server 失败: {}", self.server_exe.display()))?;

        // Wait for /health
        let health_url = format!("http://127.0.0.1:{}/health", port);
        let mut ready = false;
        for _ in 0..160 {
            if let Ok(Some(status)) = child.try_wait() {
                return Err(anyhow!("llama-server 提前退出: {}", status));
            }
            if let Ok(resp) = self.http.get(&health_url).send().await {
                if resp.status().is_success() {
                    ready = true;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        if !ready {
            let _ = child.kill();
            return Err(anyhow!("等待 WeMM-Embedding-Omni-0.9B 启动超时"));
        }

        let props_url = format!("http://127.0.0.1:{}/props", port);
        let props: PropsResponse = self
            .http
            .get(&props_url)
            .send()
            .await?
            .json()
            .await
            .context("读取 /props 失败")?;

        let media_marker = props
            .media_marker
            .or_else(|| {
                props
                    .default_generation_settings
                    .as_ref()
                    .and_then(|v| v.get("media_marker"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            })
            .unwrap_or_else(|| "<__media__>".to_string());

        let proc = ServerProcess {
            child,
            port,
            media_marker: media_marker.clone(),
            model_name,
            last_used: Instant::now(),
        };
        *self.state.lock() = Some(proc);
        Ok((port, media_marker))
    }

    pub async fn embed_text(&self, text: &str) -> Result<Vec<f32>> {
        let (port, _) = self.ensure_started().await?;
        let trimmed: String = text.chars().take(1500).collect();
        let prompt = format!("<|im_start|>user\n{}<|im_end|>", trimmed);

        let payload = serde_json::json!({
            "input": prompt,
            "embd_normalize": -1
        });
        self.request_embedding(port, payload).await
    }

    pub async fn embed_image_png(&self, png_bytes: &[u8], caption: Option<&str>) -> Result<Vec<f32>> {
        let (port, marker) = self.ensure_started().await?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(png_bytes);
        let prompt_string = match caption {
            Some(c) if !c.trim().is_empty() => {
                let short: String = c.trim().chars().take(200).collect();
                format!("<|im_start|>user\n{}\n{}<|im_end|>", marker, short)
            }
            _ => format!("<|im_start|>user\n{}<|im_end|>", marker),
        };

        let payload = serde_json::json!({
            "input": {
                "prompt_string": prompt_string,
                "multimodal_data": [b64]
            },
            "embd_normalize": -1
        });
        self.request_embedding(port, payload).await
    }

    async fn request_embedding(&self, port: u16, payload: serde_json::Value) -> Result<Vec<f32>> {
        let url = format!("http://127.0.0.1:{}/v1/embeddings", port);
        let resp = self
            .http
            .post(&url)
            .json(&payload)
            .send()
            .await
            .context("调用本地 /v1/embeddings 失败")?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!("WeMM 推理返回错误 {}: {}", status, body));
        }

        let parsed: EmbeddingsResponse = resp.json().await.context("解析向量响应失败")?;
        let raw = parsed
            .data
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("返回向量为空"))?
            .embedding;

        if let Some(proc) = self.state.lock().as_mut() {
            proc.last_used = Instant::now();
        }

        let dim = (*self.mrl_dim.lock()).min(raw.len());
        Ok(mrl_normalize(&raw[..dim]))
    }

    pub fn model_dir_path(&self) -> PathBuf {
        self.model_dir.lock().clone()
    }

    pub fn is_model_ready_on_disk(&self) -> bool {
        let dir = self.model_dir.lock().clone();
        has_wemm_model_files(&dir) && Path::new(&self.server_exe).is_file()
    }
}

impl Drop for WemmClient {
    fn drop(&mut self) {
        if Arc::strong_count(&self.state) <= 1 {
            self.unload();
        }
    }
}

pub fn mrl_normalize(slice: &[f32]) -> Vec<f32> {
    let norm_sq: f64 = slice.iter().map(|&x| (x as f64) * (x as f64)).sum();
    let norm = norm_sq.sqrt();
    if norm <= 1e-12 || !norm.is_finite() {
        return vec![0.0; slice.len()];
    }
    slice.iter().map(|&x| (x as f64 / norm) as f32).collect()
}

fn pick_free_port() -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

#[cfg(windows)]
fn get_process_rss_mb(pid: u32) -> u64 {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
    };

    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid)
        else {
            return 0;
        };
        let mut pmc = PROCESS_MEMORY_COUNTERS::default();
        let ok = GetProcessMemoryInfo(
            handle,
            &mut pmc,
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if ok {
            (pmc.WorkingSetSize / (1024 * 1024)) as u64
        } else {
            0
        }
    }
}

#[cfg(not(windows))]
fn get_process_rss_mb(_pid: u32) -> u64 {
    0
}
