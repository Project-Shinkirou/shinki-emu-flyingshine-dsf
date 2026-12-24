//! Original FlyingShine `global.dat`, `omake.dat` and `playerNNN.dat` save I/O.
//!
//! Record files are flat arrays of 0x28-byte records: type (u32), value (i32),
//! name (32-byte NUL-terminated ASCII). Player slot files are 0xc00 records
//! followed by a 0x10f98-byte snapshot of the original runtime state.
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

pub const RECORD_SIZE: usize = 0x28;
pub const MAX_RECORDS: usize = 0xc00;
pub const STATE_SIZE: usize = 0x10f98;
pub const PLAYER_SIZE: usize = MAX_RECORDS * RECORD_SIZE + STATE_SIZE;

const SCRIPT_STATE_OFF: usize = 0x80;
const STAGE_STATE_OFF: usize = 0x900;
const WINDOW_STATE_OFF: usize = 0x10e3c;
const WINDOW_STATE_SIZE: usize = 0x15c;
const LAYER_COUNT: usize = 7;
const LAYER_RECORD_SIZE: usize = 0x30;
const LAYER_RECORD_OFF: usize = 0x0c;

#[derive(Clone, Debug)]
pub struct Record {
    pub kind: u32,
    pub value: i32,
    pub name: String,
}

#[derive(Clone, Debug, Default)]
pub struct FrameState {
    pub cursor: u32,
    pub len: u32,
    pub line: u32,
}

#[derive(Clone, Debug, Default)]
pub struct LayerState {
    pub name: String,
    pub visible: bool,
    pub x: i32,
    pub y: i32,
}

pub struct PlayerFile {
    pub records: Vec<Record>,
    pub names: Vec<String>,
    pub callers: Vec<FrameState>,
    pub current_name: String,
    pub current: FrameState,
    pub window_style: u32,
    pub layers: Vec<LayerState>,
}

pub struct PlayerExport<'a> {
    pub records: &'a [Record],
    pub callers: &'a [(String, FrameState)],
    pub current_name: &'a str,
    pub current: FrameState,
    pub window_style: u32,
    pub layers: &'a [LayerState],
}

fn read_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}

fn read_i32(buf: &[u8], off: usize) -> i32 {
    i32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}

