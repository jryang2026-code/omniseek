use crate::mft::FileEntry;
use anyhow::Result;
use parking_lot::{Mutex, RwLock};
use std::collections::HashMap;
use std::path::Path;
use tantivy::collector::TopDocs;
use tantivy::query::QueryParser;
use tantivy::schema::{
    Field, IndexRecordOption, Schema, TextFieldIndexing, TextOptions, Value, STORED, STRING,
};
use tantivy::tokenizer::{Token, TokenStream, Tokenizer};
use tantivy::{doc, Index, IndexReader, IndexWriter, ReloadPolicy, Term};

/// CJK-aware + ASCII lowercase tokenizer:
/// - Splits ASCII alphanumeric runs as lowercase tokens (so `ERR_0x8004`, `Q3`, `2026` match cleanly)
/// - Emits CJK unigrams AND bigrams (so Chinese phrases like "财务报销" match with high precision without needing a dictionary)
#[derive(Clone, Default)]
struct CjkTokenizer;

struct CjkTokenStream {
    tokens: Vec<Token>,
    index: usize,
}

impl TokenStream for CjkTokenStream {
    fn advance(&mut self) -> bool {
        if self.index < self.tokens.len() {
            self.index += 1;
            true
        } else {
            false
        }
    }

    fn token(&self) -> &Token {
        &self.tokens[self.index - 1]
    }

    fn token_mut(&mut self) -> &mut Token {
        &mut self.tokens[self.index - 1]
    }
}

fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0xF900..=0xFAFF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    )
}

impl Tokenizer for CjkTokenizer {
    type TokenStream<'a> = CjkTokenStream;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> Self::TokenStream<'a> {
        let mut tokens = Vec::new();
        let mut pos = 0usize;
        let chars: Vec<(usize, char)> = text.char_indices().collect();
        let mut i = 0usize;

        while i < chars.len() {
            let (byte_start, ch) = chars[i];
            if is_cjk(ch) {
                let byte_end = byte_start + ch.len_utf8();
                tokens.push(Token {
                    offset_from: byte_start,
                    offset_to: byte_end,
                    position: pos,
                    text: ch.to_string(),
                    position_length: 1,
                });
                if i + 1 < chars.len() && is_cjk(chars[i + 1].1) {
                    let (next_start, next_ch) = chars[i + 1];
                    let bigram_end = next_start + next_ch.len_utf8();
                    let mut bg = String::with_capacity(ch.len_utf8() + next_ch.len_utf8());
                    bg.push(ch);
                    bg.push(next_ch);
                    tokens.push(Token {
                        offset_from: byte_start,
                        offset_to: bigram_end,
                        position: pos,
                        text: bg,
                        position_length: 2,
                    });
                }
                pos += 1;
                i += 1;
            } else if ch.is_ascii_alphanumeric() {
                let start = byte_start;
                let mut word = String::new();
                while i < chars.len() && chars[i].1.is_ascii_alphanumeric() {
                    word.push(chars[i].1.to_ascii_lowercase());
                    i += 1;
                }
                let end = if i < chars.len() {
                    chars[i].0
                } else {
                    text.len()
                };
                if !word.is_empty() {
                    tokens.push(Token {
                        offset_from: start,
                        offset_to: end,
                        position: pos,
                        text: word,
                        position_length: 1,
                    });
                    pos += 1;
                }
            } else {
                i += 1;
            }
        }

        CjkTokenStream { tokens, index: 0 }
    }
}

#[derive(Debug, Clone)]
pub struct TextHit {
    pub path: String,
    pub score: f32,
    pub snippet: String,
    pub exact_match: bool,
}

#[derive(Debug, Clone)]
pub struct L0Entry {
    pub entry: FileEntry,
    pub filename_lower: String,
    pub path_lower: String,
}

