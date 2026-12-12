export type ScanMode = "standard" | "ntfs_mft";

export type FileFilter =
  | "all"
  | "word"
  | "excel"
  | "ppt"
  | "pdf"
  | "image"
  | "wechat";

export interface SearchResultItem {
  path: string;
  filename: string;
  parent_dir: string;
  ext: string;
  file_type: string;
  size: number;
  mtime: number;
  score: number;
  sources: string[];
  snippet: string;
  semantic_score: number | null;
}

export interface SearchResponse {
  query: string;
  stage: "fast" | "hybrid";
  elapsed_ms: number;
  semantic_ms: number | null;
  items: SearchResultItem[];
}

export interface IndexProgress {
  running: boolean;
  phase: string;
  total_files: number;
  processed_files: number;
  current_file: string;
  last_error: string | null;
}

export type ModelRuntimeState =
  | { state: "unloaded" }
  | { state: "starting" }
  | { state: "ready"; port: number; model_name: string; rss_mb: number }
  | { state: "missing_model"; expected_dir: string }
  | { state: "error"; message: string };

export interface EngineStatus {
  l0_file_count: number;
  indexed_doc_count: number;
  vector_chunk_count: number;
  scan_mode: ScanMode;
  is_elevated: boolean;
  model_state: ModelRuntimeState;
  progress: IndexProgress;
  watched_dirs: string[];
}

export interface AppConfig {
  watched_dirs: string[];
  scan_mode: ScanMode;
  ntfs_drives: string[];
  model_dir: string;
  mrl_dim: number;
  idle_unload_secs: number;
  enable_ocr_fallback: boolean;
  max_pdf_visual_pages: number;
  threads: number;
  shortcut: string;
}

export interface FilePreview {
  path: string;
  filename: string;
  file_type: string;
  size: number;
  mtime: number;
  text_preview: string;
  image_data_url: string | null;
}
