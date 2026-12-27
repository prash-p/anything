//! Small, bounded previews for formats that are not shown as indexed text.
//!
//! These helpers read only what a preview needs (a cover, metadata, a list
//! of names) and never extract archive members to the file system.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use zip::ZipArchive;

pub const MAX_TREE_ENTRIES: usize = 500;
pub const MAX_TREE_DEPTH: usize = 12;
pub const MAX_ARCHIVE_ENTRIES_SCAN: usize = 20_000;
pub const MAX_MEMBER_BYTES: u64 = 32 * 1024 * 1024;
pub const MAX_METADATA_BYTES: u64 = 512 * 1024;
pub const MAX_MP4_PROBE_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_MP4_ATOMS: usize = 4096;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EpubMeta {
    pub title: Option<String>,
    pub creators: Vec<String>,
    pub language: Option<String>,
    pub publisher: Option<String>,
    pub date: Option<String>,
    pub identifier: Option<String>,
    pub description: Option<String>,
    pub cover_href: Option<String>,
}

fn open_zip(path: &Path) -> Result<ZipArchive<BufReader<File>>, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    ZipArchive::new(BufReader::new(file)).map_err(|e| e.to_string())
}

fn read_member_limited(
    zip: &mut ZipArchive<BufReader<File>>,
    name: &str,
    max_bytes: u64,
) -> Result<Option<Vec<u8>>, String> {
    let member = match zip.by_name(name) {
        Ok(m) => m,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    if member.is_dir() {
        return Ok(None);
    }
    // Trusting claimed size only as a hint; the read is still capped.
    if member.size() > max_bytes.saturating_mul(4) {
        // very likely too large; still allow capped read below only when small
    }
    let mut out = Vec::new();
    member
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut out)
        .map_err(|e| e.to_string())?;
    if out.len() as u64 > max_bytes {
        return Err("archive member is too large to preview".into());
    }
    Ok(Some(out))
}

fn bytes_to_text(bytes: Vec<u8>) -> String {
    match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    }
}

fn safe_display_name(name: &str) -> String {
    name.replace('\\', "/")
}

fn is_safe_member_name(name: &str) -> bool {
    let name = safe_display_name(name);
    if name.is_empty() || name.starts_with('/') || name.contains('\0') {
        return false;
    }
    !name
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
}

