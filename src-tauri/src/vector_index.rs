use crate::text_index::matches_type_filter;
use anyhow::Result;
use parking_lot::{Mutex, RwLock};
use rusqlite::{params, Connection};
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct VectorChunk {
    pub path: String,
    pub ext: String,
    pub path_lower: String,
    pub modality: String, // "text" | "visual_doc" | "image"
    pub snippet: String,
    pub vec: Vec<f32>,
}

#[derive(Debug, Clone)]
pub struct VectorHit {
    pub path: String,
    pub modality: String,
    pub snippet: String,
    pub score: f32,
}

#[derive(Debug, Clone)]
pub struct FileRecord {
    pub path: String,
    pub mtime: i64,
    pub size: u64,
    pub hash: String,
    pub file_type: String,
    pub preview_text: String,
}

pub struct VectorStore {
    conn: Mutex<Connection>,
    dim: usize,
    // Contiguous in-memory cache for sub-10ms cosine scan across 100k+ chunks
    chunks: RwLock<Vec<VectorChunk>>,
    file_hashes: RwLock<HashMap<String, (i64, u64, String)>>,
}

impl VectorStore {
    pub fn open(db_path: &Path, dim: usize) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(db_path)?;
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            CREATE TABLE IF NOT EXISTS files (
                path TEXT PRIMARY KEY,
                mtime INTEGER NOT NULL,
                size INTEGER NOT NULL,
                hash TEXT NOT NULL,
                file_type TEXT NOT NULL,
                preview_text TEXT NOT NULL,
                indexed_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS vectors (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                path TEXT NOT NULL,
                chunk_idx INTEGER NOT NULL,
                modality TEXT NOT NULL,
                snippet TEXT NOT NULL,
                scale REAL NOT NULL,
                vec_i8 BLOB NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_vectors_path ON vectors(path);
            ",
        )?;

        let store = Self {
            conn: Mutex::new(conn),
            dim,
            chunks: RwLock::new(Vec::new()),
            file_hashes: RwLock::new(HashMap::new()),
        };
        store.reload_memory_cache()?;
        Ok(store)
    }

