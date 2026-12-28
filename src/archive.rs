//! FlyingShine PackOnly / PackPlus (.pd) container reader.
//!
//! Header layout:
//! - 0x00: 8-byte magic (`PackOnly` or `PackPlus`), zero padded to 0x2c
//! - 0x2c: u32 entry count
//! - 0x30: u32 index offset
//! - 0x34: payload start
//!
//! Each 0x30-byte index entry is name[0x24], a big-endian mask, stored offset
//! and stored size. Actual offset/size are each stored value minus mask.
//! PackPlus payload bytes are XORed with the fixed key 0x0a.
pub(crate) mod vfs;

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Clone, Copy, Debug)]
struct Entry {
    offset: usize,
    size: usize,
    xor: bool,
}

enum Source<F> {
    File { file: Mutex<F>, len: usize },
    Empty,
}

pub struct PdArchive<F = File> {
    source: Source<F>,
    entries: BTreeMap<String, Entry>,
    display_names: Vec<String>,
}

fn parse_header(header: &[u8], len: usize) -> Result<(bool, usize, usize), String> {
    if header.len() < 0x34 || len < 0x34 {
        return Err("pack header truncated".into());
    }
    let xor = match &header[0..8] {
        b"PackOnly" => false,
        b"PackPlus" => true,
        _ => return Err("not a PackOnly/PackPlus container".into()),
    };
    let count = u32::from_le_bytes(header[0x2c..0x30].try_into().unwrap()) as usize;
    let index = u32::from_le_bytes(header[0x30..0x34].try_into().unwrap()) as usize;
    if count > 1_000_000 || index < 0x34 || index > len {
        return Err("pack index out of bounds".into());
    }
    Ok((xor, count, index))
}

fn parse_index(raw_index: &[u8], count: usize, len: usize, xor: bool) -> Result<Vec<(String, Entry)>, String> {
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let raw = &raw_index[i * 0x30..(i + 1) * 0x30];
        let name_end = raw[..0x24].iter().position(|&b| b == 0).unwrap_or(0x24);
        let name = String::from_utf8_lossy(&raw[..name_end]).into_owned();
        let raw_mask = u32::from_be_bytes(raw[0x24..0x28].try_into().unwrap()) & 0xff;
        let mask_signed = raw_mask as u8 as i8;
        let stored_offset = u32::from_le_bytes(raw[0x28..0x2c].try_into().unwrap()) as i32 as i64;
        let stored_size = u32::from_le_bytes(raw[0x2c..0x30].try_into().unwrap()) as i32 as i64;
        let actual_offset = stored_offset - i64::from(mask_signed);
        let actual_size = stored_size - i64::from(mask_signed);
        if actual_offset < 0 || actual_size < 0 {
            continue;
        }
        let offset = actual_offset as usize;
        let size = actual_size as usize;
        if offset < 0x34 || offset.checked_add(size).is_none_or(|e| e > len) {
            continue;
        }
        out.push((
            name.clone(),
            Entry {
                offset,
                size,
                xor,
            },
        ));
    }
    Ok(out)
}

impl PdArchive {
    pub fn empty() -> Self {
        Self {
            source: Source::Empty,
            entries: BTreeMap::new(),
            display_names: Vec::new(),
        }
    }

    pub fn open_in_dir(dir: &Path, name: &str) -> Result<Self, String> {
        let path = find_case_insensitive(dir, name).unwrap_or_else(|| dir.join(name));
        Self::open(&path)
    }

    pub fn open_optional(dir: &Path, name: &str) -> Self {
        Self::open_in_dir(dir, name).unwrap_or_else(|_| Self::empty())
    }
    pub fn open(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
        let len = file
            .metadata()
            .map_err(|e| format!("metadata {}: {e}", path.display()))?
            .len();
        Self::from_reader(file, len).map_err(|e| format!("read {}: {e}", path.display()))
    }
}

