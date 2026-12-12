use crate::config::{app_data_dir, AppConfig, ScanMode};
use crate::mft::{
    enumerate_ntfs_mft, enumerate_standard_dirs, file_entry_from_path, is_elevated, FileEntry,
};
use crate::parser::{
    chunk_text, classify_extension, is_indexable_content_ext, load_and_resize_image_to_png,
    parse_file, render_pdf_first_page_png,
};
use crate::text_index::{extract_best_snippet, HybridTextIndex};
use crate::vector_index::{FileRecord, VectorStore};
use crate::wemm::{ModelRuntimeState, WemmClient};
use anyhow::Result;
use base64::Engine as _;
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResultItem {
    pub path: String,
    pub filename: String,
    pub parent_dir: String,
    pub ext: String,
    pub file_type: String,
    pub size: u64,
    pub mtime: i64,
    pub score: f32,
    pub sources: Vec<String>, // e.g. ["filename", "fulltext", "semantic_visual"]
    pub snippet: String,
    pub semantic_score: Option<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResponse {
    pub query: String,
    pub stage: String, // "fast" | "hybrid"
    pub elapsed_ms: f64,
    pub semantic_ms: Option<f64>,
    pub items: Vec<SearchResultItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct IndexProgress {
    pub running: bool,
    pub phase: String,
    pub total_files: usize,
    pub processed_files: usize,
    pub current_file: String,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineStatus {
    pub l0_file_count: usize,
    pub indexed_doc_count: usize,
    pub vector_chunk_count: usize,
    pub scan_mode: ScanMode,
    pub is_elevated: bool,
    pub model_state: ModelRuntimeState,
    pub progress: IndexProgress,
    pub watched_dirs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FilePreview {
    pub path: String,
    pub filename: String,
    pub file_type: String,
    pub size: u64,
    pub mtime: i64,
    pub text_preview: String,
    pub image_data_url: Option<String>,
}

pub struct SearchEngine {
    pub data_dir: PathBuf,
    pub config_path: PathBuf,
    pub config: Mutex<AppConfig>,
    pub text_index: Arc<HybridTextIndex>,
    pub vector_store: Arc<VectorStore>,
    pub wemm: WemmClient,
    pub progress: Arc<Mutex<IndexProgress>>,
    indexing_flag: Arc<AtomicBool>,
    watcher: Mutex<Option<RecommendedWatcher>>,
}

impl SearchEngine {
    pub fn open(
        data_dir: PathBuf,
        config: AppConfig,
        server_exe: PathBuf,
    ) -> Result<Arc<Self>> {
        std::fs::create_dir_all(&data_dir)?;
        let config_path = data_dir.join("config.json");
        let text_index = Arc::new(HybridTextIndex::open(&data_dir.join("tantivy"))?);
        let vector_store = Arc::new(VectorStore::open(
            &data_dir.join("index.sqlite"),
            config.mrl_dim,
        )?);
        let wemm = WemmClient::new(
            server_exe,
            PathBuf::from(&config.model_dir),
            config.mrl_dim,
            config.threads,
            config.idle_unload_secs,
        );

        let engine = Arc::new(Self {
            data_dir,
            config_path,
            config: Mutex::new(config),
            text_index,
            vector_store,
            wemm,
            progress: Arc::new(Mutex::new(IndexProgress::default())),
            indexing_flag: Arc::new(AtomicBool::new(false)),
            watcher: Mutex::new(None),
        });
        Ok(engine)
    }

    pub fn open_default(server_exe: PathBuf) -> Result<Arc<Self>> {
        let data_dir = app_data_dir();
        let config_path = data_dir.join("config.json");
        let config = AppConfig::load(&config_path);
        let _ = config.save(&config_path);
        Self::open(data_dir, config, server_exe)
    }

    pub fn status(&self) -> EngineStatus {
        let cfg = self.config.lock().clone();
        let (doc_count, vec_count) = self.vector_store.stats();
        EngineStatus {
            l0_file_count: self.text_index.l0_count(),
            indexed_doc_count: doc_count,
            vector_chunk_count: vec_count,
            scan_mode: cfg.scan_mode,
            is_elevated: is_elevated(),
            model_state: self.wemm.runtime_state(),
            progress: self.progress.lock().clone(),
            watched_dirs: cfg.watched_dirs,
        }
    }

    pub fn get_config(&self) -> AppConfig {
        self.config.lock().clone()
    }

    pub fn update_config(&self, new_cfg: AppConfig) -> Result<AppConfig> {
        self.wemm.update_settings(
            PathBuf::from(&new_cfg.model_dir),
            new_cfg.mrl_dim,
            new_cfg.threads,
            new_cfg.idle_unload_secs,
        );
        new_cfg.save(&self.config_path)?;
        *self.config.lock() = new_cfg.clone();
        Ok(new_cfg)
    }

    /// Stage 1: Instant search (< 5ms) combining L0 (Everything filename) + L1 (Tantivy BM25 exact text/OCR)
    pub fn search_fast(
        &self,
        query: &str,
        type_filter: Option<&str>,
        limit: usize,
    ) -> SearchResponse {
        let t0 = Instant::now();
        let l0_hits = self.text_index.search_l0(query, type_filter, limit * 2);
        let l1_hits = self.text_index.search_l1(query, type_filter, limit * 2);

        let items = self.fuse_results(query, l0_hits, l1_hits, Vec::new(), limit);
        SearchResponse {
            query: query.to_string(),
            stage: "fast".to_string(),
            elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
            semantic_ms: None,
            items,
        }
    }

    /// Stage 2: Full Hybrid Search combining L0 + L1 + L2 (WeMM-Embedding-Omni-0.9B visual/text semantics) via RRF
    pub async fn search_hybrid(
        &self,
        query: &str,
        type_filter: Option<&str>,
        limit: usize,
    ) -> Result<SearchResponse> {
        let t0 = Instant::now();
        let l0_hits = self.text_index.search_l0(query, type_filter, limit * 2);
        let l1_hits = self.text_index.search_l1(query, type_filter, limit * 2);

        let clean_semantic_q: String = query
            .split_whitespace()
            .filter(|p| !p.to_lowercase().starts_with("ext:"))
            .collect::<Vec<_>>()
            .join(" ");

        let mut semantic_ms = None;
        let l2_hits = if !clean_semantic_q.is_empty() && self.wemm.is_model_ready_on_disk() {
            let ts = Instant::now();
            match self.wemm.embed_text(&clean_semantic_q).await {
                Ok(qvec) => {
                    semantic_ms = Some(ts.elapsed().as_secs_f64() * 1000.0);
                    self.vector_store.search(&qvec, type_filter, limit * 2)
                }
                Err(e) => {
                    tracing::warn!("WeMM semantic query failed: {}", e);
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };

        let items = self.fuse_results(query, l0_hits, l1_hits, l2_hits, limit);
        Ok(SearchResponse {
            query: query.to_string(),
            stage: "hybrid".to_string(),
            elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
            semantic_ms,
            items,
        })
    }

    fn fuse_results(
        &self,
        query: &str,
        l0_hits: Vec<(FileEntry, f32)>,
        l1_hits: Vec<crate::text_index::TextHit>,
        l2_hits: Vec<crate::vector_index::VectorHit>,
        limit: usize,
    ) -> Vec<SearchResultItem> {
        const RRF_K: f32 = 30.0;
        struct Acc {
            entry: FileEntry,
            rrf: f32,
            sources: Vec<String>,
            snippet: String,
            semantic_score: Option<f32>,
        }

        let mut map: HashMap<String, Acc> = HashMap::new();

        let make_entry = |path: &str| -> FileEntry {
            if let Some(meta) = self.text_index.get_l0_meta(path) {
                return meta;
            }
            if let Some(meta) = file_entry_from_path(Path::new(path)) {
                return meta;
            }
            let p = Path::new(path);
            FileEntry {
                path: path.to_string(),
                filename: p
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.to_string()),
                ext: p
                    .extension()
                    .map(|e| e.to_string_lossy().to_lowercase())
                    .unwrap_or_default(),
                size: 0,
                mtime: 0,
                is_dir: false,
            }
        };

        // L0: Filename hits (exact filename matches get strong priority just like Everything)
        for (rank, (entry, raw_score)) in l0_hits.into_iter().enumerate() {
            let exact_boost = if raw_score >= 6.0 { 1.8 } else { 1.15 };
            let contrib = exact_boost / (RRF_K + (rank as f32) + 1.0);
            let snippet = self
                .vector_store
                .get_preview_text(&entry.path)
                .map(|t| extract_best_snippet(&t, query, 120))
                .unwrap_or_default();
            map.insert(
                entry.path.clone(),
                Acc {
                    entry,
                    rrf: contrib,
                    sources: vec!["filename".to_string()],
                    snippet,
                    semantic_score: None,
                },
            );
        }

        // L1: Full-text BM25 hits (exact document/OCR content like AnyTXT)
        for (rank, hit) in l1_hits.into_iter().enumerate() {
            let weight = if hit.exact_match { 2.4 } else { 1.35 };
            let contrib = weight / (RRF_K + (rank as f32) + 1.0);
            let acc = map.entry(hit.path.clone()).or_insert_with(|| Acc {
                entry: make_entry(&hit.path),
                rrf: 0.0,
                sources: Vec::new(),
                snippet: String::new(),
                semantic_score: None,
            });
            acc.rrf += contrib;
            if !acc.sources.contains(&"fulltext".to_string()) {
                acc.sources.push("fulltext".to_string());
            }
            if !hit.snippet.is_empty() {
                acc.snippet = hit.snippet;
            }
        }

        // L2: WeMM-Embedding-Omni-0.9B semantic & visual document hits
        for (rank, hit) in l2_hits.into_iter().enumerate() {
            // Boost high-confidence semantic/visual matches so natural-language queries surface right at the top
            let conf_boost = if hit.score >= 0.40 {
                1.65
            } else if hit.score >= 0.28 {
                1.35
            } else {
                0.95
            };
            let contrib = conf_boost / (RRF_K + (rank as f32) + 1.0);
            let tag = match hit.modality.as_str() {
                "image" => "semantic_image",
                "visual_doc" => "semantic_visual",
                _ => "semantic_text",
            };
            let acc = map.entry(hit.path.clone()).or_insert_with(|| Acc {
                entry: make_entry(&hit.path),
                rrf: 0.0,
                sources: Vec::new(),
                snippet: String::new(),
                semantic_score: None,
            });
            acc.rrf += contrib;
            if !acc.sources.contains(&tag.to_string()) {
                acc.sources.push(tag.to_string());
            }
            acc.semantic_score = Some(hit.score);
            if acc.snippet.is_empty() && !hit.snippet.is_empty() {
                acc.snippet = hit.snippet;
            }
        }

        let mut list: Vec<SearchResultItem> = map
            .into_values()
            .map(|acc| {
                let p = Path::new(&acc.entry.path);
                let parent_dir = p
                    .parent()
                    .map(|d| d.to_string_lossy().to_string())
                    .unwrap_or_default();
                let file_type = classify_extension(&acc.entry.ext).to_string();
                SearchResultItem {
                    path: acc.entry.path,
                    filename: acc.entry.filename,
                    parent_dir,
                    ext: acc.entry.ext,
                    file_type,
                    size: acc.entry.size,
                    mtime: acc.entry.mtime,
                    score: acc.rrf,
                    sources: acc.sources,
                    snippet: acc.snippet,
                    semantic_score: acc.semantic_score,
                }
            })
            .collect();

        list.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
        list.truncate(limit);
        list
    }

    /// Runs a full L0 + incremental L1/L2 indexing pass (safe to run in background).
    pub async fn run_index_pass(self: &Arc<Self>, force_reindex: bool) -> Result<usize> {
        if self
            .indexing_flag
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Ok(0);
        }

        let result = self.run_index_pass_inner(force_reindex).await;
        self.indexing_flag.store(false, Ordering::SeqCst);
        {
            let mut p = self.progress.lock();
            p.running = false;
            if let Err(ref e) = result {
                p.last_error = Some(e.to_string());
            }
        }
        result
    }

    async fn run_index_pass_inner(self: &Arc<Self>, force_reindex: bool) -> Result<usize> {
        let cfg = self.config.lock().clone();
        {
            let mut p = self.progress.lock();
            p.running = true;
            p.phase = "scanning".to_string();
            p.processed_files = 0;
            p.total_files = 0;
            p.last_error = None;
        }

        // 1. L0 File Discovery (NTFS MFT if enabled & elevated, plus standard watched dirs)
        let watched_paths: Vec<PathBuf> = cfg.watched_dirs.iter().map(PathBuf::from).collect();
        let watched_entries = tokio::task::spawn_blocking({
            let dirs = watched_paths.clone();
            move || enumerate_standard_dirs(&dirs)
        })
        .await?;

        let mut all_l0 = Vec::new();
        if cfg.scan_mode == ScanMode::NtfsMft && is_elevated() {
            let drives = cfg.ntfs_drives.clone();
            let mft_entries = tokio::task::spawn_blocking(move || {
                let mut combined = Vec::new();
                for d in drives {
                    if let Some(ch) = d.chars().next() {
                        if let Ok(mut list) = enumerate_ntfs_mft(ch, 500_000) {
                            combined.append(&mut list);
                        }
                    }
                }
                combined
            })
            .await?;
            all_l0.extend(mft_entries);
        }

        if all_l0.is_empty() {
            all_l0 = watched_entries.clone();
        } else {
            // Merge watched entries so size/mtime are fresh for working dirs
            let mut existing: HashMap<String, usize> = HashMap::with_capacity(all_l0.len());
            for (i, e) in all_l0.iter().enumerate() {
                existing.insert(e.path.clone(), i);
            }
            for e in &watched_entries {
                if let Some(&idx) = existing.get(&e.path) {
                    all_l0[idx] = e.clone();
                } else {
                    all_l0.push(e.clone());
                }
            }
        }
        self.text_index.replace_l0_files(all_l0);

        // 2. Filter high-value office/PDF/image files inside watched dirs, newest first!
        let mut content_targets: Vec<FileEntry> = watched_entries
            .into_iter()
            .filter(|e| !e.is_dir && is_indexable_content_ext(&e.ext) && e.size <= 50 * 1024 * 1024)
            .collect();
        content_targets.sort_by(|a, b| b.mtime.cmp(&a.mtime));

        {
            let mut p = self.progress.lock();
            p.phase = "indexing".to_string();
            p.total_files = content_targets.len();
        }

        let mut indexed_now = 0usize;
        for entry in content_targets {
            {
                let mut p = self.progress.lock();
                p.processed_files += 1;
                p.current_file = entry.filename.clone();
            }

            if !force_reindex
                && self
                    .vector_store
                    .is_file_up_to_date(&entry.path, entry.mtime, entry.size)
            {
                continue;
            }

            if let Err(e) = self.index_single_file(&entry, &cfg).await {
                tracing::warn!("Failed to index {}: {}", entry.path, e);
            } else {
                indexed_now += 1;
            }
        }

        self.text_index.commit_l1()?;
        {
            let mut p = self.progress.lock();
            p.phase = "idle".to_string();
            p.current_file.clear();
        }
        Ok(indexed_now)
    }

    pub async fn index_single_file(&self, entry: &FileEntry, cfg: &AppConfig) -> Result<()> {
        let path = PathBuf::from(&entry.path);
        let enable_ocr = cfg.enable_ocr_fallback;
        let max_pdf_pages = cfg.max_pdf_visual_pages;

        let parsed = tokio::task::spawn_blocking(move || {
            parse_file(&path, enable_ocr, max_pdf_pages)
        })
        .await??;

        let mut full_text = String::new();
        if !parsed.text.is_empty() {
            full_text.push_str(&parsed.text);
        }
        if !parsed.ocr_text.is_empty() {
            if !full_text.is_empty() {
                full_text.push('\n');
            }
            full_text.push_str(&parsed.ocr_text);
        }

        // L1: Upsert into Tantivy exact full-text index
        self.text_index
            .upsert_l1_doc(&entry.path, &entry.filename, &entry.ext, &full_text)?;

        // L2: Generate WeMM-Embedding-Omni-0.9B text & visual document embeddings
        let mut vectors: Vec<(String, String, Vec<f32>)> = Vec::new();
        let can_embed = self.wemm.is_model_ready_on_disk();

        if can_embed {
            // Visual pages (for images, scanned PDFs, and PDF page covers/charts)
            for vp in &parsed.visual_pages {
                let caption = if parsed.file_type == "image" {
                    Some(format!("图片文件: {}", entry.filename))
                } else {
                    Some(format!("文档 {} ({})", entry.filename, vp.label))
                };
                if let Ok(vec) = self.wemm.embed_image_png(&vp.png_bytes, caption.as_deref()).await {
                    let mod_name = if parsed.file_type == "image" {
                        "image"
                    } else {
                        "visual_doc"
                    };
                    let snippet = if !parsed.ocr_text.is_empty() {
                        parsed.ocr_text.chars().take(160).collect()
                    } else {
                        format!("[{}] {}", vp.label, entry.filename)
                    };
                    vectors.push((mod_name.to_string(), snippet, vec));
                }
            }

            // Text chunks (for Word, Excel, PPT, text PDFs, Markdown, Code, plus OCR text)
            if !full_text.is_empty() {
                let chunks = chunk_text(&full_text, 600, 80, 12);
                for chunk in chunks {
                    let prefixed = format!("文件: {}\n{}", entry.filename, chunk);
                    if let Ok(vec) = self.wemm.embed_text(&prefixed).await {
                        let snippet: String = chunk.chars().take(160).collect();
                        vectors.push(("text".to_string(), snippet, vec));
                    }
                }
            } else if vectors.is_empty() {
                // Fallback: embed filename itself if file has no text/visual payload
                if let Ok(vec) = self.wemm.embed_text(&entry.filename).await {
                    vectors.push(("text".to_string(), entry.filename.clone(), vec));
                }
            }
        }

        let hash = blake3::hash(format!("{}:{}:{}", entry.path, entry.mtime, entry.size).as_bytes())
            .to_hex()
            .to_string();

        let preview_text: String = if !full_text.is_empty() {
            full_text.chars().take(1200).collect()
        } else {
            format!("[{}] {}", parsed.file_type.to_uppercase(), entry.filename)
        };

        let record = FileRecord {
            path: entry.path.clone(),
            mtime: entry.mtime,
            size: entry.size,
            hash,
            file_type: parsed.file_type,
            preview_text,
        };
        self.vector_store.upsert_file_vectors(&record, vectors)?;
        Ok(())
    }

    pub fn start_watcher(self: &Arc<Self>) -> Result<()> {
        let engine = Arc::clone(self);

        let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let Ok(event) = res else { return };
            match event.kind {
                EventKind::Create(_) | EventKind::Modify(_) => {
                    for path in event.paths {
                        if let Some(entry) = file_entry_from_path(&path) {
                            engine.text_index.upsert_l0_file(entry.clone());
                            if !entry.is_dir
                                && is_indexable_content_ext(&entry.ext)
                                && entry.size <= 50 * 1024 * 1024
                            {
                                let eng = Arc::clone(&engine);
                                tauri::async_runtime::spawn(async move {
                                    let cfg = eng.get_config();
                                    if eng.index_single_file(&entry, &cfg).await.is_ok() {
                                        let _ = eng.text_index.commit_l1();
                                    }
                                });
                            }
                        }
                    }
                }
                EventKind::Remove(_) => {
                    for path in event.paths {
                        let s = path.to_string_lossy().to_string();
                        engine.text_index.remove_l0_file(&s);
                        engine.text_index.delete_l1_doc(&s);
                        let _ = engine.vector_store.remove_file(&s);
                        let _ = engine.text_index.commit_l1();
                    }
                }
                _ => {}
            }
        })?;

        let dirs = self.config.lock().watched_dirs.clone();
        for dir in dirs {
            let p = PathBuf::from(&dir);
            if p.exists() {
                let _ = watcher.watch(&p, RecursiveMode::Recursive);
            }
        }
        *self.watcher.lock() = Some(watcher);
        Ok(())
    }

    pub fn get_file_preview(&self, path: &str) -> Result<FilePreview> {
        let p = Path::new(path);
        let entry = file_entry_from_path(p).unwrap_or(FileEntry {
            path: path.to_string(),
            filename: p
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
            ext: p
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_default(),
            size: 0,
            mtime: 0,
            is_dir: false,
        });
        let file_type = classify_extension(&entry.ext).to_string();
        let text_preview = self
            .vector_store
            .get_preview_text(path)
            .unwrap_or_default();

        let image_data_url = match file_type.as_str() {
            "image" => load_and_resize_image_to_png(p, 560).ok().map(|b| {
                format!(
                    "data:image/png;base64,{}",
                    base64::engine::general_purpose::STANDARD.encode(b)
                )
            }),
            "pdf" => render_pdf_first_page_png(p, 520).ok().map(|b| {
                format!(
                    "data:image/png;base64,{}",
                    base64::engine::general_purpose::STANDARD.encode(b)
                )
            }),
            _ => None,
        };

        Ok(FilePreview {
            path: entry.path,
            filename: entry.filename,
            file_type,
            size: entry.size,
            mtime: entry.mtime,
            text_preview,
            image_data_url,
        })
    }
}
