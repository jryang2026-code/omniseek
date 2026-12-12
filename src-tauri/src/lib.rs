pub mod config;
pub mod engine;
pub mod mft;
pub mod parser;
pub mod text_index;
pub mod vector_index;
pub mod wemm;

use config::{discover_llama_server_exe, AppConfig, ScanMode};
use engine::{EngineStatus, FilePreview, SearchEngine, SearchResponse};
use mft::{is_elevated, request_elevation_restart};
use std::path::PathBuf;
use std::sync::Arc;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager, State};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};

struct AppState {
    engine: Arc<SearchEngine>,
}

#[tauri::command]
fn search_fast(
    state: State<'_, AppState>,
    query: String,
    type_filter: Option<String>,
    limit: Option<usize>,
) -> SearchResponse {
    state
        .engine
        .search_fast(&query, type_filter.as_deref(), limit.unwrap_or(24))
}

#[tauri::command]
async fn search_hybrid(
    state: State<'_, AppState>,
    query: String,
    type_filter: Option<String>,
    limit: Option<usize>,
) -> Result<SearchResponse, String> {
    state
        .engine
        .search_hybrid(&query, type_filter.as_deref(), limit.unwrap_or(24))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn get_status(state: State<'_, AppState>) -> EngineStatus {
    state.engine.status()
}

#[tauri::command]
fn get_config(state: State<'_, AppState>) -> AppConfig {
    state.engine.get_config()
}

#[tauri::command]
fn update_config(state: State<'_, AppState>, config: AppConfig) -> Result<AppConfig, String> {
    let saved = state
        .engine
        .update_config(config)
        .map_err(|e| e.to_string())?;
    let _ = state.engine.start_watcher();
    Ok(saved)
}

#[tauri::command]
fn add_watched_dir(state: State<'_, AppState>, dir: String) -> Result<AppConfig, String> {
    let mut cfg = state.engine.get_config();
    if !dir.trim().is_empty() && !cfg.watched_dirs.contains(&dir) {
        cfg.watched_dirs.push(dir);
    }
    let saved = state.engine.update_config(cfg).map_err(|e| e.to_string())?;
    let _ = state.engine.start_watcher();
    let eng = Arc::clone(&state.engine);
    tauri::async_runtime::spawn(async move {
        let _ = eng.run_index_pass(false).await;
    });
    Ok(saved)
}

#[tauri::command]
fn remove_watched_dir(state: State<'_, AppState>, dir: String) -> Result<AppConfig, String> {
    let mut cfg = state.engine.get_config();
    cfg.watched_dirs.retain(|d| d != &dir);
    let saved = state.engine.update_config(cfg).map_err(|e| e.to_string())?;
    let _ = state.engine.start_watcher();
    Ok(saved)
}

#[tauri::command]
fn trigger_reindex(state: State<'_, AppState>, force: bool) -> Result<(), String> {
    let eng = Arc::clone(&state.engine);
    tauri::async_runtime::spawn(async move {
        let _ = eng.run_index_pass(force).await;
    });
    Ok(())
}

#[tauri::command]
fn unload_model(state: State<'_, AppState>) {
    state.engine.wemm.unload();
}

#[tauri::command]
fn get_preview(state: State<'_, AppState>, path: String) -> Result<FilePreview, String> {
    state
        .engine
        .get_file_preview(&path)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn open_file(path: String) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("cmd")
            .args(["/C", "start", "", &path])
            .creation_flags(0x0800_0000)
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
fn reveal_in_explorer(path: String) -> Result<(), String> {
    #[cfg(windows)]
    {
        std::process::Command::new("explorer")
            .args(["/select,", &path])
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
fn enable_ntfs_mode(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    enable: bool,
) -> Result<String, String> {
    let mut cfg = state.engine.get_config();
    cfg.scan_mode = if enable {
        ScanMode::NtfsMft
    } else {
        ScanMode::Standard
    };
    state.engine.update_config(cfg).map_err(|e| e.to_string())?;

    if enable && !is_elevated() {
        request_elevation_restart().map_err(|e| e.to_string())?;
        app.exit(0);
        return Ok("restarting_elevated".to_string());
    }

    let eng = Arc::clone(&state.engine);
    tauri::async_runtime::spawn(async move {
        let _ = eng.run_index_pass(false).await;
    });
    Ok("ok".to_string())
}

#[tauri::command]
fn hide_window(app: tauri::AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.hide();
    }
}

fn toggle_main_window(app: &tauri::AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let visible = win.is_visible().unwrap_or(false);
        if visible {
            let _ = win.hide();
        } else {
            let _ = win.show();
            let _ = win.unminimize();
            let _ = win.set_focus();
            let _ = win.emit("omniseek:focus-input", ());
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("info")
        .try_init();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .setup(|app| {
            let resource_dir = app.path().resource_dir().ok();
            let server_exe = discover_llama_server_exe(resource_dir.as_deref())
                .unwrap_or_else(|| PathBuf::from("llama-server.exe"));

            let engine = SearchEngine::open_default(server_exe)
                .expect("Failed to initialize OmniSeek SearchEngine");

            // Check if launched with --ntfs-mode after UAC elevation
            if std::env::args().any(|a| a == "--ntfs-mode") && is_elevated() {
                let mut cfg = engine.get_config();
                cfg.scan_mode = ScanMode::NtfsMft;
                let _ = engine.update_config(cfg);
            }

            let _ = engine.start_watcher();
            let bg_engine = Arc::clone(&engine);
            tauri::async_runtime::spawn(async move {
                let _ = bg_engine.run_index_pass(false).await;
            });

            app.manage(AppState {
                engine: Arc::clone(&engine),
            });

            // System tray
            let show_i = MenuItem::with_id(app, "show", "打开搜索 (Alt+Space)", true, None::<&str>)?;
            let reindex_i = MenuItem::with_id(app, "reindex", "立即增量同步索引", true, None::<&str>)?;
            let unload_i = MenuItem::with_id(app, "unload", "释放 AI 模型内存", true, None::<&str>)?;
            let quit_i = MenuItem::with_id(app, "quit", "退出 OmniSeek", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show_i, &reindex_i, &unload_i, &quit_i])?;

            let tray_engine = Arc::clone(&engine);
            let mut tray_builder = TrayIconBuilder::new()
                .menu(&menu)
                .tooltip("OmniSeek 本地全模态秒搜 (Alt+Space)")
                .on_menu_event(move |app, event| match event.id.as_ref() {
                    "show" => toggle_main_window(app),
                    "reindex" => {
                        let eng = Arc::clone(&tray_engine);
                        tauri::async_runtime::spawn(async move {
                            let _ = eng.run_index_pass(false).await;
                        });
                    }
                    "unload" => tray_engine.wemm.unload(),
                    "quit" => {
                        tray_engine.wemm.unload();
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        toggle_main_window(tray.app_handle());
                    }
                });

            if let Some(icon) = app.default_window_icon() {
                tray_builder = tray_builder.icon(icon.clone());
            }
            let _ = tray_builder.build(app);

            // Global Spotlight shortcut: Alt + Space
            let shortcut = Shortcut::new(Some(Modifiers::ALT), Code::Space);
            let app_handle = app.handle().clone();
            let _ = app
                .global_shortcut()
                .on_shortcut(shortcut, move |_app, _shortcut, event| {
                    if event.state == ShortcutState::Pressed {
                        toggle_main_window(&app_handle);
                    }
                });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            search_fast,
            search_hybrid,
            get_status,
            get_config,
            update_config,
            add_watched_dir,
            remove_watched_dir,
            trigger_reindex,
            unload_model,
            get_preview,
            open_file,
            reveal_in_explorer,
            enable_ntfs_mode,
            hide_window
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
