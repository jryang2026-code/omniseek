use anyhow::{anyhow, Result};
use doc_omni_search_lib::config::{
    discover_default_model_dir, discover_llama_server_exe, AppConfig, ScanMode,
};
use doc_omni_search_lib::engine::SearchEngine;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Instant;

#[derive(Deserialize)]
struct EvalCase {
    id: String,
    category: String,
    query: String,
    expected_file: String,
    type_filter: Option<String>,
}

#[derive(Serialize)]
struct EvalResult {
    id: String,
    category: String,
    query: String,
    expected_file: String,
    fast_rank: Option<usize>,
    hybrid_rank: Option<usize>,
    fast_ms: f64,
    hybrid_total_ms: f64,
    semantic_ms: Option<f64>,
    top1_file: String,
    top1_sources: Vec<String>,
    top1_semantic_score: Option<f32>,
}

#[derive(Serialize)]
struct BenchReport {
    corpus_dir: String,
    model_dir: String,
    mrl_dim: usize,
    total_files_scanned: usize,
    indexed_docs: usize,
    vector_chunks: usize,
    index_total_ms: f64,
    avg_index_ms_per_doc: f64,
    model_rss_mb: u64,
    fast_recall_at_1: f64,
    fast_recall_at_3: f64,
    hybrid_recall_at_1: f64,
    hybrid_recall_at_3: f64,
    hybrid_mrr: f64,
    avg_fast_ms: f64,
    avg_hybrid_ms: f64,
    avg_semantic_ms: f64,
    cases: Vec<EvalResult>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let corpus_dir = args
        .get(1)
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("usage: bench_e2e <corpus_dir> <queries_json> [report_json]"))?;
    let queries_json = args
        .get(2)
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("usage: bench_e2e <corpus_dir> <queries_json> [report_json]"))?;
    let report_out = args.get(3).map(PathBuf::from);

    let server_exe = discover_llama_server_exe(None)
        .ok_or_else(|| anyhow!("llama-server.exe not found"))?;
    let model_dir = discover_default_model_dir()
        .ok_or_else(|| anyhow!("WeMM-Embedding-Omni-0.9B-GGUF model dir not found"))?;

    let tmp_data = std::env::temp_dir().join(format!(
        "omniseek_bench_{}",
        chrono::Utc::now().timestamp_millis()
    ));
    std::fs::create_dir_all(&tmp_data)?;

    let cfg = AppConfig {
        watched_dirs: vec![corpus_dir.to_string_lossy().to_string()],
        scan_mode: ScanMode::Standard,
        ntfs_drives: vec![],
        model_dir: model_dir.to_string_lossy().to_string(),
        mrl_dim: 256,
        idle_unload_secs: 600,
        enable_ocr_fallback: true,
        max_pdf_visual_pages: 4,
        threads: 6,
        shortcut: "Alt+Space".to_string(),
    };

    let engine = SearchEngine::open(tmp_data.clone(), cfg, server_exe)?;

    let t_idx = Instant::now();
    let indexed = engine.run_index_pass(true).await?;
    let index_total_ms = t_idx.elapsed().as_secs_f64() * 1000.0;

    let status = engine.status();
    let model_rss_mb = match &status.model_state {
        doc_omni_search_lib::wemm::ModelRuntimeState::Ready { rss_mb, .. } => *rss_mb,
        _ => 0,
    };

    let cases: Vec<EvalCase> = serde_json::from_str(&std::fs::read_to_string(&queries_json)?)?;
    let mut results = Vec::new();

    for c in cases {
        let fast = engine.search_fast(&c.query, c.type_filter.as_deref(), 10);
        let fast_rank = fast
            .items
            .iter()
            .position(|it| it.filename.eq_ignore_ascii_case(&c.expected_file))
            .map(|i| i + 1);

        let hybrid = engine
            .search_hybrid(&c.query, c.type_filter.as_deref(), 10)
            .await?;
        let hybrid_rank = hybrid
            .items
            .iter()
            .position(|it| it.filename.eq_ignore_ascii_case(&c.expected_file))
            .map(|i| i + 1);

        let top1 = hybrid.items.first();
        results.push(EvalResult {
            id: c.id,
            category: c.category,
            query: c.query,
            expected_file: c.expected_file,
            fast_rank,
            hybrid_rank,
            fast_ms: fast.elapsed_ms,
            hybrid_total_ms: hybrid.elapsed_ms,
            semantic_ms: hybrid.semantic_ms,
            top1_file: top1.map(|x| x.filename.clone()).unwrap_or_default(),
            top1_sources: top1.map(|x| x.sources.clone()).unwrap_or_default(),
            top1_semantic_score: top1.and_then(|x| x.semantic_score),
        });
    }

    let n = results.len().max(1) as f64;
    let fast_r1 = results.iter().filter(|r| r.fast_rank == Some(1)).count() as f64 / n;
    let fast_r3 = results
        .iter()
        .filter(|r| r.fast_rank.map(|k| k <= 3).unwrap_or(false))
        .count() as f64
        / n;
    let hyb_r1 = results.iter().filter(|r| r.hybrid_rank == Some(1)).count() as f64 / n;
    let hyb_r3 = results
        .iter()
        .filter(|r| r.hybrid_rank.map(|k| k <= 3).unwrap_or(false))
        .count() as f64
        / n;
    let mrr: f64 = results
        .iter()
        .map(|r| r.hybrid_rank.map(|k| 1.0 / (k as f64)).unwrap_or(0.0))
        .sum::<f64>()
        / n;
    let avg_fast_ms = results.iter().map(|r| r.fast_ms).sum::<f64>() / n;
    let avg_hybrid_ms = results.iter().map(|r| r.hybrid_total_ms).sum::<f64>() / n;
    let sem_vals: Vec<f64> = results.iter().filter_map(|r| r.semantic_ms).collect();
    let avg_semantic_ms = if sem_vals.is_empty() {
        0.0
    } else {
        sem_vals.iter().sum::<f64>() / sem_vals.len() as f64
    };

    let report = BenchReport {
        corpus_dir: corpus_dir.to_string_lossy().to_string(),
        model_dir: model_dir.to_string_lossy().to_string(),
        mrl_dim: 256,
        total_files_scanned: status.l0_file_count,
        indexed_docs: indexed,
        vector_chunks: status.vector_chunk_count,
        index_total_ms,
        avg_index_ms_per_doc: if indexed > 0 {
            index_total_ms / indexed as f64
        } else {
            0.0
        },
        model_rss_mb,
        fast_recall_at_1: fast_r1,
        fast_recall_at_3: fast_r3,
        hybrid_recall_at_1: hyb_r1,
        hybrid_recall_at_3: hyb_r3,
        hybrid_mrr: mrr,
        avg_fast_ms,
        avg_hybrid_ms,
        avg_semantic_ms,
        cases: results,
    };

    let json = serde_json::to_string_pretty(&report)?;
    println!("{}", json);
    if let Some(out) = report_out {
        std::fs::write(out, &json)?;
    }

    engine.wemm.unload();
    let _ = std::fs::remove_dir_all(&tmp_data);
    Ok(())
}
