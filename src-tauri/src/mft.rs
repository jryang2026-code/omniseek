use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub filename: String,
    pub ext: String,
    pub size: u64,
    pub mtime: i64,
    pub is_dir: bool,
}

const IGNORED_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    ".svn",
    ".hg",
    "target",
    "__pycache__",
    ".venv",
    "venv",
    "$recycle.bin",
    "system volume information",
    "windows",
    "programdata",
    "appdata",
    ".cache",
    "dist",
    "build",
];

pub fn should_skip_dir_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    IGNORED_DIRS.iter().any(|&d| lower == d)
}

pub fn file_entry_from_path(path: &Path) -> Option<FileEntry> {
    let meta = std::fs::metadata(path).ok()?;
    let filename = path.file_name()?.to_string_lossy().to_string();
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    Some(FileEntry {
        path: path.to_string_lossy().to_string(),
        filename,
        ext,
        size: meta.len(),
        mtime,
        is_dir: meta.is_dir(),
    })
}

pub fn enumerate_standard_dirs(dirs: &[PathBuf]) -> Vec<FileEntry> {
    let mut results = Vec::new();
    for root in dirs {
        if !root.exists() {
            continue;
        }
        let walker = WalkDir::new(root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| {
                if e.depth() == 0 {
                    return true;
                }
                if e.file_type().is_dir() {
                    if let Some(name) = e.file_name().to_str() {
                        return !should_skip_dir_name(name);
                    }
                }
                true
            });

        for entry in walker.flatten() {
            if entry.depth() == 0 {
                continue;
            }
            if let Some(fe) = file_entry_from_path(entry.path()) {
                results.push(fe);
            }
        }
    }
    results
}

#[cfg(windows)]
pub fn is_elevated() -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

#[cfg(not(windows))]
pub fn is_elevated() -> bool {
    false
}

