use anyhow::{anyhow, Result};
use calamine::{open_workbook_auto, Reader};
use image::imageops::FilterType;
use quick_xml::events::Event;
use quick_xml::Reader as XmlReader;
use std::io::{Cursor, Read};
use std::path::Path;

#[derive(Debug, Clone)]
pub struct ParsedDocument {
    pub file_type: String,
    pub text: String,
    pub ocr_text: String,
    /// PNG bytes of visual pages (for images, scanned PDFs, or chart/slide PDFs)
    pub visual_pages: Vec<VisualPage>,
}

#[derive(Debug, Clone)]
pub struct VisualPage {
    pub label: String,
    pub png_bytes: Vec<u8>,
}

pub fn classify_extension(ext: &str) -> &'static str {
    match ext {
        "docx" | "doc" | "rtf" => "word",
        "xlsx" | "xls" | "xlsb" | "ods" | "csv" => "excel",
        "pptx" | "ppt" => "ppt",
        "pdf" => "pdf",
        "png" | "jpg" | "jpeg" | "webp" | "bmp" => "image",
        "txt" | "md" | "markdown" | "log" | "json" | "yaml" | "yml" | "toml" | "xml" | "html"
        | "css" | "js" | "ts" | "tsx" | "jsx" | "rs" | "py" | "java" | "go" | "c" | "cpp"
        | "h" | "sql" | "sh" | "ps1" | "ini" | "conf" => "text",
        _ => "other",
    }
}

pub fn is_indexable_content_ext(ext: &str) -> bool {
    classify_extension(ext) != "other"
}

pub fn parse_file(
    path: &Path,
    enable_ocr: bool,
    max_pdf_visual_pages: usize,
) -> Result<ParsedDocument> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let file_type = classify_extension(&ext).to_string();

    match ext.as_str() {
        "docx" => {
            let text = parse_docx(path)?;
            Ok(ParsedDocument {
                file_type,
                text,
                ocr_text: String::new(),
                visual_pages: Vec::new(),
            })
        }
        "xlsx" | "xls" | "xlsb" | "ods" => {
            let text = parse_excel(path)?;
            Ok(ParsedDocument {
                file_type,
                text,
                ocr_text: String::new(),
                visual_pages: Vec::new(),
            })
        }
        "pptx" => {
            let text = parse_pptx(path)?;
            Ok(ParsedDocument {
                file_type,
                text,
                ocr_text: String::new(),
                visual_pages: Vec::new(),
            })
        }
        "pdf" => parse_pdf(path, enable_ocr, max_pdf_visual_pages),
        "png" | "jpg" | "jpeg" | "webp" | "bmp" => parse_image(path, enable_ocr),
        _ if file_type == "text" || ext == "csv" => {
            let text = parse_plain_text(path)?;
            Ok(ParsedDocument {
                file_type,
                text,
                ocr_text: String::new(),
                visual_pages: Vec::new(),
            })
        }
        _ => Ok(ParsedDocument {
            file_type,
            text: String::new(),
            ocr_text: String::new(),
            visual_pages: Vec::new(),
        }),
    }
}

