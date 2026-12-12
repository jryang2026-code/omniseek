# OmniSeek · 本地全模态极速办公文档与图片搜索引擎

面向轻薄本打造的本地搜索引擎：**Everything 级文件名秒搜（L0）+ AnyTXT 级全文精搜（L1）+ 微信 `WeMM-Embedding-Omni-0.9B` 全模态视觉/语义直搜（L2）**，单软件极简 Spotlight 浮窗（`Alt+Space` 全局呼出）。

## 核心特性

- **双模式扫描权限**：
  - **普通模式（默认，免 UAC 弹窗）**：自动监测桌面、文档、下载与微信本地文件目录（`WeChat Files` / `xwechat_files`），实时响应文件增删改。
  - **NTFS 全盘极速模式（可选一键提权）**：直读 Windows NTFS MFT（主文件表）与 USN Journal，实现全盘百万级文件名毫秒搜索。
- **微信 `WeMM-Embedding-Omni-0.9B` 原生 Windows 离线部署**：
  - 内置静态编译的 AVX2/FMA/F16C `llama-server.exe`（9.3 MB，零 Python / 零外部 DLL 依赖）。
  - 采用 Matryoshka 256 维向量截断 + INT8 量化存储，大幅降低磁盘与内存占用。
  - 闲置 3 分钟自动卸载推理进程，常驻内存压低至轻薄本友好水平。
- **全格式办公文档与视觉识别**：
  - 原生解析 `.docx`、`.xlsx`/`.xls`/`.ods`、`.pptx`、`.pdf`、`.md`/`.txt`/代码文件。
  - 通过 Windows 原生 `Windows.Data.Pdf` 将扫描版/图表 PDF 渲染为图像，直喂 `WeMM-Embedding-Omni-0.9B` 视觉编码器，同时结合 Windows 系统自带 `Windows.Media.Ocr` 补充字面精搜。

## 开发与构建

```powershell
# 1. 安装前端依赖
pnpm install

# 2. 启动开发模式（确保 models/WeMM-Embedding-Omni-0.9B-GGUF 下存在 language-Q6_K.gguf 与 mmproj.gguf）
pnpm tauri dev

# 3. 构建 Windows 安装包 (.exe / NSIS)
pnpm tauri build

# 4. 运行真实办公文档/PDF/图片端到端检索评测
pwsh -ExecutionPolicy Bypass -File tests/generate_corpus.ps1
cargo run --manifest-path src-tauri/Cargo.toml --release --bin bench_e2e -- tests/corpus tests/queries.json tests/bench_report.json
```