fn write_u32(buf: &mut [u8], off: usize, value: u32) {
    buf[off..off + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_i32(buf: &mut [u8], off: usize, value: i32) {
    buf[off..off + 4].copy_from_slice(&value.to_le_bytes());
}

fn c_string(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let raw = &buf[..end];
    // Original script/def names are ASCII. Keep valid UTF-8 lossily for any
    // user-created record without panicking on malformed bytes.
    String::from_utf8_lossy(raw).trim().to_string()
}

fn write_c_string(dst: &mut [u8], text: &str) {
    dst.fill(0);
    let bytes = text.as_bytes();
    let n = bytes.len().min(dst.len().saturating_sub(1));
    dst[..n].copy_from_slice(&bytes[..n]);
}

pub fn parse_records(bytes: &[u8]) -> Option<Vec<Record>> {
    if bytes.len() % RECORD_SIZE != 0 || bytes.len() / RECORD_SIZE > MAX_RECORDS {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / RECORD_SIZE);
    for chunk in bytes.chunks_exact(RECORD_SIZE) {
        let name = c_string(&chunk[8..40]);
        if name.is_empty() {
            continue;
        }
        out.push(Record {
            kind: read_u32(chunk, 0),
            value: read_i32(chunk, 4),
            name,
        });
    }
    Some(out)
}

pub fn serialize_records(records: &[Record]) -> Vec<u8> {
    let n = records.len().min(MAX_RECORDS);
    let mut out = vec![0u8; n * RECORD_SIZE];
    for (i, rec) in records.iter().take(n).enumerate() {
        let chunk = &mut out[i * RECORD_SIZE..(i + 1) * RECORD_SIZE];
        write_u32(chunk, 0, rec.kind);
        write_i32(chunk, 4, rec.value);
        write_c_string(&mut chunk[8..40], &rec.name);
    }
    out
}

pub fn read_record_file(path: &Path) -> Option<Vec<Record>> {
    let bytes = fs::read(path).ok()?;
    parse_records(&bytes)
}

/// Update known records in an existing original variable file while preserving
/// unrelated entries (notably the script-name cache in global.dat).
pub fn sync_record_file(path: &Path, kind: u32, updates: &[(String, i64)]) -> bool {
    let mut records = read_record_file(path).unwrap_or_default();
    for (name, value) in updates {
        let key = name.to_ascii_uppercase();
        if key.is_empty() || key.len() > 31 {
            continue;
        }
        if let Some(rec) = records.iter_mut().find(|r| r.name.eq_ignore_ascii_case(&key)) {
            rec.value = *value as i32;
            if rec.kind == 0 {
                rec.kind = kind;
            }
        } else if records.len() < MAX_RECORDS {
            records.push(Record {
                kind,
                value: *value as i32,
                name: key,
            });
        }
    }
    let bytes = serialize_records(&records);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    fs::write(path, bytes).is_ok()
}

pub fn file_mtime(path: &Path) -> Option<u64> {
    fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

pub fn is_recognized_player_file(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    parse_player(&bytes).is_some()
}

pub fn parse_player(bytes: &[u8]) -> Option<PlayerFile> {
    if bytes.len() != PLAYER_SIZE {
        return None;
    }
    let records = parse_records(&bytes[..MAX_RECORDS * RECORD_SIZE])?;
    let state = &bytes[MAX_RECORDS * RECORD_SIZE..];
    if state.len() != STATE_SIZE {
        return None;
    }
    let sub = &state[SCRIPT_STATE_OFF..SCRIPT_STATE_OFF + 0x880];
    let depth = read_u32(sub, 0x10) as usize;
    if depth >= 8 {
        return None;
    }
    let mut names = Vec::with_capacity(8);
    let names_base = 0x80;
    for i in 0..8 {
        let raw = &sub[names_base + i * 0x100..names_base + (i + 1) * 0x100];
        names.push(c_string(raw));
    }
    let current_name = names[depth].clone();
    if current_name.is_empty() {
        return None;
    }
    let mut callers = Vec::with_capacity(depth);
    for i in 0..depth {
        callers.push(FrameState {
            cursor: read_u32(sub, 0x20 + i * 4),
            len: read_u32(sub, 0x40 + i * 4),
            line: read_u32(sub, 0x60 + i * 4),
        });
    }
    let current = FrameState {
        cursor: read_u32(sub, 0x08),
        len: read_u32(sub, 0x0c),
        line: read_u32(sub, 0x14),
    };
    let stage = &state[STAGE_STATE_OFF..STAGE_STATE_OFF + 0x1053c];
    let window_style = read_u32(stage, 4);
    let window = &state[WINDOW_STATE_OFF..WINDOW_STATE_OFF + WINDOW_STATE_SIZE];
    let mut layers = Vec::with_capacity(LAYER_COUNT);
    for i in 0..LAYER_COUNT {
        let off = LAYER_RECORD_OFF + i * LAYER_RECORD_SIZE;
        if off + LAYER_RECORD_SIZE > window.len() {
            break;
        }
        let entry = &window[off..off + LAYER_RECORD_SIZE];
        let flag = read_u32(entry, 4) != 0;
        let name = c_string(&entry[0x10..0x30]);
        layers.push(LayerState {
            visible: flag && !name.is_empty(),
            name,
            x: read_i32(entry, 8),
            y: read_i32(entry, 0x0c),
        });
    }
    Some(PlayerFile {
        records,
        names,
        callers,
        current_name,
        current,
        window_style,
        layers,
    })
}

pub fn serialize_player(export: &PlayerExport<'_>) -> Vec<u8> {
    let mut out = vec![0u8; PLAYER_SIZE];
    let record_bytes = serialize_records(export.records);
    out[..record_bytes.len()].copy_from_slice(&record_bytes);
    let state = &mut out[MAX_RECORDS * RECORD_SIZE..];
    let sub = &mut state[SCRIPT_STATE_OFF..SCRIPT_STATE_OFF + 0x880];
    write_u32(sub, 0x00, 3); // story/runtime state
    write_u32(sub, 0x04, 1); // script active
    write_u32(sub, 0x08, export.current.cursor);
    write_u32(sub, 0x0c, export.current.len);
    write_u32(sub, 0x10, export.callers.len() as u32);
    write_u32(sub, 0x14, export.current.line);
    for (i, (name, frame)) in export.callers.iter().enumerate().take(8) {
        write_u32(sub, 0x20 + i * 4, frame.cursor);
        write_u32(sub, 0x40 + i * 4, frame.len);
        write_u32(sub, 0x60 + i * 4, frame.line);
        write_c_string(&mut sub[0x80 + i * 0x100..0x80 + (i + 1) * 0x100], name);
    }
    let depth = export.callers.len().min(7);
    write_c_string(
        &mut sub[0x80 + depth * 0x100..0x80 + (depth + 1) * 0x100],
        export.current_name,
    );
    let stage = &mut state[STAGE_STATE_OFF..STAGE_STATE_OFF + 0x1053c];
    write_u32(stage, 4, export.window_style.min(2));
    write_u32(stage, 8, 1);
    write_u32(stage, 0x20, 5);
    let window = &mut state[WINDOW_STATE_OFF..WINDOW_STATE_OFF + WINDOW_STATE_SIZE];
    for (i, layer) in export.layers.iter().take(LAYER_COUNT).enumerate() {
        let off = LAYER_RECORD_OFF + i * LAYER_RECORD_SIZE;
        let entry = &mut window[off..off + LAYER_RECORD_SIZE];
        let visible = layer.visible && !layer.name.is_empty();
        write_u32(entry, 4, u32::from(visible));
        write_i32(entry, 8, layer.x);
        write_i32(entry, 0x0c, layer.y);
        write_c_string(&mut entry[0x10..0x30], if visible { &layer.name } else { "" });
    }
    out
}

/// Write an original player slot unless an unrecognized file already occupies
/// that exact native path.
pub fn write_player(path: &Path, export: &PlayerExport<'_>) -> bool {
    if path.exists() && !is_recognized_player_file(path) {
        return false;
    }
    let bytes = serialize_player(export);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    fs::write(path, bytes).is_ok()
}

/// Lightweight metadata for the load screen without decoding the whole slot.
pub fn player_summary(path: &Path) -> Option<(String, u64)> {
    let bytes = fs::read(path).ok()?;
    let player = parse_player(&bytes)?;
    let stem = player
        .current_name
        .trim_end_matches(".dsf")
        .trim_end_matches(".DSF")
        .to_ascii_lowercase();
    let mtime = file_mtime(path).unwrap_or(0);
    let label = if stem.is_empty() {
        "native".to_string()
    } else {
        format!("{stem} native")
    };
    Some((label, mtime))
}

pub fn timestamp_vars(secs: u64) -> [(&'static str, i64); 6] {
    let (y, mo, d, h, mi, s) = local_time(secs);
    [("Y", y), ("V", mo), ("D", d), ("H", h), ("M", mi), ("S", s)]
}

#[cfg(windows)]
fn local_time(secs: u64) -> (i64, i64, i64, i64, i64, i64) {
    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn FileTimeToSystemTime(
            file_time: *const FileTime,
            system_time: *mut SystemTime,
        ) -> i32;
        fn FileTimeToLocalFileTime(
            file_time: *const FileTime,
            local_file_time: *mut FileTime,
        ) -> i32;
    }
    // FILETIME is 100 ns ticks since 1601-01-01 UTC.
    let ticks = (secs as u64)
        .saturating_add(11_644_473_600)
        .saturating_mul(10_000_000);
    let utc = FileTime {
        low: ticks as u32,
        high: (ticks >> 32) as u32,
    };
    let mut local = FileTime::default();
    let mut st = SystemTime::default();
    unsafe {
        // FileTimeToLocalFileTime uses the process's current time zone.
        if FileTimeToLocalFileTime(&utc, &mut local) == 0
            || FileTimeToSystemTime(&local, &mut st) == 0
        {
            return utc_time(secs);
        }
    }
    (
        st.year as i64,
        st.month as i64,
        st.day as i64,
        st.hour as i64,
        st.minute as i64,
        st.second as i64,
    )
}

#[cfg(not(windows))]
fn local_time(secs: u64) -> (i64, i64, i64, i64, i64, i64) {
    utc_time(secs)
}

fn utc_time(secs: u64) -> (i64, i64, i64, i64, i64, i64) {
    let days = (secs / 86_400) as i64;
    let rem = (secs % 86_400) as i64;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    (
        year,
        month,
        day,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60,
    )
}