    pub fn reload_memory_cache(&self) -> Result<()> {
        let conn = self.conn.lock();
        let mut hashes = HashMap::new();
        {
            let mut stmt = conn.prepare("SELECT path, mtime, size, hash FROM files")?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)? as u64,
                    r.get::<_, String>(3)?,
                ))
            })?;
            for row in rows.flatten() {
                hashes.insert(row.0, (row.1, row.2, row.3));
            }
        }

        let mut loaded = Vec::new();
        {
            let mut stmt =
                conn.prepare("SELECT path, modality, snippet, scale, vec_i8 FROM vectors")?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, f32>(3)?,
                    r.get::<_, Vec<u8>>(4)?,
                ))
            })?;
            for row in rows.flatten() {
                let (path, modality, snippet, scale, blob) = row;
                if blob.len() != self.dim {
                    continue;
                }
                let vec = dequantize_i8(&blob, scale);
                let ext = Path::new(&path)
                    .extension()
                    .map(|e| e.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                let path_lower = path.to_lowercase();
                loaded.push(VectorChunk {
                    path,
                    ext,
                    path_lower,
                    modality,
                    snippet,
                    vec,
                });
            }
        }

        *self.file_hashes.write() = hashes;
        *self.chunks.write() = loaded;
        Ok(())
    }

    pub fn is_file_up_to_date(&self, path: &str, mtime: i64, size: u64) -> bool {
        self.file_hashes
            .read()
            .get(path)
            .map(|(m, s, _)| *m == mtime && *s == size)
            .unwrap_or(false)
    }

    pub fn upsert_file_vectors(
        &self,
        record: &FileRecord,
        entries: Vec<(String, String, Vec<f32>)>, // (modality, snippet, normalized_vec)
    ) -> Result<()> {
        let now = chrono::Utc::now().timestamp();
        {
            let mut conn = self.conn.lock();
            let tx = conn.transaction()?;
            tx.execute(
                "INSERT INTO files(path, mtime, size, hash, file_type, preview_text, indexed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(path) DO UPDATE SET
                   mtime = excluded.mtime,
                   size = excluded.size,
                   hash = excluded.hash,
                   file_type = excluded.file_type,
                   preview_text = excluded.preview_text,
                   indexed_at = excluded.indexed_at",
                params![
                    record.path,
                    record.mtime,
                    record.size as i64,
                    record.hash,
                    record.file_type,
                    record.preview_text,
                    now
                ],
            )?;
            tx.execute("DELETE FROM vectors WHERE path = ?1", params![record.path])?;
            for (idx, (modality, snippet, vec)) in entries.iter().enumerate() {
                if vec.len() != self.dim {
                    continue;
                }
                let (blob, scale) = quantize_i8(vec);
                tx.execute(
                    "INSERT INTO vectors(path, chunk_idx, modality, snippet, scale, vec_i8)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![record.path, idx as i64, modality, snippet, scale, blob],
                )?;
            }
            tx.commit()?;
        }

        // Update in-memory cache immediately
        self.file_hashes
            .write()
            .insert(record.path.clone(), (record.mtime, record.size, record.hash.clone()));

        let ext = Path::new(&record.path)
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let path_lower = record.path.to_lowercase();

        let mut chunks = self.chunks.write();
        chunks.retain(|c| c.path != record.path);
        for (modality, snippet, vec) in entries {
            if vec.len() == self.dim {
                chunks.push(VectorChunk {
                    path: record.path.clone(),
                    ext: ext.clone(),
                    path_lower: path_lower.clone(),
                    modality,
                    snippet,
                    vec,
                });
            }
        }
        Ok(())
    }

    pub fn remove_file(&self, path: &str) -> Result<()> {
        {
            let conn = self.conn.lock();
            conn.execute("DELETE FROM vectors WHERE path = ?1", params![path])?;
            conn.execute("DELETE FROM files WHERE path = ?1", params![path])?;
        }
        self.file_hashes.write().remove(path);
        self.chunks.write().retain(|c| c.path != path);
        Ok(())
    }

    pub fn get_preview_text(&self, path: &str) -> Option<String> {
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT preview_text FROM files WHERE path = ?1",
            params![path],
            |r| r.get::<_, String>(0),
        )
        .ok()
    }

    pub fn stats(&self) -> (usize, usize) {
        (self.file_hashes.read().len(), self.chunks.read().len())
    }

    pub fn search(
        &self,
        query_vec: &[f32],
        type_filter: Option<&str>,
        limit: usize,
    ) -> Vec<VectorHit> {
        if query_vec.len() != self.dim {
            return Vec::new();
        }
        let chunks = self.chunks.read();
        // Keep best chunk per file path
        let mut best_by_path: HashMap<&str, (&VectorChunk, f32)> = HashMap::new();

        for chunk in chunks.iter() {
            if let Some(tf) = type_filter {
                if !matches_type_filter(&chunk.ext, &chunk.path_lower, tf) {
                    continue;
                }
            }
            let score = dot_product(query_vec, &chunk.vec);
            match best_by_path.get_mut(chunk.path.as_str()) {
                Some(entry) => {
                    if score > entry.1 {
                        *entry = (chunk, score);
                    }
                }
                None => {
                    best_by_path.insert(chunk.path.as_str(), (chunk, score));
                }
            }
        }

        let mut results: Vec<VectorHit> = best_by_path
            .into_values()
            .filter(|(_, score)| *score > 0.12)
            .map(|(chunk, score)| VectorHit {
                path: chunk.path.clone(),
                modality: chunk.modality.clone(),
                snippet: chunk.snippet.clone(),
                score,
            })
            .collect();

        results.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
        results.truncate(limit);
        results
    }
}

fn dot_product(a: &[f32], b: &[f32]) -> f32 {
    let mut sum = 0.0f32;
    for (x, y) in a.iter().zip(b.iter()) {
        sum += x * y;
    }
    sum
}

fn quantize_i8(vec: &[f32]) -> (Vec<u8>, f32) {
    let max_abs = vec
        .iter()
        .fold(0.0f32, |acc, &x| acc.max(x.abs()))
        .max(1e-6);
    let scale = max_abs / 127.0;
    let inv = 127.0 / max_abs;
    let bytes: Vec<u8> = vec
        .iter()
        .map(|&x| (x * inv).round().clamp(-127.0, 127.0) as i8 as u8)
        .collect();
    (bytes, scale)
}

fn dequantize_i8(blob: &[u8], scale: f32) -> Vec<f32> {
    let mut out: Vec<f32> = blob.iter().map(|&b| (b as i8 as f32) * scale).collect();
    // Re-normalize to unit length so dot product equals exact cosine similarity
    let norm: f32 = out.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 1e-6 {
        for x in &mut out {
            *x /= norm;
        }
    }
    out
}