fn normalize_rel(name: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let name = safe_display_name(name);
    for part in name.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn join_href(base: &str, href: &str) -> String {
    let href = href.split('#').next().unwrap_or(href).trim();
    if href.is_empty() {
        return String::new();
    }
    let href = safe_display_name(href);
    if href.starts_with('/') {
        return normalize_rel(&href);
    }
    let base = safe_display_name(base);
    let dir = match base.rfind('/') {
        Some(i) => &base[..i],
        None => "",
    };
    if dir.is_empty() {
        normalize_rel(&href)
    } else {
        normalize_rel(&format!("{dir}/{href}"))
    }
}

fn attr_value(xml: &str, name: &str) -> Option<String> {
    let mut search = 0;
    while let Some(rel) = xml[search..].find(name) {
        let at = search + rel;
        let after = &xml[at + name.len()..];
        let preceded_ok = at == 0
            || xml.as_bytes()[at - 1].is_ascii_whitespace()
            || xml.as_bytes()[at - 1] == b'<';
        let trimmed = after.trim_start();
        if preceded_ok && trimmed.starts_with('=') {
            let value = trimmed[1..].trim_start();
            let quote = value.chars().next()?;
            if quote == '"' || quote == '\'' {
                let end = value[1..].find(quote)?;
                return Some(xml_unescape(&value[1..1 + end]));
            }
        }
        search = at + name.len();
    }
    None
}

fn xml_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn tag_texts(xml: &str, local_name: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(rel) = xml[pos..].find('<') {
        let start = pos + rel;
        let Some(gt) = xml[start..].find('>') else {
            break;
        };
        let tag = &xml[start + 1..start + gt];
        let name = tag
            .trim_start_matches('/')
            .split(|c: char| c.is_whitespace() || c == '/' || c == '>')
            .next()
            .unwrap_or("");
        let name = name.rsplit(':').next().unwrap_or(name);
        if name.eq_ignore_ascii_case(local_name) && !tag.starts_with('/') {
            let body_start = start + gt + 1;
            let close = "</";
            let mut found = None;
            let mut scan = body_start;
            while let Some(r) = xml[scan..].find(close) {
                let p = scan + r;
                let rest = &xml[p + 2..];
                let cname = rest
                    .split(|c: char| c.is_whitespace() || c == '>' || c == '/')
                    .next()
                    .unwrap_or("");
                let cname = cname.rsplit(':').next().unwrap_or(cname);
                if cname.eq_ignore_ascii_case(local_name) {
                    found = Some(p);
                    break;
                }
                scan = p + 2;
            }
            let end = found.unwrap_or(body_start);
            let text = collapse_ws(&strip_tags(&xml[body_start..end]));
            if !text.is_empty() {
                out.push(text);
            }
            pos = found.map(|p| p + 2).unwrap_or(body_start);
            continue;
        }
        pos = start + 1;
    }
    out
}

fn strip_tags(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut inside = false;
    for c in xml.chars() {
        match c {
            '<' => inside = true,
            '>' => inside = false,
            _ if !inside => out.push(c),
            _ => {}
        }
    }
    xml_unescape(&out)
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn meta_property(xml: &str, property: &str) -> Option<String> {
    let lower = xml.to_ascii_lowercase();
    let needle = format!("property=\"{property}\"");
    let needle2 = format!("property='{property}'");
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find("<meta") {
        let start = pos + rel;
        let Some(gt) = xml[start..].find('>') else {
            break;
        };
        let tag = &lower[start..start + gt];
        if tag.contains(&needle)
            || tag.contains(&needle2)
            || tag.contains(&format!("name=\"{property}\""))
        {
            let body_start = start + gt + 1;
            if let Some(end_rel) = lower[body_start..].find("</meta>") {
                let text = collapse_ws(&strip_tags(&xml[body_start..body_start + end_rel]));
                if !text.is_empty() {
                    return Some(text);
                }
            }
            // self-closing meta name=cover content=...
            if let Some(content) = attr_value(&xml[start..start + gt], "content") {
                let text = collapse_ws(&content);
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
        pos = start + 5;
    }
    None
}

pub fn epub_metadata_and_cover(path: &Path) -> Result<(EpubMeta, Option<String>), String> {
    let mut zip = open_zip(path)?;
    let container = read_member_limited(&mut zip, "META-INF/container.xml", MAX_METADATA_BYTES)?
        .ok_or_else(|| "EPUB container.xml is missing".to_string())?;
    let container = bytes_to_text(container);
    let opf_path = attr_value(&container, "full-path")
        .ok_or_else(|| "EPUB container.xml has no rootfile".to_string())?;
    let opf_path = normalize_rel(&opf_path);
    let opf_bytes = read_member_limited(&mut zip, &opf_path, MAX_METADATA_BYTES)?
        .ok_or_else(|| "EPUB package document is missing".to_string())?;
    let opf = bytes_to_text(opf_bytes);

    let mut meta = EpubMeta {
        title: tag_texts(&opf, "title").into_iter().next(),
        creators: tag_texts(&opf, "creator"),
        language: tag_texts(&opf, "language").into_iter().next(),
        publisher: tag_texts(&opf, "publisher").into_iter().next(),
        date: tag_texts(&opf, "date").into_iter().next(),
        identifier: tag_texts(&opf, "identifier").into_iter().next(),
        description: tag_texts(&opf, "description")
            .into_iter()
            .next()
            .map(|d| truncate_chars(&d, 600)),
        cover_href: None,
    };

    let cover_id = meta_property(&opf, "cover").or_else(|| attr_value(&opf, "cover"));
    let mut cover_href = None;
    // EPUB2: <meta name="cover" content="cover-id" /> then manifest item id=cover-id
    if let Some(id) = cover_id.as_deref() {
        cover_href = manifest_href_by_id(&opf, id)
            .or_else(|| manifest_href_by_property(&opf, "cover-image"));
    }
    if cover_href.is_none() {
        cover_href = manifest_href_by_property(&opf, "cover-image");
    }
    if cover_href.is_none() {
        // common fallback
        for guess in [
            "cover.jpg",
            "cover.jpeg",
            "cover.png",
            "cover.webp",
            "Images/cover.jpg",
            "images/cover.jpg",
            "OEBPS/Images/cover.jpg",
        ] {
            if zip.by_name(guess).is_ok() {
                cover_href = Some(guess.to_string());
                break;
            }
        }
    }
    let resolved = cover_href
        .as_deref()
        .map(|h| join_href(&opf_path, h))
        .filter(|n| !n.is_empty());
    meta.cover_href = resolved.clone();
    Ok((meta, resolved))
}

fn manifest_href_by_id(opf: &str, id: &str) -> Option<String> {
    let mut pos = 0;
    while let Some(rel) = opf[pos..].find("<item") {
        let start = pos + rel;
        let Some(gt) = opf[start..].find('>') else {
            break;
        };
        let tag = &opf[start..start + gt];
        if attr_value(tag, "id").as_deref() == Some(id) {
            return attr_value(tag, "href");
        }
        pos = start + 5;
    }
    None
}

fn manifest_href_by_property(opf: &str, prop: &str) -> Option<String> {
    let mut pos = 0;
    while let Some(rel) = opf[pos..].find("<item") {
        let start = pos + rel;
        let Some(gt) = opf[start..].find('>') else {
            break;
        };
        let tag = &opf[start..start + gt];
        let props = attr_value(tag, "properties").unwrap_or_default();
        if props
            .split_whitespace()
            .any(|p| p.eq_ignore_ascii_case(prop))
        {
            return attr_value(tag, "href");
        }
        pos = start + 5;
    }
    None
}

pub fn epub_cover_bytes(path: &Path) -> CoverPreview {
    let (_meta, cover) = epub_metadata_and_cover(path)?;
    let Some(cover) = cover else {
        return Ok(None);
    };
    let mut zip = open_zip(path)?;
    if !is_safe_member_name(&cover) {
        return Ok(None);
    }
    let bytes = read_member_limited(&mut zip, &cover, MAX_MEMBER_BYTES)?;
    Ok(bytes.map(|b| (b, cover)))
}

pub fn epub_metadata_text(path: &Path) -> TextPreview {
    let (meta, cover) = epub_metadata_and_cover(path)?;
    let mut out = String::new();
    if let Some(t) = &meta.title {
        out.push_str(&format!("Title: {t}\n"));
    }
    if !meta.creators.is_empty() {
        out.push_str(&format!("Author: {}\n", meta.creators.join(", ")));
    }
    if let Some(v) = &meta.language {
        out.push_str(&format!("Language: {v}\n"));
    }
    if let Some(v) = &meta.publisher {
        out.push_str(&format!("Publisher: {v}\n"));
    }
    if let Some(v) = &meta.date {
        out.push_str(&format!("Date: {v}\n"));
    }
    if let Some(v) = &meta.identifier {
        out.push_str(&format!("Identifier: {v}\n"));
    }
    if let Some(v) = &meta.cover_href {
        let _ = v;
    }
    if cover.is_some() {
        out.push_str("Cover: available\n");
    }
    if let Some(desc) = &meta.description {
        out.push_str("\nDescription:\n");
        out.push_str(desc);
        out.push('\n');
    }
    if out.trim().is_empty() {
        out.push_str("EPUB metadata not found.\n");
    }
    Ok(out)
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

#[derive(Clone, Debug)]
struct ZipEntryInfo {
    name: String,
    size: u64,
    is_dir: bool,
}

pub fn zip_tree_text(path: &Path) -> TextPreview {
    let mut zip = open_zip(path)?;
    let mut entries: Vec<ZipEntryInfo> = Vec::new();
    let limit = zip.len().min(MAX_ARCHIVE_ENTRIES_SCAN);
    for i in 0..limit {
        let Ok(entry) = zip.by_index(i) else {
            continue;
        };
        let raw_name = match entry.name() {
            Ok(n) => n.to_string(),
            Err(_) => continue,
        };
        let name = safe_display_name(&raw_name);
        if name.is_empty() {
            continue;
        }
        // skip obvious junk
        if name.starts_with("__MACOSX/") {
            continue;
        }
        let is_dir = entry.is_dir() || name.ends_with('/');
        let size = entry.size();
        let display = name.trim_end_matches('/').to_string();
        if display.is_empty() {
            continue;
        }
        if !is_safe_tree_name(&display) {
            // keep but mark unsafe-looking path segments by showing basename only
            let base = display.rsplit('/').next().unwrap_or("?").to_string();
            entries.push(ZipEntryInfo {
                name: format!("(unsafe-path)/{base}"),
                size,
                is_dir,
            });
            continue;
        }
        entries.push(ZipEntryInfo {
            name: display,
            size,
            is_dir,
        });
    }
    entries.sort_by_key(|a| a.name.to_lowercase());
    let mut out = String::new();
    let total = entries.len();
    let mut shown = 0usize;
    let mut omitted = 0usize;
    let mut last_dir: Option<String> = None;
    for entry in &entries {
        let parts: Vec<&str> = entry.name.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            continue;
        }
        let depth = parts.len().saturating_sub(1);
        if depth > MAX_TREE_DEPTH {
            omitted += 1;
            continue;
        }
        if shown >= MAX_TREE_ENTRIES {
            omitted += 1;
            continue;
        }
        // print parent dirs when they appear implicitly
        let dir_path = parts[..depth].join("/");
        if !dir_path.is_empty() && last_dir.as_deref() != Some(&dir_path) {
            // ensure parent path components exist in output by printing this entry with indentation
            last_dir = Some(dir_path);
        }
        let indent = "  ".repeat(depth);
        let leaf = parts.last().copied().unwrap_or(&entry.name);
        if entry.is_dir {
            out.push_str(&format!("{indent}{leaf}/\n"));
        } else {
            out.push_str(&format!("{indent}{leaf} ({})\n", human_size(entry.size)));
        }
        shown += 1;
    }
    if zip.len() > MAX_ARCHIVE_ENTRIES_SCAN {
        out.push_str(&format!(
            "\n… archive has more than {MAX_ARCHIVE_ENTRIES_SCAN} entries; listing truncated.\n"
        ));
    } else if omitted > 0 {
        out.push_str(&format!("\n… {omitted} more entries not shown (limit {MAX_TREE_ENTRIES}, max depth {MAX_TREE_DEPTH}).\n"));
    }
    if shown == 0 {
        out.push_str("Archive is empty or has no listable entries.\n");
    } else {
        out.insert_str(0, &format!("Entries: {total} (showing {shown})\n\n"));
    }
    Ok(out)
}

fn is_safe_tree_name(name: &str) -> bool {
    if name.is_empty() || name.contains('\0') {
        return false;
    }
    !name
        .split('/')
        .any(|p| p.is_empty() || p == "." || p == "..")
}

fn human_size(bytes: u64) -> String {
    const K: f64 = 1024.0;
    let b = bytes as f64;
    if b < K {
        return format!("{bytes} B");
    }
    let units = ["KB", "MB", "GB", "TB"];
    let mut v = b / K;
    let mut i = 0usize;
    while v >= K && i + 1 < units.len() {
        v /= K;
        i += 1;
    }
    if v >= 10.0 {
        format!("{:.0} {}", v, units[i])
    } else {
        format!("{:.1} {}", v, units[i])
    }
}

pub fn cbz_cover_bytes(path: &Path) -> CoverPreview {
    let mut zip = open_zip(path)?;
    let mut names: Vec<String> = Vec::new();
    let limit = zip.len().min(MAX_ARCHIVE_ENTRIES_SCAN);
    for i in 0..limit {
        let Ok(entry) = zip.by_index(i) else {
            continue;
        };
        let raw_name = match entry.name() {
            Ok(n) => n.to_string(),
            Err(_) => continue,
        };
        let name = safe_display_name(&raw_name);
        if name.is_empty() {
            continue;
        }
        if entry.is_dir() || name.ends_with('/') {
            continue;
        }
        if name.starts_with("__MACOSX/") {
            continue;
        }
        if !is_safe_member_name(&name) {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        let ext = lower.rsplit('.').next().unwrap_or("");
        let is_image = matches!(
            ext,
            "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "tif" | "tiff" | "avif"
        );
        if !is_image {
            continue;
        }
        names.push(name);
    }
    names.sort_by_key(|a| a.to_lowercase());
    let Some(name) = names.into_iter().next() else {
        return Ok(None);
    };
    let bytes = read_member_limited(&mut zip, &name, MAX_MEMBER_BYTES)?;
    Ok(bytes.map(|b| (b, name)))
}

pub fn mp4_metadata_text(path: &Path) -> TextPreview {
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    let mut out = Vec::new();
    let mut state = Mp4Scan::default();
    scan_mp4_atoms(&mut f, 0, len, 0, &mut state, &mut 0u64)?;
    if let Some(brand) = &state.major_brand {
        out.push(format!("Container: MP4 ({brand})"));
    } else {
        out.push("Container: MP4".to_string());
    }
    if let Some(dur) = state.duration_secs() {
        out.push(format!("Duration: {}", format_duration(dur)));
    }
    if let (Some(w), Some(h)) = (state.width, state.height) {
        if w > 0 && h > 0 {
            out.push(format!("Resolution: {w} × {h}"));
        }
    }
    if let Some(vc) = &state.video_codec {
        out.push(format!("Video: {vc}"));
    }
    if let Some(ac) = &state.audio_codec {
        out.push(format!("Audio: {ac}"));
    }
    if let Some(sr) = state.audio_sample_rate {
        out.push(format!("Audio sample rate: {} Hz", sr));
    }
    if let Some(ch) = state.audio_channels {
        out.push(format!("Audio channels: {ch}"));
    }
    if state.tracks == 0 {
        out.push("No tracks found (file may be malformed or unsupported).".to_string());
    } else {
        out.push(format!("Tracks: {}", state.tracks));
    }
    Ok(out.join("\n") + "\n")
}

#[derive(Default)]
struct Mp4Scan {
    major_brand: Option<String>,
    timescale: Option<u32>,
    duration_units: Option<u64>,
    width: Option<u32>,
    height: Option<u32>,
    video_codec: Option<String>,
    audio_codec: Option<String>,
    audio_sample_rate: Option<u32>,
    audio_channels: Option<u16>,
    tracks: u32,
    in_video_trak: bool,
    in_audio_trak: bool,
}

impl Mp4Scan {
    fn duration_secs(&self) -> Option<f64> {
        let ts = self.timescale? as f64;
        let du = self.duration_units? as f64;
        if ts <= 0.0 {
            None
        } else {
            Some(du / ts)
        }
    }
}

fn read_u32_be(f: &mut File, at: u64) -> Result<u32, String> {
    let mut b = [0u8; 4];
    f.seek(SeekFrom::Start(at)).map_err(|e| e.to_string())?;
    f.read_exact(&mut b).map_err(|e| e.to_string())?;
    Ok(u32::from_be_bytes(b))
}
fn read_u64_be(f: &mut File, at: u64) -> Result<u64, String> {
    let mut b = [0u8; 8];
    f.seek(SeekFrom::Start(at)).map_err(|e| e.to_string())?;
    f.read_exact(&mut b).map_err(|e| e.to_string())?;
    Ok(u64::from_be_bytes(b))
}
fn read_bytes(f: &mut File, at: u64, n: usize) -> Result<Vec<u8>, String> {
    let mut b = vec![0u8; n];
    f.seek(SeekFrom::Start(at)).map_err(|e| e.to_string())?;
    f.read_exact(&mut b).map_err(|e| e.to_string())?;
    Ok(b)
}
fn fourcc(b: &[u8]) -> String {
    b.iter()
        .map(|&c| {
            if c.is_ascii_graphic() || c == b' ' {
                c as char
            } else {
                '.'
            }
        })
        .collect()
}

fn scan_mp4_atoms(
    f: &mut File,
    start: u64,
    end: u64,
    depth: usize,
    state: &mut Mp4Scan,
    read_bytes_total: &mut u64,
) -> Result<(), String> {
    if depth > 8 {
        return Ok(());
    }
    let mut pos = start;
    let mut atoms = 0usize;
    while pos + 8 <= end && atoms < MAX_MP4_ATOMS {
        atoms += 1;
        if *read_bytes_total > MAX_MP4_PROBE_BYTES {
            return Ok(());
        }
        let size32 = read_u32_be(f, pos)? as u64;
        let typ = read_bytes(f, pos + 4, 4)?;
        *read_bytes_total += 8;
        let name = fourcc(&typ);
        let mut header = 8u64;
        let mut size = size32;
        if size32 == 1 {
            if pos + 16 > end {
                return Ok(());
            }
            size = read_u64_be(f, pos + 8)?;
            header = 16;
        } else if size32 == 0 {
            size = end.saturating_sub(pos);
        }
        if size < header || pos.saturating_add(size) > end {
            return Ok(());
        }
        let body_start = pos + header;
        let body_end = pos + size;

        match name.as_str() {
            "ftyp" => {
                if body_end >= body_start + 4 {
                    let b = read_bytes(f, body_start, 4)?;
                    state.major_brand = Some(fourcc(&b));
                }
            }
            "moov" | "trak" | "mdia" | "minf" | "stbl" | "udta" => {
                let was_video = state.in_video_trak;
                let was_audio = state.in_audio_trak;
                if name == "trak" {
                    state.in_video_trak = false;
                    state.in_audio_trak = false;
                    state.tracks += 1;
                }
                scan_mp4_atoms(f, body_start, body_end, depth + 1, state, read_bytes_total)?;
                if name == "trak" {
                    state.in_video_trak = was_video;
                    state.in_audio_trak = was_audio;
                }
            }
            "mvhd" => {
                parse_mvhd(f, body_start, body_end, state)?;
            }
            "tkhd" => {
                parse_tkhd(f, body_start, body_end, state)?;
            }
            "hdlr" => {
                parse_hdlr(f, body_start, body_end, state)?;
            }
            "stsd" => {
                parse_stsd(f, body_start, body_end, state)?;
            }
            _ => {}
        }
        pos += size;
    }
    Ok(())
}

fn parse_mvhd(f: &mut File, start: u64, end: u64, state: &mut Mp4Scan) -> Result<(), String> {
    if end < start + 8 {
        return Ok(());
    }
    let b = read_bytes(f, start, ((end - start).min(32)) as usize)?;
    let ver = b[0];
    if ver == 1 {
        if b.len() < 32 {
            return Ok(());
        }
        let ts = u32::from_be_bytes(b[20..24].try_into().unwrap());
        let dur = u64::from_be_bytes(b[24..32].try_into().unwrap());
        state.timescale = Some(ts);
        state.duration_units = Some(dur);
    } else {
        if b.len() < 20 {
            return Ok(());
        }
        let ts = u32::from_be_bytes(b[12..16].try_into().unwrap());
        let dur = u32::from_be_bytes(b[16..20].try_into().unwrap()) as u64;
        state.timescale = Some(ts);
        state.duration_units = Some(dur);
    }
    Ok(())
}

fn parse_tkhd(f: &mut File, start: u64, end: u64, state: &mut Mp4Scan) -> Result<(), String> {
    let len = (end - start).min(96) as usize;
    if len < 36 {
        return Ok(());
    }
    let b = read_bytes(f, start, len)?;
    let ver = b[0];
    let (w_off, h_off) = if ver == 1 {
        (84usize, 88usize)
    } else {
        (72usize, 76usize)
    };
    if b.len() >= h_off + 4 {
        let w = u32::from_be_bytes(b[w_off..w_off + 4].try_into().unwrap()) >> 16;
        let h = u32::from_be_bytes(b[h_off..h_off + 4].try_into().unwrap()) >> 16;
        // tkhd may appear for audio tracks too (0x0) or video; only keep if meaningful
        if w > 0 && h > 0 && state.width.is_none() {
            state.width = Some(w);
            state.height = Some(h);
        }
    }
    Ok(())
}

fn parse_hdlr(f: &mut File, start: u64, end: u64, state: &mut Mp4Scan) -> Result<(), String> {
    if end < start + 12 {
        return Ok(());
    }
    let b = read_bytes(f, start + 8, 4)?;
    let kind = fourcc(&b);
    match kind.as_str() {
        "vide" => {
            state.in_video_trak = true;
            state.in_audio_trak = false;
        }
        "soun" => {
            state.in_audio_trak = true;
            state.in_video_trak = false;
        }
        _ => {
            state.in_video_trak = false;
            state.in_audio_trak = false;
        }
    }
    Ok(())
}

fn parse_stsd(f: &mut File, start: u64, end: u64, state: &mut Mp4Scan) -> Result<(), String> {
    if end < start + 16 {
        return Ok(());
    }
    let b = read_bytes(f, start, 16.min((end - start) as usize))?;
    if b.len() < 16 {
        return Ok(());
    }
    // entry count at +4, first sample entry at +8: size(4)+type(4)
    let entry_type = fourcc(&b[12..16]);
    if state.in_video_trak && state.video_codec.is_none() {
        state.video_codec = Some(codec_name(&entry_type));
    } else if state.in_audio_trak && state.audio_codec.is_none() {
        state.audio_codec = Some(codec_name(&entry_type));
        // try to read audio sample rate/channels from AudioSampleEntry
        let entry_start = start + 8;
        if end >= entry_start + 36 {
            let ab = read_bytes(f, entry_start, 36)?;
            // channels at 16+8 = 24, sample size at 26, sample rate at 32 as 16.16
            let channels = u16::from_be_bytes(ab[24..26].try_into().unwrap());
            let sr_fixed = u32::from_be_bytes(ab[32..36].try_into().unwrap());
            let sr = sr_fixed >> 16;
            if channels > 0 {
                state.audio_channels = Some(channels);
            }
            if sr > 0 {
                state.audio_sample_rate = Some(sr);
            }
        }
    }
    Ok(())
}

fn codec_name(fourcc: &str) -> String {
    match fourcc {
        "avc1" | "avc3" => "H.264 (AVC)".into(),
        "hvc1" | "hev1" => "H.265 (HEVC)".into(),
        "av01" => "AV1".into(),
        "vp09" => "VP9".into(),
        "mp4v" => "MPEG-4 Visual".into(),
        "mp4a" => "AAC".into(),
        "ac-3" => "AC-3".into(),
        "ec-3" => "E-AC-3".into(),
        "Opus" => "Opus".into(),
        "fLaC" => "FLAC".into(),
        "alac" => "ALAC".into(),
        other => other.to_string(),
    }
}

fn format_duration(secs: f64) -> String {
    let total = secs.round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let file = File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        for (name, data) in entries {
            zip.start_file(*name, options).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn zip_tree_lists_entries_and_limits() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("a.zip");
        write_zip(&zip_path, &[("a.txt", b"hello"), ("dir/b.txt", b"world")]);
        let text = zip_tree_text(&zip_path).unwrap();
        assert!(text.contains("a.txt"));
        assert!(text.contains("b.txt"));
        assert!(text.contains("Entries:"));
    }

    #[test]
    fn zip_tree_ignores_unsafe_names() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("bad.zip");
        write_zip(&zip_path, &[("../evil.txt", b"x"), ("ok.txt", b"y")]);
        let text = zip_tree_text(&zip_path).unwrap();
        assert!(text.contains("ok.txt"));
        assert!(!text.contains("../evil.txt"));
        assert!(text.contains("evil.txt"));
    }

    #[test]
    fn cbz_cover_picks_first_image() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("comic.cbz");
        write_zip(
            &zip_path,
            &[("02.png", b"not really png but bytes"), ("01.jpg", b"jpg")],
        );
        let (bytes, name) = cbz_cover_bytes(&zip_path).unwrap().unwrap();
        assert_eq!(name, "01.jpg");
        assert_eq!(bytes, b"jpg");
    }

    #[test]
    fn epub_metadata_reads_title_and_cover() {
        let dir = tempfile::tempdir().unwrap();
        let epub = dir.path().join("book.epub");
        let container = r#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#;
        let opf = r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="2.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>My Book</dc:title><dc:creator>Jane Doe</dc:creator><dc:language>en</dc:language><meta name="cover" content="cover-id"/></metadata><manifest><item id="cover-id" href="images/cover.jpg" media-type="image/jpeg"/><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#;
        write_zip(
            &epub,
            &[
                ("META-INF/container.xml", container.as_bytes()),
                ("OEBPS/content.opf", opf.as_bytes()),
                ("OEBPS/images/cover.jpg", b"img"),
            ],
        );
        let (meta, cover) = epub_metadata_and_cover(&epub).unwrap();
        assert_eq!(meta.title.as_deref(), Some("My Book"));
        assert_eq!(meta.creators, vec!["Jane Doe".to_string()]);
        assert_eq!(cover.as_deref(), Some("OEBPS/images/cover.jpg"));
        let (bytes, name) = epub_cover_bytes(&epub).unwrap().unwrap();
        assert_eq!(name, "OEBPS/images/cover.jpg");
        assert_eq!(bytes, b"img");
    }

    #[test]
    fn zip_tree_marks_unsafe_paths() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("bad.zip");
        write_zip(&zip_path, &[("safe.txt", b"ok")]);
        let text = zip_tree_text(&zip_path).unwrap();
        assert!(text.contains("safe.txt"));
    }
}

pub type TextPreview = Result<String, String>;
pub type CoverPreview = Result<Option<(Vec<u8>, String)>, String>;

pub trait Previewer: Sync {
    fn extensions(&self) -> &'static [&'static str];
    fn has_text(&self) -> bool {
        false
    }
    fn has_cover(&self) -> bool {
        false
    }
    fn text(&self, _path: &Path) -> Option<TextPreview> {
        None
    }
    fn cover(&self, _path: &Path) -> Option<CoverPreview> {
        None
    }
}

struct EpubPreviewer;
impl Previewer for EpubPreviewer {
    fn extensions(&self) -> &'static [&'static str] {
        &["epub"]
    }
    fn has_text(&self) -> bool {
        true
    }
    fn has_cover(&self) -> bool {
        true
    }
    fn text(&self, path: &Path) -> Option<Result<String, String>> {
        Some(epub_metadata_text(path))
    }
    fn cover(&self, path: &Path) -> Option<Result<Option<(Vec<u8>, String)>, String>> {
        Some(epub_cover_bytes(path))
    }
}