pub struct HybridTextIndex {
    // L0: Everything-style in-memory filename & metadata store
    l0_files: RwLock<Vec<L0Entry>>,
    l0_lookup: RwLock<HashMap<String, usize>>,
    // L1: Tantivy full-text inverted index
    index: Index,
    reader: IndexReader,
    writer: Mutex<IndexWriter>,
    f_path: Field,
    f_filename: Field,
    f_ext: Field,
    f_content: Field,
}

impl HybridTextIndex {
    pub fn open(index_dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(index_dir)?;

        let mut schema_builder = Schema::builder();
        let cjk_indexing = TextFieldIndexing::default()
            .set_tokenizer("cjk")
            .set_index_option(IndexRecordOption::WithFreqsAndPositions);
        let cjk_text_stored = TextOptions::default()
            .set_indexing_options(cjk_indexing.clone())
            .set_stored();

        let f_path = schema_builder.add_text_field("path", STRING | STORED);
        let f_filename = schema_builder.add_text_field("filename", cjk_text_stored.clone());
        let f_ext = schema_builder.add_text_field("ext", STRING | STORED);
        let f_content = schema_builder.add_text_field("content", cjk_text_stored);
        let schema = schema_builder.build();

        let index = match Index::open_in_dir(index_dir) {
            Ok(idx) => idx,
            Err(_) => Index::create_in_dir(index_dir, schema)?,
        };
        index.tokenizers().register("cjk", CjkTokenizer);

        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        let writer = index.writer(32_000_000)?;

        Ok(Self {
            l0_files: RwLock::new(Vec::new()),
            l0_lookup: RwLock::new(HashMap::new()),
            index,
            reader,
            writer: Mutex::new(writer),
            f_path,
            f_filename,
            f_ext,
            f_content,
        })
    }

    pub fn replace_l0_files(&self, entries: Vec<FileEntry>) {
        let mut list = Vec::with_capacity(entries.len());
        let mut map = HashMap::with_capacity(entries.len());
        for (idx, entry) in entries.into_iter().enumerate() {
            let filename_lower = entry.filename.to_lowercase();
            let path_lower = entry.path.to_lowercase();
            map.insert(entry.path.clone(), idx);
            list.push(L0Entry {
                entry,
                filename_lower,
                path_lower,
            });
        }
        *self.l0_files.write() = list;
        *self.l0_lookup.write() = map;
    }

    pub fn upsert_l0_file(&self, entry: FileEntry) {
        let filename_lower = entry.filename.to_lowercase();
        let path_lower = entry.path.to_lowercase();
        let path_key = entry.path.clone();
        let mut files = self.l0_files.write();
        let mut map = self.l0_lookup.write();
        if let Some(&idx) = map.get(&path_key) {
            files[idx] = L0Entry {
                entry,
                filename_lower,
                path_lower,
            };
        } else {
            let idx = files.len();
            files.push(L0Entry {
                entry,
                filename_lower,
                path_lower,
            });
            map.insert(path_key, idx);
        }
    }

    pub fn remove_l0_file(&self, path: &str) {
        let mut map = self.l0_lookup.write();
        let mut files = self.l0_files.write();
        if let Some(idx) = map.remove(path) {
            let last_idx = files.len() - 1;
            files.swap_remove(idx);
            if idx < last_idx {
                let moved_path = files[idx].entry.path.clone();
                map.insert(moved_path, idx);
            }
        }
    }

    pub fn get_l0_meta(&self, path: &str) -> Option<FileEntry> {
        let map = self.l0_lookup.read();
        let &idx = map.get(path)?;
        self.l0_files.read().get(idx).map(|e| e.entry.clone())
    }

    pub fn l0_count(&self) -> usize {
        self.l0_files.read().len()
    }

