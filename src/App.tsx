import React, { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import {
  Eye,
  FolderOpen,
  FolderPlus,
  HardDrive,
  RefreshCw,
  Search,
  Settings,
  Sparkles,
  Trash2,
  X,
  Zap,
} from "lucide-react";
import type {
  AppConfig,
  EngineStatus,
  FileFilter,
  FilePreview,
  SearchResponse,
  SearchResultItem,
} from "./types";

const FILTERS: { id: FileFilter; label: string }[] = [
  { id: "all", label: "全部" },
  { id: "word", label: "Word" },
  { id: "excel", label: "Excel" },
  { id: "ppt", label: "PPT" },
  { id: "pdf", label: "PDF" },
  { id: "image", label: "图片" },
  { id: "wechat", label: "微信文件" },
];

const SOURCE_LABELS: Record<string, string> = {
  filename: "文件名",
  fulltext: "全文精搜",
  semantic_text: "语义",
  semantic_visual: "PDF视觉",
  semantic_image: "图像视觉",
};

function formatSize(bytes: number): string {
  if (!bytes) return "";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function formatTime(unix: number): string {
  if (!unix) return "";
  const d = new Date(unix * 1000);
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(
    d.getDate()
  ).padStart(2, "0")}`;
}

export default function App() {
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<FileFilter>("all");
  const [semanticEnabled, setSemanticEnabled] = useState(true);
  const [results, setResults] = useState<SearchResultItem[]>([]);
  const [fastMs, setFastMs] = useState<number | null>(null);
  const [semanticMs, setSemanticMs] = useState<number | null>(null);
  const [semanticLoading, setSemanticLoading] = useState(false);

  const [selectedIndex, setSelectedIndex] = useState(0);
  const [showPreview, setShowPreview] = useState(false);
  const [preview, setPreview] = useState<FilePreview | null>(null);
  const [showSettings, setShowSettings] = useState(false);

  const [status, setStatus] = useState<EngineStatus | null>(null);
  const [config, setConfig] = useState<AppConfig | null>(null);

  const inputRef = useRef<HTMLInputElement>(null);
  const reqSeqRef = useRef(0);

  const refreshStatus = useCallback(async () => {
    try {
      const s = await invoke<EngineStatus>("get_status");
      setStatus(s);
    } catch {
      // ignore during browser preview
    }
  }, []);

  const loadConfig = useCallback(async () => {
    try {
      const c = await invoke<AppConfig>("get_config");
      setConfig(c);
    } catch {
      // ignore
    }
  }, []);

  useEffect(() => {
    refreshStatus();
    loadConfig();
    const timer = setInterval(refreshStatus, 2500);
    let unlisten: (() => void) | undefined;
    listen("omniseek:focus-input", () => {
      setShowSettings(false);
      setTimeout(() => {
        inputRef.current?.focus();
        inputRef.current?.select();
      }, 20);
    }).then((fn) => {
      unlisten = fn;
    });
    return () => {
      clearInterval(timer);
      unlisten?.();
    };
  }, [refreshStatus, loadConfig]);

  // Two-stage streaming search: Stage 1 (L0+L1 <5ms), Stage 2 (WeMM-Omni-0.9B semantic/visual)
  useEffect(() => {
    const trimmed = query.trim();
    const seq = ++reqSeqRef.current;

    if (!trimmed) {
      setResults([]);
      setFastMs(null);
      setSemanticMs(null);
      setSemanticLoading(false);
      setSelectedIndex(0);
      return;
    }

    const filterArg = filter === "all" ? null : filter;

    invoke<SearchResponse>("search_fast", {
      query: trimmed,
      typeFilter: filterArg,
      limit: 24,
    })
      .then((res) => {
        if (reqSeqRef.current !== seq) return;
        setResults(res.items);
        setFastMs(res.elapsed_ms);
        setSelectedIndex(0);
      })
      .catch(() => {});

    if (!semanticEnabled) {
      setSemanticLoading(false);
      setSemanticMs(null);
      return;
    }

    setSemanticLoading(true);
    const debounce = setTimeout(() => {
      invoke<SearchResponse>("search_hybrid", {
        query: trimmed,
        typeFilter: filterArg,
        limit: 24,
      })
        .then((res) => {
          if (reqSeqRef.current !== seq) return;
          setResults(res.items);
          setSemanticMs(res.semantic_ms);
          setSemanticLoading(false);
        })
        .catch(() => {
          if (reqSeqRef.current === seq) setSemanticLoading(false);
        });
    }, 180);

    return () => clearTimeout(debounce);
  }, [query, filter, semanticEnabled]);

  // Load inline preview when preview drawer is open
  useEffect(() => {
    if (!showPreview) return;
    const item = results[selectedIndex];
    if (!item) {
      setPreview(null);
      return;
    }
    let cancelled = false;
    invoke<FilePreview>("get_preview", { path: item.path })
      .then((p) => {
        if (!cancelled) setPreview(p);
      })
      .catch(() => {
        if (!cancelled) setPreview(null);
      });
    return () => {
      cancelled = true;
    };
  }, [showPreview, selectedIndex, results]);

  const openSelected = useCallback(
    async (reveal = false) => {
      const item = results[selectedIndex];
      if (!item) return;
      try {
        await invoke(reveal ? "reveal_in_explorer" : "open_file", {
          path: item.path,
        });
        await invoke("hide_window");
      } catch {
        // ignore
      }
    },
    [results, selectedIndex]
  );

  // IME-safe Enter handler + Spotlight keyboard navigation
  const handleKeyDown = (event: React.KeyboardEvent<HTMLInputElement>) => {
    if (event.key === "ArrowDown") {
      event.preventDefault();
      setSelectedIndex((prev) => (results.length ? (prev + 1) % results.length : 0));
      return;
    }
    if (event.key === "ArrowUp") {
      event.preventDefault();
      setSelectedIndex((prev) =>
        results.length ? (prev - 1 + results.length) % results.length : 0
      );
      return;
    }
    if (event.key === "Tab") {
      event.preventDefault();
      setShowPreview((v) => !v);
      return;
    }
    if (event.key === "Escape") {
      event.preventDefault();
      if (showSettings) {
        setShowSettings(false);
      } else if (showPreview) {
        setShowPreview(false);
      } else if (query) {
        setQuery("");
      } else {
        invoke("hide_window").catch(() => {});
      }
      return;
    }
    if (event.key === "Enter") {
      event.preventDefault();
      // IME-safe guard: do not trigger file open while composing Chinese Pinyin candidates
      if (event.nativeEvent.isComposing || event.keyCode === 229) {
        return;
      }
      openSelected(event.ctrlKey || event.metaKey);
    }
  };

  const handleFormSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    openSelected(false);
  };

  const handleAddDir = async () => {
    const picked = await openDialog({ directory: true, multiple: false });
    if (typeof picked === "string") {
      const updated = await invoke<AppConfig>("add_watched_dir", { dir: picked });
      setConfig(updated);
      refreshStatus();
    }
  };

  const handleRemoveDir = async (dir: string) => {
    const updated = await invoke<AppConfig>("remove_watched_dir", { dir });
    setConfig(updated);
    refreshStatus();
  };

  const handleToggleNtfs = async () => {
    if (!config) return;
    const enable = config.scan_mode !== "ntfs_mft";
    try {
      await invoke("enable_ntfs_mode", { enable });
      await loadConfig();
      await refreshStatus();
    } catch (err) {
      alert(`切换全盘极速模式失败：${String(err)}`);
    }
  };

  const renderModelStatus = () => {
    if (!status) return <span className="dot idle" />;
    const ms = status.model_state;
    if (ms.state === "ready") {
      return (
        <>
          <span className="dot ok" />
          <span>
            WeMM-Omni-0.9B ({ms.rss_mb > 0 ? `${ms.rss_mb} MB` : "就绪"})
          </span>
          <button
            type="button"
            className="mini-link"
            onClick={() => invoke("unload_model").then(refreshStatus)}
          >
            释放内存
          </button>
        </>
      );
    }
    if (ms.state === "unloaded") {
      return (
        <>
          <span className="dot idle" />
          <span>WeMM-Omni-0.9B 休眠中 (0 MB)</span>
        </>
      );
    }
    if (ms.state === "missing_model") {
      return (
        <>
          <span className="dot warn" />
          <span>未检测到 0.9B GGUF 权重</span>
        </>
      );
    }
    return (
      <>
        <span className="dot warn" />
        <span>模型启动中…</span>
      </>
    );
  };

  return (
    <div className="shell">
      {/* Spotlight Search Header */}
      <div className="search-header">
        <div className="drag-handle" data-tauri-drag-region title="按住拖动窗口">
          <Search size={18} strokeWidth={2.2} />
        </div>

        <form className="search-form" onSubmit={handleFormSubmit}>
          <label htmlFor="omniseek-input" className="visually-hidden">
            搜索本地文件、办公文档、PDF 和图片
          </label>
          <input
            ref={inputRef}
            id="omniseek-input"
            className="search-input"
            type="text"
            autoFocus
            autoComplete="off"
            spellCheck={false}
            placeholder="搜文件名、Word/Excel 正文、PDF 图表或图片内容… (如: Q3预算 ext:xlsx)"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={handleKeyDown}
          />
          <button type="submit" className="visually-hidden">
            打开选中文件
          </button>
        </form>

        <div className="header-actions">
          {fastMs !== null && (
            <span className="latency-pill" title="L0文件名 + L1全文索引耗时">
              {fastMs.toFixed(1)}ms
            </span>
          )}
          {semanticLoading ? (
            <span className="latency-pill ai">WeMM 检索中…</span>
          ) : (
            semanticMs !== null && (
              <span className="latency-pill ai" title="WeMM-Embedding-Omni-0.9B 语义耗时">
                AI {semanticMs.toFixed(0)}ms
              </span>
            )
          )}
          <button
            type="button"
            className={`icon-btn ${showPreview ? "active" : ""}`}
            title="快速预览 (Tab)"
            onClick={() => setShowPreview((v) => !v)}
          >
            <Eye size={15} />
          </button>
          <button
            type="button"
            className={`icon-btn ${showSettings ? "active" : ""}`}
            title="索引目录与引擎设置"
            onClick={() => setShowSettings((v) => !v)}
          >
            <Settings size={15} />
          </button>
          <button
            type="button"
            className="icon-btn"
            title="隐藏浮窗 (Esc)"
            onClick={() => invoke("hide_window").catch(() => {})}
          >
            <X size={15} />
          </button>
        </div>
      </div>

      {/* Filter Pills */}
      {!showSettings && (
        <div className="filter-strip">
          <div className="filter-pills" role="tablist" aria-label="文件类型筛选">
            {FILTERS.map((f) => (
              <button
                key={f.id}
                type="button"
                role="tab"
                aria-selected={filter === f.id}
                className={`chip ${filter === f.id ? "selected" : ""}`}
                onClick={() => setFilter(f.id)}
              >
                {f.label}
              </button>
            ))}
          </div>

          <label className="semantic-toggle" title="启用微信 WeMM-Embedding-Omni-0.9B 语义与视觉直搜">
            <input
              type="checkbox"
              checked={semanticEnabled}
              onChange={(e) => setSemanticEnabled(e.target.checked)}
            />
            <Sparkles size={12} />
            <span>WeMM 视觉语义</span>
          </label>
        </div>
      )}

      {/* Body: Settings OR Results + Quick Preview */}
      {showSettings && config ? (
        <div className="settings-pane">
          <div className="setting-card">
            <div className="setting-title">
              <span>扫描权限模式（双模式）</span>
              <button type="button" className="btn" onClick={handleToggleNtfs}>
                <HardDrive size={13} />
                {config.scan_mode === "ntfs_mft"
                  ? "切回普通目录模式"
                  : "开启 NTFS 全盘极速模式"}
              </button>
            </div>
            <div className="setting-desc">
              当前：
              <strong>
                {config.scan_mode === "ntfs_mft"
                  ? status?.is_elevated
                    ? "NTFS 全盘极速模式（已提权，直读 MFT 主文件表）"
                    : "NTFS 模式（待管理员提权）"
                  : "普通模式（免 UAC 弹窗，仅扫描下方办公目录）"}
              </strong>
            </div>
          </div>

          <div className="setting-card">
            <div className="setting-title">
              <span>办公文档与微信索引目录</span>
              <div style={{ display: "flex", gap: 6 }}>
                <button type="button" className="btn" onClick={handleAddDir}>
                  <FolderPlus size={13} />
                  添加目录
                </button>
                <button
                  type="button"
                  className="btn primary"
                  onClick={() => invoke("trigger_reindex", { force: false }).then(refreshStatus)}
                >
                  <RefreshCw size={13} />
                  增量同步
                </button>
              </div>
            </div>
            <div className="dir-list">
              {config.watched_dirs.map((dir) => (
                <div key={dir} className="dir-row">
                  <span className="dir-path" title={dir}>
                    {dir}
                  </span>
                  <button
                    type="button"
                    className="icon-btn"
                    title="移除目录"
                    onClick={() => handleRemoveDir(dir)}
                  >
                    <Trash2 size={13} />
                  </button>
                </div>
              ))}
            </div>
          </div>

          <div className="setting-card">
            <div className="setting-title">
              <span>微信 WeMM-Embedding-Omni-0.9B 本地引擎</span>
              <span className="latency-pill">MRL {config.mrl_dim}维</span>
            </div>
            <div className="setting-desc">
              模型路径：{config.model_dir || "未配置"} · 线程数：{config.threads} · 闲置{" "}
              {config.idle_unload_secs} 秒自动卸载释放轻薄本内存
            </div>
          </div>
        </div>
      ) : (
        <div className="main-body">
          <div className="results-pane" role="listbox" aria-label="搜索结果">
            {!query.trim() ? (
              <div className="empty-state">
                <Zap size={22} color="var(--accent)" />
                <div>
                  <strong>OmniSeek</strong> · Everything 速度 + AnyTXT 全文 + 微信 WeMM-0.9B 视觉语义
                </div>
                <div style={{ fontSize: 11.5 }}>
                  支持搜 Word / Excel / PPT / 扫描版 PDF / 截图照片，全局热键{" "}
                  <span className="kbd">Alt+Space</span> 呼出
                </div>
                <div className="empty-hints">
                  {[
                    "Q3 预算",
                    "发票报销",
                    "ext:xlsx",
                    "架构图",
                    "合同违约条款",
                  ].map((sample) => (
                    <button
                      key={sample}
                      type="button"
                      className="hint-pill"
                      onClick={() => setQuery(sample)}
                    >
                      {sample}
                    </button>
                  ))}
                </div>
              </div>
            ) : results.length === 0 ? (
              <div className="empty-state">
                <div>未找到匹配「{query}」的本地文件</div>
                <div style={{ fontSize: 11.5 }}>
                  可点击右上角设置检查索引目录，或等待 WeMM 语义引擎返回结果
                </div>
              </div>
            ) : (
              results.map((item, idx) => (
                <div
                  key={item.path}
                  role="option"
                  aria-selected={idx === selectedIndex}
                  className={`result-row ${idx === selectedIndex ? "selected" : ""}`}
                  onMouseEnter={() => setSelectedIndex(idx)}
                  onClick={() => setSelectedIndex(idx)}
                  onDoubleClick={() => openSelected(false)}
                >
                  <div className={`file-badge badge-${item.file_type}`}>
                    {(item.ext || item.file_type).slice(0, 4)}
                  </div>
                  <div className="result-meta">
                    <div className="result-top">
                      <span className="result-name">{item.filename}</span>
                      <span className="source-tags">
                        {item.sources.map((src) => (
                          <span key={src} className={`src-tag ${src}`}>
                            {SOURCE_LABELS[src] ?? src}
                          </span>
                        ))}
                        {item.semantic_score !== null && (
                          <span className="src-tag">
                            {(item.semantic_score * 100).toFixed(0)}%
                          </span>
                        )}
                      </span>
                    </div>
                    <div className="result-path">
                      {item.parent_dir}
                      {item.size > 0 ? ` · ${formatSize(item.size)}` : ""}
                      {item.mtime > 0 ? ` · ${formatTime(item.mtime)}` : ""}
                    </div>
                    {item.snippet && <div className="result-snippet">{item.snippet}</div>}
                  </div>
                </div>
              ))
            )}
          </div>

          {showPreview && results[selectedIndex] && (
            <aside className="preview-pane">
              <div className="preview-title">{results[selectedIndex].filename}</div>
              <div className="preview-sub">
                {formatSize(results[selectedIndex].size)} ·{" "}
                {formatTime(results[selectedIndex].mtime)}
              </div>
              {preview?.image_data_url && (
                <img
                  className="preview-img"
                  src={preview.image_data_url}
                  alt={preview.filename}
                />
              )}
              <div className="preview-text">
                {preview?.text_preview || results[selectedIndex].snippet || "暂无文本预览"}
              </div>
              <div className="preview-actions">
                <button
                  type="button"
                  className="btn primary"
                  style={{ flex: 1 }}
                  onClick={() => openSelected(false)}
                >
                  打开文件
                </button>
                <button
                  type="button"
                  className="btn"
                  title="在资源管理器中定位"
                  onClick={() => openSelected(true)}
                >
                  <FolderOpen size={13} />
                </button>
              </div>
            </aside>
          )}
        </div>
      )}

      {/* Compact Bottom Telemetry Bar */}
      <div className="status-bar">
        <div className="status-left">
          {renderModelStatus()}
          {status?.progress.running && (
            <span>
              · 索引中 {status.progress.processed_files}/{status.progress.total_files}
            </span>
          )}
          {!status?.progress.running && status && (
            <span>
              · 文件 {status.l0_file_count.toLocaleString()} · 向量{" "}
              {status.vector_chunk_count.toLocaleString()}
            </span>
          )}
        </div>
        <div className="status-right">
          <span>
            <span className="kbd">Enter</span> 打开
          </span>
          <span>
            <span className="kbd">Ctrl+Enter</span> 定位
          </span>
          <span>
            <span className="kbd">Tab</span> 预览
          </span>
        </div>
      </div>
    </div>
  );
}