impl<F: Read + Seek> PdArchive<F> {
    fn from_reader(mut file: F, length: u64) -> Result<Self, String> {
        let len = usize::try_from(length).map_err(|_| "pack length overflow")?;
        let mut header = [0u8; 0x34];
        file.read_exact(&mut header).map_err(|e| e.to_string())?;
        let (xor, count, index) = parse_header(&header, len)?;
        let index_bytes = count.checked_mul(0x30).ok_or("index overflow")?;
        if index.checked_add(index_bytes).is_none_or(|e| e > len) {
            return Err("pack index out of bounds".into());
        }
        let mut raw_index = vec![0u8; index_bytes];
        file.seek(SeekFrom::Start(index as u64))
            .map_err(|e| format!("seek: {e}"))?;
        file.read_exact(&mut raw_index)
            .map_err(|e| format!("read index: {e}"))?;
        let parsed = parse_index(&raw_index, count, len, xor)?;
        let mut entries = BTreeMap::new();
        let mut display_names = Vec::with_capacity(parsed.len());
        for (name, entry) in parsed {
            display_names.push(name.clone());
            entries.insert(name.to_ascii_lowercase(), entry);
        }
        Ok(Self {
            source: Source::File {
                file: Mutex::new(file),
                len,
            },
            entries,
            display_names,
        })
    }


    pub fn names(&self) -> &[String] {
        &self.display_names
    }

    pub fn contains(&self, name: &str) -> bool {
        self.find_key(name).is_some()
    }

    fn find_key(&self, name: &str) -> Option<String> {
        let lower = name.to_ascii_lowercase();
        if self.entries.contains_key(&lower) {
            return Some(lower);
        }
        for ext in [".png", ".ogg", ".dsf"] {
            let key = format!("{lower}{ext}");
            if self.entries.contains_key(&key) {
                return Some(key);
            }
        }
        None
    }

    pub fn get(&self, name: &str) -> Option<Vec<u8>> {
        let key = self.find_key(name)?;
        self.read_entry(self.entries.get(&key)?)
    }

    pub fn get_exact(&self, name: &str) -> Option<Vec<u8>> {
        let key = name.to_ascii_lowercase();
        self.read_entry(self.entries.get(&key)?)
    }

    fn read_entry(&self, e: &Entry) -> Option<Vec<u8>> {
        let mut out = vec![0u8; e.size];
        self.read_into(e, 0, &mut out)?;
        Some(out)
    }

    fn read_into(&self, e: &Entry, offset: usize, out: &mut [u8]) -> Option<()> {
        let Source::File { file, len } = &self.source else {
            return None;
        };
        if e.offset.checked_add(e.size)? > *len {
            return None;
        }
        if offset.checked_add(out.len())? > e.size {
            return None;
        }
        {
            let mut f = file.lock().ok()?;
            f.seek(SeekFrom::Start((e.offset + offset) as u64)).ok()?;
            f.read_exact(out).ok()?;
        }
        if e.xor {
            // PackPlus encrypts the payload with the fixed header key 0x0a.
            for b in out {
                *b ^= 0x0a;
            }
        }
        Some(())
    }

    pub fn get_bytes(&self, name: &str) -> Option<Vec<u8>> {
        self.get(name)
    }

    pub fn get_text(&self, name: &str, encoding: Option<&str>) -> Option<String> {
        let bytes = self.get(name)?;
        Some(decode_text(&bytes, encoding))
    }
}

pub fn find_case_insensitive(dir: &Path, name: &str) -> Option<PathBuf> {
    let direct = dir.join(name);
    if direct.is_file() {
        return Some(direct);
    }
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(name))
        {
            let path = entry.path();
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

pub fn decode_text(bytes: &[u8], encoding: Option<&str>) -> String {
    match encoding {
        Some("gbk") | Some("gb2312") => return decode_with(encoding_rs::GBK, bytes),
        Some("sjis") | Some("cp932") | Some("shift_jis") => {
            return decode_with(encoding_rs::SHIFT_JIS, bytes)
        }
        _ => {}
    }
    let gbk = decode_with(encoding_rs::GBK, bytes);
    let sjis = decode_with(encoding_rs::SHIFT_JIS, bytes);
    let score = |s: &str| {
        let bad = s.chars().filter(|&c| c == '\u{FFFD}').count() as i64 * 4;
        let kana = s
            .chars()
            .filter(|&c| ('\u{3040}'..='\u{30ff}').contains(&c))
            .count() as i64;
        let cjk = s
            .chars()
            .filter(|&c| ('\u{4e00}'..='\u{9fff}').contains(&c))
            .count() as i64;
        bad - kana - cjk / 4
    };
    if score(&sjis) < score(&gbk) { sjis } else { gbk }
}

fn decode_with(enc: &'static encoding_rs::Encoding, bytes: &[u8]) -> String {
    let (text, _, _) = enc.decode(bytes);
    text.into_owned()
}

pub fn decode_png(bytes: &[u8]) -> Result<image::RgbaImage, String> {
    image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
        .map(|img| img.to_rgba8())
        .map_err(|e| format!("png decode: {e}"))
}