    /// Sub-millisecond Everything-style filename & path filter.
    /// Supports space-separated terms and `ext:xlsx` syntax!
    pub fn search_l0(&self, query: &str, type_filter: Option<&str>, limit: usize) -> Vec<(FileEntry, f32)> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let mut ext_filter: Option<String> = None;
        let mut tokens: Vec<&str> = Vec::new();
        for part in q.split_whitespace() {
            if let Some(e) = part.strip_prefix("ext:") {
                if !e.is_empty() {
                    ext_filter = Some(e.trim_start_matches('.').to_string());
                }
            } else {
                tokens.push(part);
            }
        }

        let files = self.l0_files.read();
        let mut scored: Vec<(usize, f32)> = Vec::new();

        for (idx, item) in files.iter().enumerate() {
            if item.entry.is_dir && type_filter.is_some() {
                continue;
            }
            if let Some(ref ef) = ext_filter {
                if item.entry.ext != *ef {
                    continue;
                }
            }
            if let Some(tf) = type_filter {
                if !matches_type_filter(&item.entry.ext, &item.path_lower, tf) {
                    continue;
                }
            }
            if tokens.is_empty() {
                scored.push((idx, 1.0));
                if scored.len() >= limit * 4 {
                    break;
                }
                continue;
            }

            let mut all_match = true;
            let mut score = 0.0f32;
            for &tok in &tokens {
                if item.filename_lower == tok {
                    score += 10.0;
                } else if item.filename_lower.starts_with(tok) {
                    score += 6.0;
                } else if item.filename_lower.contains(tok) {
                    score += 4.0;
                } else if item.path_lower.contains(tok) {
                    score += 1.5;
                } else {
                    all_match = false;
                    break;
                }
            }
            if all_match {
                // Slightly prefer shorter filenames & more recently modified files
                let len_bonus = 1.0 / (1.0 + (item.filename_lower.len() as f32) * 0.02);
                scored.push((idx, score + len_bonus));
            }
        }

        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        scored
            .into_iter()
            .take(limit)
            .map(|(idx, sc)| (files[idx].entry.clone(), sc))
            .collect()
    }

    pub fn upsert_l1_doc(&self, path: &str, filename: &str, ext: &str, content: &str) -> Result<()> {
        let writer = self.writer.lock();
        writer.delete_term(Term::from_field_text(self.f_path, path));
        writer.add_document(doc!(
            self.f_path => path,
            self.f_filename => filename,
            self.f_ext => ext,
            self.f_content => content
        ))?;
        Ok(())
    }

    pub fn delete_l1_doc(&self, path: &str) {
        let writer = self.writer.lock();
        writer.delete_term(Term::from_field_text(self.f_path, path));
    }

    pub fn commit_l1(&self) -> Result<()> {
        {
            let mut writer = self.writer.lock();
            writer.commit()?;
        }
        self.reader.reload()?;
        Ok(())
    }

    /// L1 Tantivy BM25 full-text search (replaces AnyTXT exact keyword & OCR text search)
    pub fn search_l1(&self, query: &str, type_filter: Option<&str>, limit: usize) -> Vec<TextHit> {
        let cleaned = sanitize_query(query);
        if cleaned.is_empty() {
            return Vec::new();
        }
        let raw_trimmed = query
            .split_whitespace()
            .filter(|p| !p.to_lowercase().starts_with("ext:"))
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();

        let searcher = self.reader.searcher();

        // Try strict AND (conjunction) first for precision on exact IDs/phrases;
        // fall back to OR when natural-language queries have words not all literally present.
        let mut parser_and =
            QueryParser::for_index(&self.index, vec![self.f_filename, self.f_content]);
        parser_and.set_field_boost(self.f_filename, 2.5);
        parser_and.set_field_boost(self.f_content, 1.0);
        parser_and.set_conjunction_by_default();

        let mut top_docs = parser_and
            .parse_query(&cleaned)
            .ok()
            .and_then(|q| searcher.search(&q, &TopDocs::with_limit(limit * 3)).ok())
            .unwrap_or_default();

        if top_docs.is_empty() {
            let mut parser_or =
                QueryParser::for_index(&self.index, vec![self.f_filename, self.f_content]);
            parser_or.set_field_boost(self.f_filename, 2.5);
            parser_or.set_field_boost(self.f_content, 1.0);
            top_docs = parser_or
                .parse_query(&cleaned)
                .ok()
                .and_then(|q| searcher.search(&q, &TopDocs::with_limit(limit * 3)).ok())
                .unwrap_or_default();
        }

        let mut hits = Vec::new();
        for (score, doc_addr) in top_docs {
            let Ok(retrieved) = searcher.doc::<tantivy::TantivyDocument>(doc_addr) else {
                continue;
            };
            let path = retrieved
                .get_first(self.f_path)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let ext = retrieved
                .get_first(self.f_ext)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            if let Some(tf) = type_filter {
                if !matches_type_filter(&ext, &path.to_lowercase(), tf) {
                    continue;
                }
            }
            let content = retrieved
                .get_first(self.f_content)
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let exact_match = !raw_trimmed.is_empty()
                && (content.to_lowercase().contains(&raw_trimmed)
                    || path.to_lowercase().contains(&raw_trimmed));
            let snippet = extract_best_snippet(content, &cleaned, 140);
            hits.push(TextHit {
                path,
                score: if exact_match { score + 100.0 } else { score },
                snippet,
                exact_match,
            });
            if hits.len() >= limit {
                break;
            }
        }
        hits.sort_by(|a, b| {
            b.exact_match
                .cmp(&a.exact_match)
                .then_with(|| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal))
        });
        hits
    }
}