#[cfg(windows)]
pub fn request_elevation_restart() -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let exe = std::env::current_exe()?;
    let verb: Vec<u16> = std::ffi::OsStr::new("runas")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let file: Vec<u16> = exe
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let params: Vec<u16> = std::ffi::OsStr::new("--ntfs-mode")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let res = ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR(params.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        if (res.0 as isize) <= 32 {
            return Err(anyhow!("UAC 提权请求被取消或失败"));
        }
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn request_elevation_restart() -> Result<()> {
    Err(anyhow!("NTFS MFT mode is only supported on Windows"))
}

/// Direct NTFS Master File Table (MFT) enumeration via FSCTL_ENUM_USN_DATA.
/// Requires administrator privileges (optional "全盘极速模式", matching Everything's architecture).
#[cfg(windows)]
pub fn enumerate_ntfs_mft(drive_letter: char, max_entries: usize) -> Result<Vec<FileEntry>> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::Ioctl::{
        FSCTL_ENUM_USN_DATA, FSCTL_QUERY_USN_JOURNAL, MFT_ENUM_DATA_V0, USN_JOURNAL_DATA_V0,
        USN_RECORD_V2,
    };
    use windows::Win32::System::IO::DeviceIoControl;

    if !is_elevated() {
        return Err(anyhow!("读取 NTFS MFT 需要管理员权限（全盘极速模式）"));
    }

    let volume = format!(r"\\.\{}:", drive_letter.to_ascii_uppercase());
    let wide: Vec<u16> = std::ffi::OsStr::new(&volume)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )?
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(anyhow!("无法打开卷 {}", volume));
    }

    struct RawNode {
        parent_frn: u64,
        name: String,
        is_dir: bool,
    }

    let mut journal = USN_JOURNAL_DATA_V0::default();
    let mut bytes_ret = 0u32;
    let query_ok = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_QUERY_USN_JOURNAL,
            None,
            0,
            Some((&mut journal as *mut USN_JOURNAL_DATA_V0).cast()),
            std::mem::size_of::<USN_JOURNAL_DATA_V0>() as u32,
            Some(&mut bytes_ret),
            None,
        )
        .is_ok()
    };

    let high_usn = if query_ok { journal.NextUsn } else { i64::MAX };

    let mut enum_data = MFT_ENUM_DATA_V0 {
        StartFileReferenceNumber: 0,
        LowUsn: 0,
        HighUsn: high_usn,
    };

    let mut buffer = vec![0u8; 256 * 1024];
    let mut dirs_map: HashMap<u64, RawNode> = HashMap::with_capacity(65_536);
    let mut files_raw: Vec<(u64, String)> = Vec::with_capacity(262_144);

    loop {
        let mut returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                handle,
                FSCTL_ENUM_USN_DATA,
                Some((&enum_data as *const MFT_ENUM_DATA_V0).cast()),
                std::mem::size_of::<MFT_ENUM_DATA_V0>() as u32,
                Some(buffer.as_mut_ptr().cast()),
                buffer.len() as u32,
                Some(&mut returned),
                None,
            )
            .is_ok()
        };
        if !ok || returned <= 8 {
            break;
        }

        let next_frn = u64::from_le_bytes(buffer[0..8].try_into().unwrap());
        let mut offset = 8usize;
        while offset + std::mem::size_of::<USN_RECORD_V2>() <= returned as usize {
            let rec = unsafe { &*(buffer.as_ptr().add(offset) as *const USN_RECORD_V2) };
            let rec_len = rec.RecordLength as usize;
            if rec_len == 0 || offset + rec_len > returned as usize {
                break;
            }
            let name_off = offset + rec.FileNameOffset as usize;
            let name_len = rec.FileNameLength as usize;
            if name_off + name_len <= offset + rec_len && name_len >= 2 {
                let slice_u16 = unsafe {
                    std::slice::from_raw_parts(
                        buffer.as_ptr().add(name_off) as *const u16,
                        name_len / 2,
                    )
                };
                let name = String::from_utf16_lossy(slice_u16);
                let is_dir = (rec.FileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                let frn = rec.FileReferenceNumber & 0x0000_FFFF_FFFF_FFFF;
                let parent_frn = rec.ParentFileReferenceNumber & 0x0000_FFFF_FFFF_FFFF;
                if is_dir {
                    dirs_map.insert(
                        frn,
                        RawNode {
                            parent_frn,
                            name,
                            is_dir: true,
                        },
                    );
                } else {
                    files_raw.push((parent_frn, name));
                }
            }
            offset += rec_len;
        }

        if files_raw.len() >= max_entries {
            break;
        }
        enum_data.StartFileReferenceNumber = next_frn;
    }

    unsafe {
        let _ = CloseHandle(handle);
    }

    // Resolve full paths using memoized parent cache
    let drive_prefix = format!("{}:\\", drive_letter.to_ascii_uppercase());
    let mut path_cache: HashMap<u64, String> = HashMap::with_capacity(dirs_map.len());
    path_cache.insert(5, drive_prefix.clone()); // NTFS root directory FRN is always 5

    fn resolve_dir(
        frn: u64,
        dirs_map: &HashMap<u64, RawNode>,
        cache: &mut HashMap<u64, String>,
        drive_prefix: &str,
        depth: u8,
    ) -> Option<String> {
        if let Some(cached) = cache.get(&frn) {
            return Some(cached.clone());
        }
        if depth > 48 {
            return None;
        }
        let node = dirs_map.get(&frn)?;
        if !node.is_dir {
            return None;
        }
        let parent_path = if node.parent_frn == frn || node.parent_frn == 5 {
            drive_prefix.to_string()
        } else {
            resolve_dir(node.parent_frn, dirs_map, cache, drive_prefix, depth + 1)?
        };
        let full = if parent_path.ends_with('\\') {
            format!("{}{}", parent_path, node.name)
        } else {
            format!("{}\\{}", parent_path, node.name)
        };
        cache.insert(frn, full.clone());
        Some(full)
    }

    let mut entries = Vec::with_capacity(files_raw.len());
    for (parent_frn, filename) in files_raw {
        if let Some(parent_path) =
            resolve_dir(parent_frn, &dirs_map, &mut path_cache, &drive_prefix, 0)
        {
            let full_path = if parent_path.ends_with('\\') {
                format!("{}{}", parent_path, filename)
            } else {
                format!("{}\\{}", parent_path, filename)
            };
            let ext = Path::new(&filename)
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            entries.push(FileEntry {
                path: full_path,
                filename,
                ext,
                size: 0,
                mtime: 0,
                is_dir: false,
            });
        }
    }
    Ok(entries)
}

#[cfg(not(windows))]
pub fn enumerate_ntfs_mft(_drive_letter: char, _max_entries: usize) -> Result<Vec<FileEntry>> {
    Err(anyhow!("NTFS MFT is only available on Windows"))
}