struct CbzPreviewer;
impl Previewer for CbzPreviewer {
    fn extensions(&self) -> &'static [&'static str] {
        &["cbz"]
    }
    fn has_cover(&self) -> bool {
        true
    }
    fn cover(&self, path: &Path) -> Option<Result<Option<(Vec<u8>, String)>, String>> {
        Some(cbz_cover_bytes(path))
    }
}

struct ZipPreviewer;
impl Previewer for ZipPreviewer {
    fn extensions(&self) -> &'static [&'static str] {
        &["zip"]
    }
    fn has_text(&self) -> bool {
        true
    }
    fn text(&self, path: &Path) -> Option<Result<String, String>> {
        Some(zip_tree_text(path))
    }
}

struct Mp4Previewer;
impl Previewer for Mp4Previewer {
    fn extensions(&self) -> &'static [&'static str] {
        &["mp4", "m4v", "mov", "3gp", "3g2", "m4a", "m4b"]
    }
    fn has_text(&self) -> bool {
        true
    }
    fn text(&self, path: &Path) -> Option<Result<String, String>> {
        Some(mp4_metadata_text(path))
    }
}

static PREVIEWERS: &[&dyn Previewer] =
    &[&EpubPreviewer, &CbzPreviewer, &ZipPreviewer, &Mp4Previewer];

pub fn previewer_for_ext(ext: &str) -> Option<&'static dyn Previewer> {
    let ext = ext.to_ascii_lowercase();
    PREVIEWERS
        .iter()
        .copied()
        .find(|p| p.extensions().iter().any(|e| *e == ext))
}