pub fn matches_type_filter(ext: &str, path_lower: &str, filter: &str) -> bool {
    match filter {
        "all" | "" => true,
        "word" => matches!(ext, "docx" | "doc" | "rtf"),
        "excel" => matches!(ext, "xlsx" | "xls" | "xlsb" | "ods" | "csv"),
        "ppt" => matches!(ext, "pptx" | "ppt"),
        "pdf" => ext == "pdf",
        "image" => matches!(ext, "png" | "jpg" | "jpeg" | "webp" | "bmp"),
        "wechat" => path_lower.contains("wechat") || path_lower.contains("xwechat"),
        "text" => crate::parser::classify_extension(ext) == "text",
        _ => true,
    }
}

fn sanitize_query(q: &str) -> String {
    let mut out = String::with_capacity(q.len());
    for part in q.split_whitespace() {
        if part.to_lowercase().starts_with("ext:") {
            continue;
        }
        for ch in part.chars() {
            if is_cjk(ch) || ch.is_ascii_alphanumeric() {
                out.push(ch);
            } else {
                out.push(' ');
            }
        }
        out.push(' ');
    }
    out.trim().to_string()
}

pub fn extract_best_snippet(content: &str, query: &str, max_chars: usize) -> String {
    if content.is_empty() {
        return String::new();
    }
    let content_lower = content.to_lowercase();
    let mut best_byte = 0usize;
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|s| s.to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    'outer: for term in &terms {
        if let Some(pos) = content_lower.find(term) {
            best_byte = pos;
            break 'outer;
        }
        // Try first 2 chars for CJK partial match
        let short: String = term.chars().take(2).collect();
        if short.chars().count() >= 2 {
            if let Some(pos) = content_lower.find(&short) {
                best_byte = pos;
                break 'outer;
            }
        }
    }

    // Align to char boundaries around best_byte
    let char_pos = content[..best_byte.min(content.len())].chars().count();
    let chars: Vec<char> = content.chars().collect();
    let start = char_pos.saturating_sub(32);
    let end = (start + max_chars).min(chars.len());
    let mut snippet: String = chars[start..end].iter().collect();
    snippet = snippet.replace('\n', " ");
    if start > 0 {
        snippet.insert_str(0, "…");
    }
    if end < chars.len() {
        snippet.push('…');
    }
    snippet
}