fn parse_plain_text(path: &Path) -> Result<String> {
    let meta = std::fs::metadata(path)?;
    if meta.len() > 2 * 1024 * 1024 {
        let mut f = std::fs::File::open(path)?;
        let mut buf = vec![0u8; 256 * 1024];
        let n = f.read(&mut buf)?;
        buf.truncate(n);
        return Ok(String::from_utf8_lossy(&buf).into_owned());
    }
    let bytes = std::fs::read(path)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn parse_docx(path: &Path) -> Result<String> {
    let file = std::fs::File::open(path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    let mut out = String::new();

    let mut targets = Vec::new();
    for i in 0..archive.len() {
        if let Ok(entry) = archive.by_index(i) {
            let name = entry.name().to_string();
            if name == "word/document.xml"
                || (name.starts_with("word/header") && name.ends_with(".xml"))
                || (name.starts_with("word/footer") && name.ends_with(".xml"))
            {
                targets.push(name);
            }
        }
    }
    targets.sort();

    for name in targets {
        if let Ok(mut entry) = archive.by_name(&name) {
            let mut xml = String::new();
            if entry.read_to_string(&mut xml).is_ok() {
                extract_ooxml_text(&xml, &mut out);
                out.push('\n');
            }
        }
    }
    Ok(clean_whitespace(&out))
}

fn parse_pptx(path: &Path) -> Result<String> {
    let file = std::fs::File::open(path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    let mut slides: Vec<(u32, String)> = Vec::new();

    for i in 0..archive.len() {
        if let Ok(entry) = archive.by_index(i) {
            let name = entry.name().to_string();
            if name.starts_with("ppt/slides/slide") && name.ends_with(".xml") {
                let num = name
                    .trim_start_matches("ppt/slides/slide")
                    .trim_end_matches(".xml")
                    .parse::<u32>()
                    .unwrap_or(9999);
                slides.push((num, name));
            }
        }
    }
    slides.sort_by_key(|(n, _)| *n);

    let mut out = String::new();
    for (num, name) in slides {
        if let Ok(mut entry) = archive.by_name(&name) {
            let mut xml = String::new();
            if entry.read_to_string(&mut xml).is_ok() {
                let mut slide_text = String::new();
                extract_ooxml_text(&xml, &mut slide_text);
                let cleaned = clean_whitespace(&slide_text);
                if !cleaned.is_empty() {
                    out.push_str(&format!("[第{}页] {}\n", num, cleaned));
                }
            }
        }
    }
    Ok(out.trim().to_string())
}

fn extract_ooxml_text(xml: &str, out: &mut String) {
    let mut reader = XmlReader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut buf = Vec::new();
    let mut in_text_tag = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let local = e.local_name();
                let tag = local.as_ref();
                if tag == b"t" {
                    in_text_tag = true;
                } else if tag == b"p" || tag == b"tr" {
                    if !out.ends_with('\n') && !out.is_empty() {
                        out.push('\n');
                    }
                } else if tag == b"tc" {
                    if !out.ends_with(' ') && !out.ends_with('\n') && !out.is_empty() {
                        out.push(' ');
                    }
                }
            }
            Ok(Event::Empty(ref e)) => {
                let local = e.local_name();
                let tag = local.as_ref();
                if tag == b"br" || tag == b"cr" {
                    out.push('\n');
                } else if tag == b"tab" {
                    out.push('\t');
                }
            }
            Ok(Event::End(ref e)) => {
                let local = e.local_name();
                if local.as_ref() == b"t" {
                    in_text_tag = false;
                }
            }
            Ok(Event::Text(e)) if in_text_tag => {
                if let Ok(t) = e.unescape() {
                    out.push_str(&t);
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
}

fn parse_excel(path: &Path) -> Result<String> {
    let mut workbook = open_workbook_auto(path)?;
    let sheet_names = workbook.sheet_names().to_vec();
    let mut out = String::new();

    for name in sheet_names {
        if let Ok(range) = workbook.worksheet_range(&name) {
            out.push_str(&format!("[工作表: {}]\n", name));
            let mut row_count = 0usize;
            for row in range.rows() {
                let cells: Vec<String> = row
                    .iter()
                    .map(|c| c.to_string().trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                if !cells.is_empty() {
                    out.push_str(&cells.join(" | "));
                    out.push('\n');
                    row_count += 1;
                    if row_count >= 1000 || out.len() > 200_000 {
                        break;
                    }
                }
            }
        }
    }
    Ok(out.trim().to_string())
}

fn parse_pdf(path: &Path, enable_ocr: bool, max_visual_pages: usize) -> Result<ParsedDocument> {
    let mut extracted_text = String::new();
    if let Ok(doc) = lopdf::Document::load(path) {
        let pages = doc.get_pages();
        let mut page_nums: Vec<u32> = pages.keys().copied().collect();
        page_nums.sort();
        for p in page_nums.into_iter().take(60) {
            if let Ok(t) = doc.extract_text(&[p]) {
                let cleaned = clean_whitespace(&t);
                if !cleaned.is_empty() {
                    extracted_text.push_str(&format!("[P{}] {}\n", p, cleaned));
                }
            }
        }
    }

    let extracted_text = extracted_text.trim().to_string();
    let mut visual_pages = Vec::new();
    let mut ocr_text = String::new();

    // Render PDF pages natively via Windows.Data.Pdf so WeMM-Embedding-Omni can visually index
    // scanned PDFs, charts, tables, and complex slide layouts without needing pdfium.dll!
    let pages_to_render = if extracted_text.chars().count() < 120 {
        max_visual_pages.max(1)
    } else {
        // Even for text-based PDFs, render page 1 (and page 2 if present) for visual cover/chart retrieval
        max_visual_pages.min(2)
    };

    if pages_to_render > 0 {
        if let Ok(rendered) = render_pdf_pages_winrt(path, pages_to_render, 768) {
            for (idx, png_bytes) in rendered.into_iter().enumerate() {
                if enable_ocr && extracted_text.chars().count() < 120 {
                    if let Ok(o) = ocr_png_bytes_winrt(&png_bytes) {
                        let o = clean_whitespace(&o);
                        if !o.is_empty() {
                            ocr_text.push_str(&format!("[P{} OCR] {}\n", idx + 1, o));
                        }
                    }
                }
                visual_pages.push(VisualPage {
                    label: format!("PDF 第{}页", idx + 1),
                    png_bytes,
                });
            }
        }
    }

    Ok(ParsedDocument {
        file_type: "pdf".to_string(),
        text: extracted_text,
        ocr_text: ocr_text.trim().to_string(),
        visual_pages,
    })
}

fn parse_image(path: &Path, enable_ocr: bool) -> Result<ParsedDocument> {
    let png_bytes = load_and_resize_image_to_png(path, 768)?;
    let ocr_text = if enable_ocr {
        ocr_png_bytes_winrt(&png_bytes)
            .map(|s| clean_whitespace(&s))
            .unwrap_or_default()
    } else {
        String::new()
    };

    Ok(ParsedDocument {
        file_type: "image".to_string(),
        text: String::new(),
        ocr_text,
        visual_pages: vec![VisualPage {
            label: "图片内容".to_string(),
            png_bytes,
        }],
    })
}

pub fn load_and_resize_image_to_png(path: &Path, max_edge: u32) -> Result<Vec<u8>> {
    let img = image::open(path)?;
    let (w, h) = (img.width(), img.height());
    let resized = if w > max_edge || h > max_edge {
        img.resize(max_edge, max_edge, FilterType::CatmullRom)
    } else {
        img
    };
    let mut buf = Cursor::new(Vec::new());
    resized.write_to(&mut buf, image::ImageFormat::Png)?;
    Ok(buf.into_inner())
}

pub fn render_pdf_first_page_png(path: &Path, target_width: u32) -> Result<Vec<u8>> {
    let pages = render_pdf_pages_winrt(path, 1, target_width)?;
    pages
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("PDF 无可渲染页面"))
}

#[cfg(windows)]
fn render_pdf_pages_winrt(path: &Path, max_pages: usize, target_width: u32) -> Result<Vec<Vec<u8>>> {
    use windows::core::HSTRING;
    use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
    use windows::Graphics::Imaging::BitmapEncoder;
    use windows::Storage::StorageFile;
    use windows::Storage::Streams::{DataReader, InMemoryRandomAccessStream};

    let abs = std::fs::canonicalize(path)?;
    // Strip Win32 extended path prefix \\?\ which WinRT StorageFile rejects
    let path_str = abs
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_string();

    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(&path_str))?.get()?;
    let doc = PdfDocument::LoadFromFileAsync(&file)?.get()?;
    let count = (doc.PageCount()? as usize).min(max_pages);
    let mut results = Vec::with_capacity(count);

    for i in 0..count {
        let page = doc.GetPage(i as u32)?;
        let stream = InMemoryRandomAccessStream::new()?;
        let opts = PdfPageRenderOptions::new()?;
        opts.SetDestinationWidth(target_width)?;
        opts.SetBitmapEncoderId(BitmapEncoder::PngEncoderId()?)?;
        page.RenderWithOptionsToStreamAsync(&stream, &opts)?.get()?;

        let size = stream.Size()? as u32;
        if size == 0 {
            continue;
        }
        let input = stream.GetInputStreamAt(0)?;
        let reader = DataReader::CreateDataReader(&input)?;
        reader.LoadAsync(size)?.get()?;
        let mut bytes = vec![0u8; size as usize];
        reader.ReadBytes(&mut bytes)?;
        results.push(bytes);
    }
    Ok(results)
}

#[cfg(not(windows))]
fn render_pdf_pages_winrt(_path: &Path, _max_pages: usize, _target_width: u32) -> Result<Vec<Vec<u8>>> {
    Ok(Vec::new())
}

#[cfg(windows)]
fn ocr_png_bytes_winrt(png_bytes: &[u8]) -> Result<String> {
    use windows::core::HSTRING;
    use windows::Globalization::Language;
    use windows::Graphics::Imaging::BitmapDecoder;
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};

    let stream = InMemoryRandomAccessStream::new()?;
    let writer = DataWriter::CreateDataWriter(&stream.GetOutputStreamAt(0)?)?;
    writer.WriteBytes(png_bytes)?;
    writer.StoreAsync()?.get()?;
    writer.FlushAsync()?.get()?;

    let decoder = BitmapDecoder::CreateAsync(&stream)?.get()?;
    let bitmap = decoder.GetSoftwareBitmapAsync()?.get()?;

    // Prefer Simplified Chinese OCR pack if installed; fall back to user profile language
    let engine = Language::CreateLanguage(&HSTRING::from("zh-Hans-CN"))
        .ok()
        .and_then(|lang| OcrEngine::TryCreateFromLanguage(&lang).ok())
        .or_else(|| OcrEngine::TryCreateFromUserProfileLanguages().ok())
        .ok_or_else(|| anyhow!("Windows OCR 语言包不可用"))?;

    let result = engine.RecognizeAsync(&bitmap)?.get()?;
    Ok(result.Text()?.to_string())
}

#[cfg(not(windows))]
fn ocr_png_bytes_winrt(_png_bytes: &[u8]) -> Result<String> {
    Ok(String::new())
}

pub fn chunk_text(text: &str, max_chars: usize, overlap: usize, max_chunks: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    if chars.len() <= max_chars {
        return vec![text.to_string()];
    }
    let mut chunks = Vec::new();
    let step = max_chars.saturating_sub(overlap).max(1);
    let mut start = 0usize;
    while start < chars.len() && chunks.len() < max_chunks {
        let end = (start + max_chars).min(chars.len());
        let piece: String = chars[start..end].iter().collect();
        let trimmed = piece.trim();
        if !trimmed.is_empty() {
            chunks.push(trimmed.to_string());
        }
        if end == chars.len() {
            break;
        }
        start += step;
    }
    chunks
}

fn clean_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.chars() {
        if ch == '\r' {
            continue;
        }
        if ch == '\n' {
            if !out.ends_with('\n') && !out.is_empty() {
                out.push('\n');
            }
            prev_space = false;
        } else if ch.is_whitespace() {
            if !prev_space && !out.ends_with('\n') && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim().to_string()
}
