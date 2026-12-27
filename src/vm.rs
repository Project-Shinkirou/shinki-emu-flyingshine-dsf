//! FlyingShine DSF text-script VM, visual novel presentation and original-style
//! menu screens. Story flow, flags and scene data come from the game scripts.
use crate::archive::{decode_png, decode_text, PdArchive};
use crate::native_save::{self, FrameState, LayerState, PlayerExport, Record};
use crate::audio::{AudioCommand, AudioEngine};
use crate::render::{Canvas, HEIGHT, WIDTH};
use serde::{Deserialize, Serialize};
use shinki_emu_sdk::video::{
    DecodeCompletion, DecodedMediaPacket, VideoDecoderWorker, VideoLimits,
};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const SCREEN_W: i32 = WIDTH as i32;
pub const SCREEN_H: i32 = HEIGHT as i32;

#[derive(Clone, Debug)]
pub enum InputEvent {
    Move { x: i32, y: i32 },
    Press { button: u32, x: i32, y: i32 },
    Release { x: i32, y: i32 },
    Wheel,
    Key { physical: String, logical: String, pressed: bool, repeat: bool },
}

pub struct InputState {
    queue: Mutex<VecDeque<InputEvent>>,
    pointer: Mutex<(i32, i32)>,
}

impl InputState {
    pub fn new() -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            pointer: Mutex::new((0, 0)),
        }
    }

    pub fn push(&self, event: InputEvent) {
        if matches!(event, InputEvent::Move { .. } | InputEvent::Press { .. } | InputEvent::Release { .. }) {
            let (x, y) = match event {
                InputEvent::Move { x, y } | InputEvent::Press { x, y, .. } | InputEvent::Release { x, y, .. } => (x, y),
                _ => (0, 0),
            };
            *self.pointer.lock().unwrap() = (x, y);
        }
        let mut q = self.queue.lock().unwrap();
        if q.len() < 4096 {
            q.push_back(event);
        }
    }

    pub fn drain(&self) -> Vec<InputEvent> {
        let mut q = self.queue.lock().unwrap();
        q.drain(..).collect()
    }

}

pub struct PublishedFrame {
    pub generation: u64,
    pub timestamp_ns: u64,
    pub pixels: Arc<Vec<u8>>,
}

pub struct CanvasShared {
    pub output: Mutex<Option<PublishedFrame>>,
    pub failure: Mutex<Option<String>>,
    pub generation: std::sync::atomic::AtomicU64,
}

impl CanvasShared {
    pub fn new() -> Self {
        Self {
            output: Mutex::new(None),
            failure: Mutex::new(None),
            generation: std::sync::atomic::AtomicU64::new(0),
        }
    }

    pub fn publish(&self, pixels: Arc<Vec<u8>>) -> Option<Arc<Vec<u8>>> {
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        let frame = PublishedFrame {
            generation,
            timestamp_ns: now,
            pixels,
        };
        self.output.lock().unwrap().replace(frame).map(|old| old.pixels)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Mode {
    Title,
    Sinario,
    Novel,
    Demo,
    Extra,
    CgGallery,
    SceneList,
    Bgm,
    Config,
    Save,
    Load,
    Dialog,
    FullCg,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TextWaitKind {
    Page,
    Hold,
}

#[derive(Clone, Deserialize, Serialize)]
struct LayerSaved {
    image: Option<String>,
    visible: bool,
    x: i32,
    y: i32,
}

#[derive(Clone)]
struct Layer {
    name: Option<String>,
    image: Option<Arc<image::RgbaImage>>,
    visible: bool,
    x: i32,
    y: i32,
}

impl Layer {
    fn new() -> Self {
        Self {
            name: None,
            image: None,
            visible: false,
            x: 0,
            y: 0,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SaveData {
    version: u32,
    saved_at: u64,
    label: String,
    current_file: String,
    pc: usize,
    call_stack: Vec<(String, usize)>,
    vars: BTreeMap<String, i64>,
    layers: Vec<LayerSaved>,
    bg_color: [u8; 3],
    text_lines: Vec<String>,
    wait_kind: u8, // 0 page, 1 hold
    #[serde(default = "default_window_type")]
    window_type: i64,
    bgm: Option<String>,
    saved_canvas_png: Option<Vec<u8>>,
}

fn default_window_type() -> i64 {
    1
}

#[derive(Deserialize, Serialize, Default, Clone)]
struct Profile {
    vars: BTreeMap<String, i64>,
    #[serde(default)]
    config: Option<[i64; 8]>,
}


#[derive(Clone)]
struct SceneEntry {
    number: i64,
    unlock_var: Option<String>,
    label: String,
}

#[derive(Clone)]
struct CgEntry {
    var: String,
    image: String,
}

fn bgm_base(stem: &str) -> String {
    let lower = stem.to_ascii_lowercase();
    lower.trim_end_matches(|c: char| c.is_ascii_alphabetic()).to_string()
}

fn parse_route_count(script: &Script) -> i64 {
    let mut max = 0;
    for line in &script.lines {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() >= 5
            && tokens[0].eq_ignore_ascii_case("IF")
            && tokens[1].eq_ignore_ascii_case("$B")
            && tokens[2] == "=="
            && tokens[4].eq_ignore_ascii_case("JMP")
            && let Ok(n) = tokens[3].parse::<i64>()
        {
            max = max.max(n);
        }
    }
    max
}

fn parse_scenes(script: &Script, def_order: &[String]) -> Vec<SceneEntry> {
    let mut routes = Vec::new();
    for line in &script.lines {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() >= 6
            && tokens[0].eq_ignore_ascii_case("IF")
            && tokens[1].eq_ignore_ascii_case("$B")
            && tokens[2] == "=="
            && tokens[4].eq_ignore_ascii_case("JMP")
            && let Ok(number) = tokens[3].parse::<i64>()
        {
            routes.push((number, tokens[5].to_ascii_uppercase()));
        }
    }
    let mut labels: Vec<(usize, String)> = script
        .labels
        .iter()
        .map(|(name, &line)| (line, name.clone()))
        .collect();
    labels.sort_by_key(|(line, _)| *line);
    let mut scenes = Vec::new();
    for (number, target_label) in routes {
        let Some(&start) = script.labels.get(&target_label) else { continue };
        let end = labels
            .iter()
            .find(|(line, _)| *line > start)
            .map(|(line, _)| *line)
            .unwrap_or(script.lines.len());
        let mut call = None;
        let mut assignments = BTreeMap::<String, i64>::new();
        for line in &script.lines[start..end] {
            let text = line.trim();
            if let Some(rest) = text.strip_prefix('$') {
                if let Some((name, value)) = rest.split_once('=') {
                    if !value.starts_with('=') {
                        let name = name.trim().to_ascii_uppercase();
                        assignments.insert(name, value.trim().parse().unwrap_or(0));
                    }
                }
            } else if let Some(rest) = text.strip_prefix("CALL ") {
                call = rest.split_whitespace().next().map(|s| s.to_ascii_lowercase());
                if call.is_some() {
                    break;
                }
            }
        }
        let Some(target) = call else { continue };
        let suffix = format!("_{:02}", assignments.get("CIA").copied().unwrap_or(0));
        let unlock_var = def_order
            .iter()
            .filter(|var| var.to_ascii_lowercase().contains(&target))
            .min_by_key(|var| {
                let lower = var.to_ascii_lowercase();
                (usize::from(!lower.ends_with(&suffix)), lower.len())
            })
            .cloned();
        let label = unlock_var
            .as_ref()
            .map(|var| {
                let lower = var.to_ascii_lowercase();
                lower.strip_prefix("sn").map(str::to_string).unwrap_or(lower)
            })
            .unwrap_or_else(|| target.clone());
        scenes.push(SceneEntry {
            number,
            unlock_var,
            label,
        });
    }
    scenes.sort_by_key(|scene| scene.number);
    scenes
}
struct Script {
    lines: Vec<String>,
    labels: HashMap<String, usize>,
    raw_len: usize,
    raw_line_starts: Vec<usize>,
    line_phys: Vec<usize>,
}

impl Script {
    fn parse(text: &str, raw: &[u8]) -> Self {
        let mut raw_line_starts = vec![0usize];
        for (i, &b) in raw.iter().enumerate() {
            if b == b'\n' {
                raw_line_starts.push(i + 1);
            }
        }
        let normalized = text.replace('\r', "");
        let mut lines = Vec::new();
        let mut labels = HashMap::new();
        let mut line_phys = Vec::new();
        for (phys, raw_line) in normalized.split('\n').enumerate() {
            let line = raw_line.trim_end().to_string();
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(label) = trimmed.strip_prefix(':') {
                let name = label.trim().to_ascii_uppercase();
                labels.insert(name, lines.len());
                continue;
            }
            if trimmed.starts_with("NUM ") || trimmed.starts_with("//") || trimmed.starts_with(';') {
                continue;
            }
            lines.push(line);
            line_phys.push(phys.min(raw_line_starts.len().saturating_sub(1)));
        }
        Self {
            lines,
            labels,
            raw_len: raw.len(),
            raw_line_starts,
            line_phys,
        }
    }

    fn raw_start_for_line(&self, line: usize) -> usize {
        if line >= self.lines.len() || self.raw_line_starts.is_empty() {
            return self.raw_len;
        }
        self.raw_line_starts[self.line_phys[line]]
    }

    /// Original cursor immediately after the command at `pc - 1`.
    fn raw_after_pc(&self, pc: usize) -> usize {
        if pc == 0 || self.raw_line_starts.is_empty() {
            return 0;
        }
        let phys = self.line_phys[pc.saturating_sub(1)];
        match self.raw_line_starts.get(phys + 1) {
            Some(&offset) => offset,
            None => self.raw_len,
        }
    }

    /// Cursor pointing at the start of filtered line `pc` (or EOF).
    fn raw_cursor_for_pc(&self, pc: usize) -> usize {
        if pc == 0 {
            0
        } else if pc >= self.lines.len() {
            self.raw_len
        } else {
            self.raw_start_for_line(pc)
        }
    }

    fn pc_from_raw(&self, cursor: usize) -> usize {
        if self.lines.is_empty() || self.raw_line_starts.is_empty() {
            return 0;
        }
        let mut lo = 0usize;
        let mut hi = self.lines.len();
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.raw_line_starts[self.line_phys[mid]] < cursor {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    fn raw_line_number(&self, cursor: usize) -> u32 {
        self.raw_line_starts
            .partition_point(|&s| s < cursor)
            .min(u32::MAX as usize) as u32
    }
}

struct GameData {
    game_dir: PathBuf,
    cg: PdArchive,
    cgx: PdArchive,
    scripts: HashMap<String, Script>,
    defs: HashMap<String, i64>,
    var_types: HashMap<String, u8>,
    scenes: Vec<SceneEntry>,
    cg_entries: Vec<CgEntry>,
    bgm_tracks: Vec<String>,
    route_count: i64,
    bgm: PdArchive,
    se: PdArchive,
    voice: PdArchive,
}

impl GameData {
    fn load(game_dir: &Path, encoding: Option<&str>) -> Result<Self, String> {
        let cg = PdArchive::open_in_dir(game_dir, "cg.pd")?;
        let cgx = PdArchive::open_optional(game_dir, "cgx.pd");
        let script = PdArchive::open_in_dir(game_dir, "script.pd")?;
        let bgm = PdArchive::open_optional(game_dir, "bgm.pd");
        let se = PdArchive::open_optional(game_dir, "se.pd");
        let voice = PdArchive::open_optional(game_dir, "voice.pd");
        let mut scripts = HashMap::new();
        let mut defs = HashMap::new();
        let mut var_types = HashMap::new();
        let mut def_order = Vec::new();
        for name in script.names() {
            let lower = name.to_ascii_lowercase();
            if lower.ends_with(".def") {
                let file_kind = match lower.trim_end_matches(".def") {
                    "system" => 1,
                    "global" => 2,
                    "omake" => 3,
                    "player" => 4,
                    _ => 0,
                };
                if let Some(text) = script.get_text(&lower, encoding) {
                    for line in text.replace('\r', "").split('\n') {
                        let mut it = line.split_whitespace();
                        if it.next() == Some("NUM") {
                            if let Some(var) = it.next() {
                                let key = var.trim_start_matches('$').to_ascii_uppercase();
                                let value = it.next().and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
                                defs.entry(key.clone()).or_insert(value);
                                var_types.entry(key.clone()).or_insert(file_kind);
                                if !def_order.contains(&key) {
                                    def_order.push(key);
                                }
                            }
                        }
                    }
                }
                continue;
            }
            let key = if lower.ends_with(".dsf") {
                lower.clone()
            } else {
                format!("{lower}.dsf")
            };
            if let Some(raw) = script.get_bytes(&lower) {
                let text = decode_text(&raw, encoding);
                scripts.insert(key, Script::parse(&text, &raw));
            }
        }
        let route_count = scripts
            .get("scr.dsf")
            .map(parse_route_count)
            .filter(|count| *count > 0)
            .unwrap_or(1);
        let scenes = scripts
            .get("zkaisou.dsf")
            .map(|scene_script| parse_scenes(scene_script, &def_order))
            .unwrap_or_default();
        let mut cg_entries = Vec::new();
        let image_exists = |suffix: &str| cg.contains(suffix) || cgx.contains(suffix);
        for var in &def_order {
            let lower = var.to_ascii_lowercase();
            let mut found = None;
            for start in 0..lower.len() {
                let suffix = &lower[start..];
                if suffix.len() >= 4
                    && suffix.chars().any(|c| c.is_ascii_digit())
                    && image_exists(suffix)
                {
                    found = Some(suffix.to_string());
                    break;
                }
            }
            if let Some(image) = found
                && !cg_entries.iter().any(|entry: &CgEntry| entry.image == image)
            {
                cg_entries.push(CgEntry {
                    var: var.clone(),
                    image,
                });
            }
        }
        let mut bgm_tracks = Vec::new();
        let mut script_keys: Vec<&String> = scripts.keys().collect();
        script_keys.sort();
        for key in &script_keys {
            for line in &scripts[*key].lines {
                let tokens: Vec<&str> = line.split_whitespace().collect();
                if tokens.len() >= 3
                    && tokens[0].eq_ignore_ascii_case("WVP")
                    && tokens[1] == "1"
                {
                    let base = bgm_base(tokens[2]);
                    if !base.is_empty() && !bgm_tracks.contains(&base) {
                        bgm_tracks.push(base);
                    }
                }
            }
        }
        bgm_tracks.sort();
        if bgm_tracks.is_empty() {
            for name in bgm.names() {
                let lower = name.to_ascii_lowercase();
                if lower.ends_with(".ogg") {
                    let base = bgm_base(lower.trim_end_matches(".ogg"));
                    if !base.is_empty() && !bgm_tracks.contains(&base) {
                        bgm_tracks.push(base);
                    }
                }
            }
            bgm_tracks.sort();
        }
        Ok(Self {
            game_dir: game_dir.to_path_buf(),
            cg,
            cgx,
            scripts,
            defs,
            var_types,
            scenes,
            cg_entries,
            bgm_tracks,
            route_count,
            bgm,
            se,
            voice,
        })
    }

    fn find_script(&self, name: &str) -> Option<&Script> {
        let lower = name.to_ascii_lowercase();
        if let Some(s) = self.scripts.get(&lower) {
            return Some(s);
        }
        let with_ext = if lower.ends_with(".dsf") {
            lower
        } else {
            format!("{lower}.dsf")
        };
        self.scripts.get(&with_ext)
    }

    fn bgm_bytes(&self, name: &str) -> Option<Vec<u8>> {
        let lower = name.to_ascii_lowercase();
        self.bgm
            .get_exact(&format!("{lower}.ogg"))
            .or_else(|| self.bgm.get_exact(&format!("{lower}h.ogg")))
            .or_else(|| self.bgm.get(&lower))
    }

    fn bgm_bytes_base(&self, base: &str) -> Option<Vec<u8>> {
        if let Some(bytes) = self.bgm_bytes(base) {
            return Some(bytes);
        }
        let prefix = base.to_ascii_lowercase();
        let mut fallback = None;
        for name in self.bgm.names() {
            let lower = name.to_ascii_lowercase();
            let Some(stem) = lower.strip_suffix(".ogg") else { continue };
            let Some(extra) = stem.strip_prefix(&prefix) else { continue };
            if extra.is_empty() || !extra.chars().all(|c| c.is_ascii_alphabetic()) {
                continue;
            }
            let bytes = self.bgm.get_exact(&lower);
            if !stem.ends_with('h') {
                return bytes;
            }
            if fallback.is_none() {
                fallback = bytes;
            }
        }
        fallback
    }

    fn se_bytes(&self, name: &str) -> Option<Vec<u8>> {
        let lower = name.to_ascii_lowercase();
        self.se
            .get_exact(&format!("{lower}.ogg"))
            .or_else(|| self.se.get(&lower))
    }

    fn voice_bytes(&self, name: &str) -> Option<Vec<u8>> {
        let lower = name.to_ascii_lowercase();
        self.voice
            .get_exact(&format!("{lower}.ogg"))
            .or_else(|| self.voice.get(&lower))
    }
}

pub(crate) struct Runtime {
    data: GameData,
    vars: BTreeMap<String, i64>,
    defs: BTreeMap<String, i64>,
    call_stack: Vec<(String, usize)>,
    current_file: Option<String>,
    pc: usize,
    mode: Mode,
    canvas: Canvas,
    canvas_shared: Arc<CanvasShared>,
    layers: [Layer; 7],
    bg_color: [u8; 3],
    text_lines: Vec<String>,
    text_window_type: i64,
    voice_page_active: bool,
    wait_kind: Option<TextWaitKind>,
    pending_movie: Option<String>,
    al_frames: Vec<Arc<Vec<u8>>>,
    effect: Option<Effect>,
    bgm_name: Option<String>,
    audio: AudioEngine,
    input: Arc<InputState>,
    shared_cancel: Arc<AtomicBool>,
    profile: Profile,
    profile_dirty: bool,
    trace: bool,
    trace_path: Option<PathBuf>,
    // UI state
    save_page: usize,
    return_mode: Option<Mode>,
    dialog_return: Option<Mode>,
    dialog_text: String,
    gallery_page: usize,
    full_image: Option<String>,
    scene_page: usize,
    bgm_page: usize,
    bgm_selected: usize,
    menu_open: bool,
    config_values: [i64; 8],
    pending_load_resume: Option<TextWaitKind>,
    auto_advance: bool,
    auto_text: bool,
    auto_choices: Vec<i64>,
    auto_choice_pos: usize,
    image_cache: HashMap<String, Option<Arc<image::RgbaImage>>>,
}

struct Effect {
    kind: u8,
    start: Instant,
    duration: Duration,
    frames: usize,
}

impl Runtime {
    fn open(
        game_dir: &Path,
        encoding: Option<&str>,
        audio: AudioEngine,
        input: Arc<InputState>,
        cancel: Arc<AtomicBool>,
        canvas_shared: Arc<CanvasShared>,
        canvas: Canvas,
    ) -> Result<Self, String> {
        let data = GameData::load(game_dir, encoding)?;
        let profile_path = game_dir.join(".shinki").join("flyingshine").join("profile.json");
        let profile_mtime = native_save::file_mtime(&profile_path);
        let mut profile = load_profile(game_dir);
        let profile_imported = import_native_profile(&data, game_dir, profile_mtime, &mut profile);
        let mut defs = data.defs.clone();
        let mut vars = BTreeMap::new();
        for (k, v) in defs.clone() {
            vars.insert(k.clone(), v);
        }
        for (k, v) in &profile.vars {
            vars.insert(k.to_ascii_uppercase(), *v);
        }
        defs.extend(vars.clone());
        let mut config_values = [2, 2, 2, 2, 1, 2, 2, 1];
        if let Some(saved) = profile.config {
            let ranges = [5, 5, 5, 5, 1, 5, 5, 1];
            for (i, value) in saved.iter().enumerate() {
                config_values[i] = (*value).clamp(0, ranges[i]);
            }
        }
        let trace = std::env::var_os("FLYINGSHINE_TRACE").is_some();
        let trace_path = trace.then(|| game_dir.join(".shinki").join("flyingshine").join("trace.log"));
        let auto_text = std::env::var_os("FLYINGSHINE_AUTO_TEXT").is_some();
        let auto_choices: Vec<i64> = std::env::var("FLYINGSHINE_AUTO_CHOICES")
            .ok()
            .map(|v| v.split(',').filter_map(|x| x.trim().parse().ok()).collect())
            .unwrap_or_default();
        let mut rt = Self {
            data,
            vars,
            defs: defs.into_iter().collect(),
            call_stack: Vec::new(),
            current_file: None,
            pc: 0,
            mode: Mode::Title,
            canvas,
            canvas_shared,
            layers: std::array::from_fn(|_| Layer::new()),
            bg_color: [0, 0, 0],
            text_lines: Vec::new(),
            text_window_type: 1,
            voice_page_active: false,
            wait_kind: None,
            pending_movie: None,
            al_frames: Vec::new(),
            effect: None,
            bgm_name: None,
            audio,
            input,
            shared_cancel: cancel,
            profile,
            profile_dirty: profile_imported,
            trace,
            trace_path,
            save_page: 0,
            return_mode: None,
            dialog_return: None,
            dialog_text: String::new(),
            gallery_page: 0,
            full_image: None,
            scene_page: 0,
            bgm_page: 0,
            bgm_selected: 0,
            menu_open: false,
            config_values,
            pending_load_resume: None,
            auto_advance: false,
            auto_text,
            auto_choices,
            auto_choice_pos: 0,
            image_cache: HashMap::new(),
        };
        rt.apply_config();
        rt.render_mode();
        rt.publish();
        Ok(rt)
    }

    fn trace_log(&mut self, line: &str) {
        if !self.trace {
            return;
        }
        let Some(path) = self.trace_path.clone() else { return };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{line}");
        }
    }

    fn var(&self, name: &str) -> i64 {
        let key = name.trim_start_matches('$').to_ascii_uppercase();
        if let Some(v) = self.vars.get(&key) {
            return *v;
        }
        self.defs.get(&key).copied().unwrap_or(0)
    }

    fn set_var(&mut self, name: &str, value: i64) {
        let key = name.trim_start_matches('$').to_ascii_uppercase();
        self.vars.insert(key.clone(), value);
        self.profile.vars.insert(key, value);
        self.profile_dirty = true;
    }

    fn flush_profile(&mut self) {
        let dir = self.data.game_dir.join(".shinki").join("flyingshine");
        if self.profile_dirty {
            let _ = std::fs::create_dir_all(&dir);
            if let Ok(bytes) = serde_json::to_vec_pretty(&self.profile) {
                let _ = std::fs::write(dir.join("profile.json"), bytes);
            }
            self.profile_dirty = false;
        }
        let global: Vec<(String, i64)> = self
            .vars
            .iter()
            .filter(|(k, _)| self.data.var_types.get(*k) == Some(&2))
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        let omake: Vec<(String, i64)> = self
            .vars
            .iter()
            .filter(|(k, _)| self.data.var_types.get(*k) == Some(&3))
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        let _ = native_save::sync_record_file(&self.data.game_dir.join("global.dat"), 2, &global);
        let _ = native_save::sync_record_file(&self.data.game_dir.join("omake.dat"), 3, &omake);
    }

    fn save_path(&self, slot: usize) -> PathBuf {
        self.data
            .game_dir
            .join(".shinki")
            .join("flyingshine")
            .join(format!("save{slot:03}.json"))
    }

    fn native_save_path(&self, slot: usize) -> PathBuf {
        match slot {
            0..=99 => self.data.game_dir.join(format!("player{:03}.dat", slot + 1)),
            100 => self.data.game_dir.join("player101.dat"),
            _ => self.data.game_dir.join("player000.dat"),
        }
    }

    fn publish(&mut self) {
        match self.canvas.present() {
            Ok(Some(pixels)) => {
                if let Some(old) = self.canvas_shared.publish(pixels) {
                    self.canvas.recycle(old);
                }
            }
            Ok(None) => {} // The GPU host owns the submitted scene.
            Err(message) => {
                *self.canvas_shared.failure.lock().unwrap() = Some(message);
                self.shared_cancel.store(true, Ordering::Release);
            }
        }
    }

    fn cancelled(&self) -> bool {
        self.shared_cancel.load(Ordering::Acquire)
    }

    fn sleep_ms(&mut self, ms: u64, skippable: bool) {
        if self.auto_text {
            self.effect = None;
            self.tick_effects();
            self.render_novel();
            self.publish();
            let _ = ms;
            let _ = skippable;
            return;
        }
        let start = Instant::now();
        let dur = Duration::from_millis(ms.min(30_000));
        let mut had_effect = self.effect.is_some();
        loop {
            if self.cancelled() {
                return;
            }
            self.tick_effects();
            if self.effect.is_some() {
                self.render_novel();
                self.publish();
                had_effect = true;
            } else if had_effect {
                self.render_novel();
                self.publish();
                had_effect = false;
            }
            let elapsed = start.elapsed();
            if elapsed >= dur {
                break;
            }
            if skippable {
                for ev in self.input.drain() {
                    match ev {
                        InputEvent::Press { button: 1, .. } | InputEvent::Key { pressed: true, .. } => {
                            self.tick_effects();
                            self.render_novel();
                            self.publish();
                            return;
                        }
                        _ => {}
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(8).min(dur.saturating_sub(elapsed)));
        }
        self.tick_effects();
    }

    fn tick_effects(&mut self) {
        if let Some(effect) = &self.effect {
            if effect.start.elapsed() >= effect.duration {
                self.effect = None;
            }
        }
    }

    fn start_script(&mut self, name: &str) {
        if let Some(s) = self.data.find_script(name) {
            self.trace_log(&format!("START {name} {} lines", s.lines.len()));
            self.current_file = Some(s_key(&self.data, name));
            self.pc = 0;
            self.call_stack.clear();
        } else {
            self.trace_log(&format!("MISSING SCRIPT {name}"));
            self.current_file = None;
        }
    }


    fn jump_label(&mut self, label: &str) -> bool {
        let key = label.trim().to_ascii_uppercase();
        let Some(file) = self.current_file.clone() else { return false };
        let Some(script) = self.data.scripts.get(&file) else { return false };
        if let Some(&target) = script.labels.get(&key) {
            self.pc = target;
            true
        } else {
            self.trace_log(&format!("MISSING LABEL {label} in {file}"));
            false
        }
    }

    fn run_script_until_yield(&mut self) {
        let mut steps = 0u32;
        while self.current_file.is_some() {
            if self.cancelled() {
                return;
            }
            if let Some(kind) = self.pending_load_resume.take() {
                self.wait_kind = Some(kind);
                self.render_novel();
                self.publish();
                self.cmd_text_wait_resume(kind);
                continue;
            }
            steps += 1;
            if steps > 2_000_000 {
                self.error_dialog("脚本执行步数过多，已停止。");
                self.current_file = None;
                return;
            }
            let next = {
                let Some(file) = self.current_file.clone() else { break };
                let Some(script) = self.data.scripts.get(&file) else {
                    self.current_file = None;
                    break;
                };
                if self.pc >= script.lines.len() {
                    None
                } else {
                    let line = script.lines[self.pc].clone();
                    self.pc += 1;
                    Some((file, line))
                }
            };
            match next {
                Some((file, line)) => {
                    self.trace_log(&format!("{file}:{}: {}", self.pc, line.trim()));
                    self.execute_line(&file, &line);
                }
                None => {
                    if let Some((file, pc)) = self.call_stack.pop() {
                        self.current_file = Some(file);
                        self.pc = pc;
                    } else {
                        self.trace_log("SCRIPT END");
                        self.current_file = None;
                        self.on_script_ended();
                    }
                }
            }
        }
    }

    fn on_script_ended(&mut self) {
        match self.mode {
            Mode::Title | Mode::Sinario | Mode::Extra | Mode::CgGallery
            | Mode::SceneList | Mode::Bgm | Mode::Config | Mode::Save | Mode::Load => {
                self.render_mode();
                self.publish();
            }
            Mode::Novel => {
                // Scripts normally tail-call maketwin; if one ends directly, return to title.
                self.mode = Mode::Title;
                self.render_mode();
                self.publish();
            }
            _ => {}
        }
    }

    fn execute_line(&mut self, file: &str, raw: &str) {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(':') {
            return;
        }
        // Assignment: $VAR = value (also used as inline IF action)
        if line.starts_with('$') && line.contains('=') && !line.starts_with("IF ") {
            self.execute_assignment(line);
            return;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        let cmd = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("").trim();
        match cmd {
            "WOPEN" => self.cmd_wopen(rest),
            "WCLOSE" => {}
            "GL" => self.cmd_gl(rest),
            "GS" => self.cmd_gs(rest),
            "GI" => self.cmd_gi(rest),
            "GO" => self.cmd_go(rest),
            "GP" => self.cmd_gp(rest),
            "AL" => self.cmd_al(rest),
            "SEF" => self.cmd_sef(rest),
            "SEF109" => self.cmd_sef("109"),
            "BC" => self.cmd_bc(rest),
            "TS" => self.cmd_ts(rest),
            "TWS" => self.cmd_tws(rest),
            "TWP" => {}
            "TL" => {}
            "TP" | "TH" => {
                let kind = if cmd == "TP" { TextWaitKind::Page } else { TextWaitKind::Hold };
                self.cmd_text_wait(kind);
            }
            "TC" => {
                self.text_lines.clear();
                self.voice_page_active = false;
                self.render_novel();
                self.publish();
            }
            "TN" => {
                self.text_lines.push(String::new());
            }
            "CSQ" => self.cmd_choice(rest),
            "IF" => self.cmd_if(rest),
            "JF" => {
                let target = rest.split_whitespace().next().unwrap_or("");
                if let Some(key) = script_key_for(&self.data, target) {
                    self.call_stack.clear();
                    self.current_file = Some(key);
                    self.pc = 0;
                } else {
                    self.trace_log(&format!("MISSING JF {target}"));
                    self.current_file = None;
                }
            }
            "JMP" => {
                let target = rest.split_whitespace().next().unwrap_or("");
                self.jump_label(target);
            }
            "CALL" => {
                let target = rest.split_whitespace().next().unwrap_or("");
                if let Some(key) = script_key_for(&self.data, target) {
                    if self.call_stack.len() < 7 {
                        self.call_stack.push((file.to_string(), self.pc));
                        self.current_file = Some(key);
                        self.pc = 0;
                    } else {
                        self.trace_log(&format!("CALL DEPTH LIMIT {target}"));
                    }
                } else {
                    self.trace_log(&format!("MISSING CALL {target}"));
                }
            }
            "RET" => {
                if let Some((f, pc)) = self.call_stack.pop() {
                    self.current_file = Some(f);
                    self.pc = pc;
                } else {
                    self.current_file = None;
                }
            }
            "WT" => {
                let args: Vec<i64> = parse_ints(rest);
                let ms = args.first().copied().unwrap_or(0).max(0) as u64;
                let flag = args.get(1).copied().unwrap_or(0);
                self.sleep_ms(ms, flag == 1);
                self.render_novel();
                self.publish();
            }
            "WVP" => self.cmd_wvp(rest),
            "WVS" => self.cmd_wvs(rest),
            "MVP" => {
                let mut it = rest.split_whitespace();
                let name = it.next().unwrap_or("").to_string();
                let _fullscreen = it.next();
                self.pending_movie = Some(name);
            }
            "MVS" => self.cmd_play_movie(),
            _ => {
                // Plain text line (may start with full-width space or punctuation).
                if cmd.starts_with('"') || cmd.starts_with('　') || cmd.chars().next().is_some_and(|c| c as u32 > 0x7f) || !cmd.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    self.text_lines.push(raw.to_string());
                } else {
                    self.trace_log(&format!("UNKNOWN CMD {cmd} :: {raw}"));
                }
            }
        }
    }

    fn execute_assignment(&mut self, line: &str) {
        let (lhs, rhs) = line.split_once('=').unwrap();
        let name = lhs.trim().trim_start_matches('$');
        let value = self.eval_value(rhs.trim());
        self.set_var(name, value);
    }

    fn eval_value(&self, text: &str) -> i64 {
        let t = text.trim().trim_end_matches(',');
        if let Some(var) = t.strip_prefix('$') {
            return self.var(var);
        }
        match t {
            "true" | "TRUE" => 1,
            "false" | "FALSE" => 0,
            _ => t.parse::<i64>().unwrap_or(0),
        }
    }

    fn cmd_wopen(&mut self, rest: &str) {
        let mut it = rest.split_whitespace();
        let _win = it.next();
        let name = it.next().unwrap_or("").to_ascii_uppercase();
        self.mode = match name.as_str() {
            "TITLE" => Mode::Title,
            "SINARIO" => Mode::Sinario,
            "NOVEL" => Mode::Novel,
            "DEMO" => Mode::Demo,
            "KAISOU" => Mode::SceneList,
            "OMAKE" => Mode::Extra,
            _ => Mode::Novel,
        };
        if self.mode != Mode::Novel {
            self.text_lines.clear();
            for layer in &mut self.layers {
                layer.visible = false;
            }
        }
        self.render_mode();
        self.publish();
    }

    fn cmd_gl(&mut self, rest: &str) {
        let mut it = rest.split_whitespace();
        let slot = it.next().and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
        let name = it.next().unwrap_or("").to_string();
        if slot >= self.layers.len() {
            return;
        }
        let image = self.load_image(&name);
        self.layers[slot] = Layer {
            name: Some(name),
            image,
            visible: self.layers[slot].visible,
            x: self.layers[slot].x,
            y: self.layers[slot].y,
        };
    }

    fn load_image(&mut self, name: &str) -> Option<Arc<image::RgbaImage>> {
        let key = name.to_ascii_lowercase();
        if let Some(v) = self.image_cache.get(&key) {
            return v.clone();
        }
        let bytes = self
            .data
            .cgx
            .get(&key)
            .or_else(|| self.data.cg.get(&key));
        let image = bytes.and_then(|b| decode_png(&b).ok()).map(Arc::new);
        self.image_cache.insert(key, image.clone());
        image
    }

    fn cmd_gs(&mut self, rest: &str) {
        let args: Vec<i64> = parse_ints(rest);
        let slot = args.first().copied().unwrap_or(0);
        let show = args.get(1).copied().unwrap_or(1);
        if let Some(layer) = self.layers.get_mut(slot.max(0) as usize) {
            layer.visible = show != 0;
        }
        self.render_novel();
        self.publish();
    }

    fn cmd_gi(&mut self, rest: &str) {
        let args: Vec<i64> = parse_ints(rest);
        let slot = args.first().copied().unwrap_or(0);
        if let Some(layer) = self.layers.get_mut(slot.max(0) as usize) {
            layer.visible = true;
        }
        self.render_novel();
        self.publish();
        let _ = args.get(1);
    }

    fn cmd_go(&mut self, rest: &str) {
        let args: Vec<i64> = parse_ints(rest);
        let slot = args.first().copied().unwrap_or(0);
        if let Some(layer) = self.layers.get_mut(slot.max(0) as usize) {
            layer.visible = false;
        }
        self.render_novel();
        self.publish();
    }

    fn cmd_gp(&mut self, rest: &str) {
        let args: Vec<i64> = parse_ints(rest);
        let slot = args.first().copied().unwrap_or(0);
        if let Some(layer) = self.layers.get_mut(slot.max(0) as usize) {
            layer.x = args.get(1).copied().unwrap_or(0) as i32;
            layer.y = args.get(2).copied().unwrap_or(0) as i32;
        }
    }

    fn cmd_al(&mut self, rest: &str) {
        let arg = parse_ints(rest).first().copied().unwrap_or(0);
        if arg > 0 {
            self.al_frames.clear();
            self.al_frames.reserve(arg as usize);
        } else {
            // Snapshot the currently composed graphics (without UI text).
            let mut snap = Canvas::new();
            snap.fill(self.bg_color[0], self.bg_color[1], self.bg_color[2]);
            for layer in &self.layers {
                if layer.visible {
                    if let Some(img) = &layer.image {
                        let w = img.width() as i32;
                        let h = img.height() as i32;
                        if layer.name.as_deref().is_some_and(|n| n.starts_with("x")) {
                            snap.blit(img, layer.x, layer.y, 1.0);
                        } else if w == SCREEN_W && h == SCREEN_H {
                            snap.blit(img, layer.x, layer.y, 1.0);
                        } else {
                            snap.blit(img, layer.x, layer.y, 1.0);
                        }
                    }
                }
            }
            if self.al_frames.len() < 16 {
                self.al_frames.push(snap.pixels);
            }
        }
    }

    fn cmd_sef(&mut self, rest: &str) {
        let args: Vec<i64> = parse_ints(rest);
        let id = args.first().copied().unwrap_or(0);
        let param = args.get(1).copied().unwrap_or(0);
        if self.config_values[4] == 0 {
            self.effect = None;
            self.render_novel();
            self.publish();
            return;
        }
        let kind = match id {
            99 => 2,       // AL recorded flash sequence
            101 | 102 => 3, // impact / light flash
            _ => 1,        // scene transition fade
        };
        let duration = match id {
            99 => Duration::from_millis(160 + (param.clamp(0, 10) as u64) * 20),
            101 => Duration::from_millis(120),
            102 => Duration::from_millis(500),
            _ => Duration::from_millis(140 + (param.clamp(0, 3) as u64) * 80),
        };
        self.effect = Some(Effect {
            kind,
            start: Instant::now(),
            duration,
            frames: self.al_frames.len(),
        });
        self.render_novel();
        self.publish();
    }

    fn cmd_bc(&mut self, rest: &str) {
        let args = parse_ints(rest);
        self.bg_color = [
            args.first().copied().unwrap_or(0).clamp(0, 255) as u8,
            args.get(1).copied().unwrap_or(0).clamp(0, 255) as u8,
            args.get(2).copied().unwrap_or(0).clamp(0, 255) as u8,
        ];
        self.render_novel();
        self.publish();
    }

    fn cmd_ts(&mut self, rest: &str) {
        let state = parse_ints(rest).first().copied().unwrap_or(0);
        if state == 0 || state == 2 {
            self.text_lines.clear();
            self.voice_page_active = false;
        }
        self.render_novel();
        self.publish();
    }

    fn cmd_tws(&mut self, rest: &str) {
        if let Some(style) = parse_ints(rest).first().copied() {
            self.text_window_type = style;
        }
        self.render_novel();
        self.publish();
    }

    fn cmd_wvp(&mut self, rest: &str) {
        let mut it = rest.split_whitespace();
        let channel = it.next().and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
        let name = it.next().unwrap_or("").to_string();
        let _arg3 = it.next();
        let _arg4 = it.next();
        let _arg5 = it.next();
        match channel {
            0 => {
                if let Some(bytes) = self.data.voice_bytes(&name) {
                    let new_page = !self.voice_page_active;
                    self.voice_page_active = true;
                    self.audio.send(AudioCommand::Voice { bytes, new_page });
                }
            }
            1 => {
                if let Some(bytes) = self.data.bgm_bytes(&name) {
                    self.bgm_name = Some(name);
                    self.audio.send(AudioCommand::Bgm { bytes: Some(bytes) });
                }
            }
            2 => {
                if let Some(bytes) = self.data.se_bytes(&name) {
                    self.audio.send(AudioCommand::Se { bytes });
                }
            }
            _ => {}
        }
    }

    fn cmd_wvs(&mut self, rest: &str) {
        let args = parse_ints(rest);
        let channel = args.first().copied().unwrap_or(0);
        match channel {
            1 => {
                self.bgm_name = None;
                self.audio.send(AudioCommand::StopBgm);
            }
            2 => self.audio.send(AudioCommand::StopSe),
            0 => {
                self.voice_page_active = false;
                self.audio.send(AudioCommand::StopVoice);
            }
            _ => {}
        }
    }

    fn cmd_play_movie(&mut self) {
        let Some(name) = self.pending_movie.take() else { return };
        if self.auto_text {
            self.sleep_ms(20, true);
            return;
        }
        let filename = if name.to_ascii_lowercase().ends_with(".avi") {
            name.clone()
        } else {
            format!("{name}.avi")
        };
        let Some(path) = crate::archive::find_case_insensitive(&self.data.game_dir, &filename) else {
            self.sleep_ms(400, true);
            return;
        };
        let Ok(bytes) = std::fs::read(&path) else {
            self.sleep_ms(400, true);
            return;
        };
        let mut worker = match VideoDecoderWorker::open_preferred_bytes(
            &bytes,
            None,
            VideoLimits::default(),
            None,
        ) {
            Ok(w) => w,
            Err(_) => {
                self.sleep_ms(600, true);
                return;
            }
        };
        // Wait for the first Opened completion before submitting work.
        loop {
            if self.cancelled() {
                let _ = worker.close();
                return;
            }
            match worker.poll() {
                Ok(Some(DecodeCompletion::Opened(_))) => break,
                Ok(Some(_)) => {}
                Ok(None) => std::thread::sleep(Duration::from_millis(2)),
                Err(_) => {
                    let _ = worker.close();
                    self.sleep_ms(600, true);
                    return;
                }
            }
        }
        'frames: loop {
            if self.cancelled() {
                break;
            }
            if worker.request_next(4, 64 * 1024 * 1024).is_err() {
                break;
            }
            let mut packets = Vec::new();
            let mut eof = false;
            loop {
                if self.cancelled() {
                    let _ = worker.close();
                    return;
                }
                match worker.poll() {
                    Ok(Some(DecodeCompletion::Packets { packets: p, eof: e })) => {
                        packets = p;
                        eof = e;
                        break;
                    }
                    Ok(Some(DecodeCompletion::Seeked { .. })) => {
                        packets.clear();
                        break;
                    }
                    Ok(Some(_)) => break,
                    Ok(None) => std::thread::sleep(Duration::from_millis(2)),
                    Err(_) => {
                        eof = true;
                        break;
                    }
                }
            }
            let mut skipped = false;
            for packet in packets {
                if let DecodedMediaPacket::Video { packet: v, bgra8 } = packet {
                    let w = v.width;
                    let h = v.height;
                    if w > 0 && h > 0 && w as usize * h as usize * 4 == bgra8.len() {
                        let mut rgba = bgra8.to_vec();
                        for px in rgba.chunks_exact_mut(4) {
                            px.swap(0, 2);
                            px[3] = 255;
                        }
                        if let Some(img) = image::RgbaImage::from_raw(w, h, rgba) {
                            self.canvas.movie(img);
                            self.publish();
                        }
                    }
                    for ev in self.input.drain() {
                        if matches!(ev, InputEvent::Press { button: 1, .. } | InputEvent::Key { pressed: true, .. }) {
                            skipped = true;
                        }
                    }
                    if skipped {
                        break 'frames;
                    }
                    std::thread::sleep(Duration::from_millis(16));
                }
            }
            if eof {
                break;
            }
        }
        let _ = worker.close();
        self.render_novel();
        self.publish();
    }

    fn cmd_text_wait(&mut self, kind: TextWaitKind) {
        self.wait_kind = Some(kind);
        if self.mode != Mode::Novel {
            self.mode = Mode::Novel;
        }
        self.render_novel();
        self.publish();
        if self.auto_text {
            std::thread::sleep(Duration::from_millis(2));
            if kind == TextWaitKind::Page {
                self.text_lines.clear();
            }
            self.voice_page_active = false;
            self.wait_kind = None;
            self.render_novel();
            self.publish();
            return;
        }
        let auto_start = Instant::now();
        loop {
            if self.cancelled() {
                self.voice_page_active = false;
                self.wait_kind = None;
                return;
            }
            self.tick_effects();
            let mut advance = false;
            let mut open_menu = false;
            for ev in self.input.drain() {
                match ev {
                    InputEvent::Press { button: 1, .. } => advance = true,
                    InputEvent::Press { button: 2, .. } => open_menu = true,
                    InputEvent::Wheel => advance = true,
                    InputEvent::Key { physical, logical, pressed: true, repeat: false } => {
                        if physical == "Escape" || logical == "Escape" {
                            open_menu = true;
                        } else if physical == "Enter" || physical == "Space" || logical == "Enter" || logical == " " {
                            advance = true;
                        } else if physical == "F5" {
                            self.quick_save();
                        } else if physical == "F9" && self.quick_load() {
                            self.wait_kind = None;
                            return;
                        }
                    }
                    _ => {}
                }
            }
            if open_menu {
                let outcome = self.in_game_menu();
                self.wait_kind = Some(kind);
                match outcome {
                    1 => {
                        self.current_file = None;
                        self.call_stack.clear();
                        self.mode = Mode::Title;
                        self.voice_page_active = false;
                        self.wait_kind = None;
                        self.render_title();
                        self.publish();
                        return;
                    }
                    3 => {
                        let mode_before = self.mode.clone();
                        self.mode = Mode::Config;
                        self.run_config_screen();
                        self.mode = mode_before;
                        self.wait_kind = Some(kind);
                        self.render_novel();
                        self.publish();
                        continue;
                    }
                    4 => {
                        // Loaded a save: keep pending_load_resume for the outer script loop.
                        self.wait_kind = None;
                        return;
                    }
                    _ => {}
                }
                self.render_novel();
                self.publish();
                continue;
            }
            if advance {
                break;
            }
            if self.auto_advance && auto_start.elapsed() >= Duration::from_millis(self.auto_delay_ms()) {
                break;
            }
            if self.effect.is_some() {
                self.render_novel();
                self.publish();
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        self.tick_effects();
        if kind == TextWaitKind::Page {
            self.text_lines.clear();
        }
        self.voice_page_active = false;
        self.wait_kind = None;
        self.render_novel();
        self.publish();
    }

    fn cmd_choice(&mut self, rest: &str) {
        let _ = rest;
        let mut options = Vec::new();
        {
            let Some(file) = self.current_file.clone() else { return };
            let Some(script) = self.data.scripts.get(&file) else { return };
            let mut pc = self.pc;
            while pc < script.lines.len() {
                let line = script.lines[pc].trim().to_string();
                if line.is_empty() {
                    pc += 1;
                    continue;
                }
                if line.starts_with('○') || line.starts_with("　○") {
                    options.push(line.trim_start_matches(['　', ' ', '○']).trim().to_string());
                    pc += 1;
                } else if line == "TP" || line == "TH" || line == "TC" || line == "RET" || line.starts_with("CSQ") {
                    break;
                } else if !line.is_empty() && !line.starts_with(':') {
                    // Non-option text after options marks end of the choice block only
                    // when options were already read; otherwise it belongs to the choice.
                    if options.is_empty() {
                        pc += 1;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
            self.pc = pc;
        }
        if options.is_empty() {
            return;
        }
        if !self.auto_choices.is_empty() {
            let pick = self.auto_choices.get(self.auto_choice_pos).copied().unwrap_or(1);
            self.auto_choice_pos += 1;
            let idx = (pick.clamp(1, options.len() as i64) - 1) as usize;
            self.set_var("B", (idx + 1) as i64);
            self.trace_log(&format!("CHOICE {} => {}", idx + 1, options[idx]));
            self.text_lines.clear();
            self.render_novel();
            self.publish();
            return;
        }
        self.text_lines.clear();
        self.render_choice(&options, None);
        self.publish();
        let selected = loop {
            if self.cancelled() {
                return;
            }
            let mut picked = None;
            for ev in self.input.drain() {
                match ev {
                    InputEvent::Press { button: 1, x, y } => {
                        let count = options.len();
                        let top = 560 - (count as i32) * 46;
                        for (i, _) in options.iter().enumerate() {
                            let oy = top + i as i32 * 46;
                            if y >= oy - 4 && y <= oy + 38 && x >= 160 && x <= 640 {
                                picked = Some(i);
                            }
                        }
                    }
                    InputEvent::Key { physical, logical, pressed: true, repeat: false } => {
                        if physical == "Digit1" || logical == "1" {
                            picked = Some(0);
                        } else if physical == "Digit2" || logical == "2" {
                            picked = Some(options.len().min(2) - 1);
                        } else if physical == "Digit3" || logical == "3" {
                            picked = Some(options.len().min(3) - 1);
                        }
                    }
                    _ => {}
                }
            }
            if let Some(i) = picked {
                break i;
            }
            std::thread::sleep(Duration::from_millis(8));
        };
        self.set_var("B", (selected + 1) as i64);
        self.trace_log(&format!("CHOICE {} => {}", selected + 1, options[selected]));
        self.text_lines.clear();
        self.render_novel();
        self.publish();
    }

    fn cmd_if(&mut self, rest: &str) {
        let tokens: Vec<&str> = rest.split_whitespace().collect();
        if tokens.len() < 3 {
            return;
        }
        let lhs = self.eval_value(tokens[0]);
        let op = tokens[1];
        let rhs = self.eval_value(tokens[2]);
        let cond = match op {
            "==" => lhs == rhs,
            "!=" => lhs != rhs,
            "<" => lhs < rhs,
            ">" => lhs > rhs,
            "<=" => lhs <= rhs,
            ">=" => lhs >= rhs,
            _ => false,
        };
        self.trace_log(&format!("  COND {} {} {} => {}", lhs, op, rhs, cond));
        if tokens.len() >= 5 {
            if cond {
                let action = tokens[3..].join(" ");
                if action.starts_with("JMP ") {
                    let target = action.split_whitespace().nth(1).unwrap_or("");
                    self.jump_label(target);
                } else if action.starts_with('$') {
                    self.execute_assignment(&action);
                }
            }
        } else if tokens.len() == 4 {
            // IF $X op $Y action without JMP (rare).
            if cond {
                let action = tokens[3];
                if action.starts_with('$') {
                    // assignment missing? ignore
                }
            }
        }
    }

    fn render_mode(&mut self) {
        match self.mode.clone() {
            Mode::Title => self.render_title(),
            Mode::Sinario => self.render_sinario(),
            Mode::Extra => self.render_extra(),
            Mode::CgGallery => self.render_cg_gallery(),
            Mode::SceneList => self.render_scene_list(),
            Mode::Bgm => self.render_bgm(),
            Mode::Config => self.render_config(),
            Mode::Save | Mode::Load => self.render_save_load(),
            Mode::Dialog => self.render_dialog(),
            Mode::FullCg => self.render_full_cg(),
            Mode::Novel | Mode::Demo => self.render_novel(),
        }
    }

    fn render_background(&mut self, name: &str) {
        self.canvas.fill(0, 0, 0);
        if let Some(img) = self.load_image(name) {
            if img.width() == WIDTH && img.height() == HEIGHT {
                self.canvas.blit(&img, 0, 0, 1.0);
            } else {
                self.canvas.blit_fit(&img, 0, 0, SCREEN_W, SCREEN_H, 1.0);
            }
        }
    }

    fn draw_button(&mut self, name: &str, x: i32, y: i32) {
        if let Some(img) = self.load_image(name) {
            self.canvas.blit(&img, x, y, 1.0);
        }
    }

    fn has_ui(&self, name: &str) -> bool {
        self.data.cgx.contains(name) || self.data.cg.contains(name)
    }

    fn draw_menu_button(&mut self, name: &str, label: &str, x: i32, y: i32) {
        if self.has_ui(name) {
            self.draw_button(name, x, y);
        } else {
            self.canvas.fill_rect(x + 3, y + 10, 58, 44, [45, 42, 44, 235]);
            self.canvas.fill_rect(x + 3, y + 10, 58, 2, [255, 160, 40, 255]);
            self.canvas
                .draw_text(label, x + 7, y + 22, 52.0, 12.0, 16.0, [255, 255, 255, 255], true);
        }
    }

    fn draw_page_tabs(&mut self, pages: usize, current: usize, x0: i32, y: i32, step: i32) {
        for i in 0..pages.min(12) {
            let x = x0 + i as i32 * step;
            let active = i == current;
            let fill = if active { [255, 145, 20, 245] } else { [60, 48, 40, 225] };
            self.canvas.fill_rect(x, y, 26, 22, fill);
            self.canvas.fill_rect(x, y, 26, 1, [255, 220, 160, 200]);
            let text = (i + 1).to_string();
            self.canvas
                .draw_text(&text, x + 7, y + 1, 22.0, 13.0, 16.0, [255, 255, 255, 255], false);
        }
    }

    fn render_title(&mut self) {
        self.render_background("x0000");
        let labels = ["START", "QUICK", "LOAD", "EXTRA", "CONFIG", "EXIT"];
        if !self.has_ui("x0001") {
            let title = self
                .data
                .game_dir
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| "FLYINGSHINE DSF".into());
            self.canvas
                .draw_text(&title, 80, 150, 640.0, 40.0, 52.0, [255, 170, 40, 255], true);
        }
        for (i, label) in labels.iter().enumerate() {
            let name = format!("x000{}", i + 1);
            self.draw_menu_button(&name, label, 14 + i as i32 * 72, 464);
        }
    }

    fn render_sinario(&mut self) {
        self.render_background("x0000");
        let n = self.var("N_SINARIO");
        let total = self.data.route_count.max(1);
        let available = (n + 1).clamp(1, total);
        for i in 0..available {
            let name = format!("x{:04}", 10 + i);
            let label = format!("SCENARIO {}", i + 1);
            self.draw_menu_button(&name, &label, 14 + i as i32 * 72, 464);
        }
        let close = format!("x{:04}", 13);
        self.draw_menu_button(&close, "RETURN", 14 + available as i32 * 72, 464);
    }

    fn render_extra(&mut self) {
        self.render_background("x0000");
        let items = [("x0020", "CG"), ("x0021", "SCENE"), ("x0022", "BGM"), ("x0013", "RETURN")];
        for (i, (name, label)) in items.iter().enumerate() {
            self.draw_menu_button(name, label, 14 + i as i32 * 72, 464);
        }
    }

    fn render_novel(&mut self) {
        self.canvas.fill(self.bg_color[0], self.bg_color[1], self.bg_color[2]);
        for layer in &self.layers {
            if !layer.visible {
                continue;
            }
            let Some(img) = &layer.image else { continue };
            let (w, h) = (img.width() as i32, img.height() as i32);
            if w == SCREEN_W && h == SCREEN_H {
                self.canvas.blit(img, layer.x, layer.y, 1.0);
            } else {
                self.canvas.blit(img, layer.x, layer.y, 1.0);
            }
        }
        // Effects: fade from black, AL flash sequence or impact flash.
        let mut effect_done = false;
        if let Some(effect) = &self.effect {
            let t = effect.start.elapsed().as_secs_f32() / effect.duration.as_secs_f32().max(0.001);
            if t >= 1.0 {
                effect_done = true;
            } else {
                match effect.kind {
                    1 => self.canvas.darken(1.0 - t),
                    3 => self.canvas.fill_rect(0, 0, SCREEN_W, SCREEN_H, [255, 255, 255, ((1.0 - t) * 160.0) as u8]),
                    2 => {
                        if let Some(frame) = self.al_frames.get((t * effect.frames as f32) as usize % effect.frames.max(1)) {
                            // Overlay the recorded flash frame for an instant.
                            self.canvas.flash(frame);
                        }
                    }
                    _ => {}
                }
            }
        }
        if effect_done {
            self.effect = None;
        }
        if self.mode == Mode::Novel && !self.text_lines.is_empty() {
            let text = self.text_lines.join("\n");
            let (origin_x, origin_y, max_width, font_size, line_height) = match self.text_window_type {
                0 => {
                    let top = SCREEN_H - 175;
                    if self.has_ui("x0120") {
                        self.draw_button("x0120", 0, top);
                    } else {
                        self.canvas.fill_rect(0, top, SCREEN_W, 175, [0, 0, 0, 140]);
                        self.canvas.fill_rect(0, top, SCREEN_W, 2, [255, 150, 35, 255]);
                    }
                    (63, top + 29, 674.0, 24.0, 28.0)
                }
                1 => {
                    if self.has_ui("xalpha00") {
                        self.draw_button("xalpha00", 0, 0);
                    } else {
                        self.canvas.darken(0.24);
                    }
                    (63, 48, 674.0, 24.0, 28.0)
                }
                _ => (63, 48, 674.0, 24.0, 28.0),
            };
            let (_, height) = self.canvas.draw_text(
                &text,
                origin_x,
                origin_y,
                max_width,
                font_size,
                line_height,
                [255, 255, 255, 255],
                true,
            );
            let cy = (origin_y as f32 + height + 6.0).min((SCREEN_H - 16) as f32) as i32;
            self.canvas.fill_rect(742, cy, 12, 12, [255, 255, 255, 235]);
        }
    }

    fn render_choice(&mut self, options: &[String], hover: Option<usize>) {
        self.render_novel();
        self.canvas.darken(0.35);
        let count = options.len();
        let top = 560 - count as i32 * 46;
        for (i, option) in options.iter().enumerate() {
            let y = top + i as i32 * 46;
            let bg = if hover == Some(i) { [255, 170, 40, 220] } else { [20, 20, 20, 200] };
            self.canvas.fill_rect(150, y - 4, 500, 42, bg);
            self.canvas.fill_rect(150, y - 4, 3, 42, [255, 180, 60, 255]);
            self.canvas
                .draw_text(option, 170, y, 460.0, 21.0, 30.0, [255, 255, 255, 255], true);
        }
    }

    fn render_dialog(&mut self) {
        self.render_background("x0000");
        self.canvas.darken(0.5);
        self.canvas.fill_rect(170, 230, 460, 150, [25, 25, 30, 235]);
        self.canvas.fill_rect(170, 230, 460, 2, [255, 170, 40, 255]);
        self.canvas
            .draw_text(&self.dialog_text, 200, 260, 400.0, 22.0, 32.0, [255, 255, 255, 255], true);
        self.canvas.fill_rect(350, 330, 100, 34, [230, 120, 20, 255]);
        self.canvas.draw_text("OK", 382, 334, 60.0, 20.0, 28.0, [255, 255, 255, 255], true);
    }

    fn render_save_load(&mut self) {
        let bg = if self.mode == Mode::Save { "x0200" } else { "x0300" };
        self.render_background(bg);
        let page = self.save_page.min(9);
        // Page buttons are 10 circles along the bottom of the background.
        if self.has_ui(bg) {
            if self.has_ui("x0200") {
                self.canvas.draw_text(
                    &format!("PAGE {}", page + 1),
                    430,
                    472,
                    140.0,
                    16.0,
                    20.0,
                    [255, 255, 255, 255],
                    true,
                );
            } else {
                self.draw_page_tabs(10, page, 34, 472, 40);
            }
        } else {
            self.draw_page_tabs(10, page, 34, 472, 40);
        }
        for row in 0..10 {
            let slot = page * 10 + row;
            let y = 30 + row as i32 * 40;
            let entry = self.read_save_summary(slot);
            self.canvas.fill_rect(58, y, 704, 38, [0, 0, 0, 110]);
            let text = match entry {
                Some((label, date)) => format!("{:02}  {}  {}", slot + 1, date, label),
                None => format!("{:02}  ---", slot + 1),
            };
            self.canvas
                .draw_text(&text, 70, y + 7, 650.0, 17.0, 22.0, [255, 255, 255, 255], true);
        }
    }

    fn read_save_summary(&self, slot: usize) -> Option<(String, String)> {
        let json_path = self.save_path(slot);
        let native_path = self.native_save_path(slot);
        let json_time = native_save::file_mtime(&json_path);
        let native_time = native_save::file_mtime(&native_path);
        let use_native = match (json_time, native_time) {
            (Some(j), Some(n)) => n > j,
            (None, Some(_)) => true,
            _ => false,
        };
        if use_native {
            if let Some((label, secs)) = native_save::player_summary(&native_path) {
                return Some((label, format_timestamp(secs)));
            }
        }
        if let Ok(bytes) = std::fs::read(&json_path) {
            if let Ok(data) = serde_json::from_slice::<SaveData>(&bytes) {
                return Some((data.label, format_timestamp(data.saved_at)));
            }
        }
        if !use_native {
            if let Some((label, secs)) = native_save::player_summary(&native_path) {
                return Some((label, format_timestamp(secs)));
            }
        }
        None
    }

    fn render_cg_gallery(&mut self) {
        self.render_background("x0800");
        let entries = self.gallery_entries();
        let per_page = 25;
        let pages = entries.len().div_ceil(per_page).max(1);
        let page = self.gallery_page.min(pages - 1);
        if entries.is_empty() {
            self.canvas
                .draw_text("NO CG DATA", 280, 220, 400.0, 28.0, 36.0, [255, 200, 100, 255], true);
        }
        let start = page * per_page;
        for (idx, entry) in entries.iter().skip(start).take(per_page).enumerate() {
            let col = idx % 5;
            let row = idx / 5;
            let x = 42 + col as i32 * 146;
            let y = 26 + row as i32 * 82;
            let unlocked = self.var(&entry.var) != 0;
            if unlocked {
                if let Some(img) = self.load_image(&entry.image) {
                    let thumb =
                        image::imageops::resize(&*img, 112, 63, image::imageops::FilterType::Triangle);
                    self.canvas.blit(&Arc::new(thumb), x, y, 1.0);
                } else {
                    self.canvas.fill_rect(x, y, 112, 63, [38, 34, 34, 235]);
                }
            } else {
                self.canvas.fill_rect(x, y, 112, 63, [28, 26, 28, 230]);
                self.canvas
                    .draw_text("LOCKED", x + 28, y + 22, 80.0, 13.0, 18.0, [120, 110, 105, 255], true);
            }
            self.canvas.draw_text(
                &format!("{:02}", start + idx + 1),
                x + 2,
                y + 44,
                50.0,
                13.0,
                16.0,
                [255, 220, 120, 255],
                true,
            );
        }
        if !self.has_ui("x0800") {
            self.draw_page_tabs(pages, page, 50, 470, 40);
            self.draw_menu_button("x0013", "RETURN", 690, 464);
        } else if pages > 5 {
            self.draw_page_tabs(pages, page, 50, 470, 40);
        }
    }

    fn gallery_entries(&self) -> Vec<CgEntry> {
        let mut entries = self.data.cg_entries.clone();
        for (key, value) in &self.vars {
            if *value == 0 {
                continue;
            }
            let lower = key.to_ascii_lowercase();
            for start in 0..lower.len() {
                let suffix = &lower[start..];
                if suffix.len() >= 4
                    && suffix.chars().any(|c| c.is_ascii_digit())
                    && (self.data.cg.contains(suffix) || self.data.cgx.contains(suffix))
                {
                    if !entries.iter().any(|entry| entry.image == suffix) {
                        entries.push(CgEntry {
                            var: key.clone(),
                            image: suffix.to_string(),
                        });
                    }
                    break;
                }
            }
        }
        entries
    }

    fn render_scene_list(&mut self) {
        self.render_background("x1000");
        let scenes = self.data.scenes.clone();
        let per_page = 6;
        let pages = scenes.len().div_ceil(per_page).max(1);
        let page = self.scene_page.min(pages - 1);
        if scenes.is_empty() {
            self.canvas
                .draw_text("NO SCENE DATA", 250, 220, 400.0, 28.0, 36.0, [255, 200, 100, 255], true);
        }
        for row in 0..per_page {
            let Some(scene) = scenes.get(page * per_page + row) else { break };
            let y = 46 + row as i32 * 57;
            let asset = format!("x{:04}", 1001 + page * per_page + row);
            let unlocked = scene
                .unlock_var
                .as_ref()
                .is_none_or(|var| self.var(var) != 0);
            if self.has_ui(&asset) {
                if let Some(img) = self.load_image(&asset) {
                    self.canvas.blit(&img, 100, y, 1.0);
                }
            } else {
                self.canvas.fill_rect(100, y, 600, 48, [28, 24, 26, 225]);
                self.canvas.fill_rect(100, y, 600, 2, [255, 150, 35, 255]);
                self.canvas.draw_text(
                    &format!("{:02}  {}", scene.number, scene.label),
                    116,
                    y + 12,
                    560.0,
                    20.0,
                    26.0,
                    [255, 255, 255, 255],
                    true,
                );
            }
            if !unlocked {
                self.canvas.fill_rect(100, y, 600, 50, [0, 0, 0, 165]);
                self.canvas
                    .draw_text("LOCKED", 350, y + 14, 120.0, 18.0, 24.0, [180, 150, 130, 255], true);
            }
        }
        if !self.has_ui("x1000") {
            self.draw_page_tabs(pages, page, 50, 470, 40);
            self.draw_menu_button("x0013", "RETURN", 690, 464);
        } else if pages > 3 {
            self.draw_page_tabs(pages, page, 50, 470, 40);
        }
    }

    fn render_bgm(&mut self) {
        self.render_background("x0900");
        let tracks = self.data.bgm_tracks.clone();
        let per_page = 15;
        let pages = tracks.len().div_ceil(per_page).max(1);
        let page = self.bgm_page.min(pages - 1);
        if let Some(first) = Some(page * per_page)
            && self.bgm_selected < first
        {
            self.bgm_selected = first;
        }
        let local_selected = self.bgm_selected.saturating_sub(page * per_page);
        let show_list = !self.has_ui("x0900") || page > 0;
        if show_list {
            self.canvas.fill_rect(50, 40, 700, 410, [22, 20, 24, 225]);
            if tracks.is_empty() {
                self.canvas
                    .draw_text("NO BGM DATA", 270, 220, 400.0, 26.0, 34.0, [255, 200, 100, 255], true);
            }
            for i in 0..per_page {
                let Some(name) = tracks.get(page * per_page + i) else { break };
                let y = 56 + i as i32 * 25;
                let selected = i == local_selected;
                if selected {
                    self.canvas.fill_rect(60, y - 2, 220, 24, [255, 145, 20, 230]);
                }
                self.canvas.draw_text(
                    name,
                    72,
                    y,
                    200.0,
                    17.0,
                    22.0,
                    [255, 255, 255, 255],
                    true,
                );
            }
        } else if local_selected < per_page {
            let x = 50 + local_selected as i32 * 39;
            let y = 62 + local_selected as i32 * 24;
            if self.has_ui("x0902") {
                self.draw_button("x0902", x, y);
            } else {
                self.canvas.fill_rect(x, y, 180, 25, [255, 145, 20, 160]);
            }
        }
        let buttons = [
            ("x0911", "STOP"),
            ("x0912", "BACK"),
            ("x0913", "PLAY"),
            ("x0914", "NEXT"),
            ("x0915", "AUTO"),
        ];
        for (i, (name, label)) in buttons.iter().enumerate() {
            self.draw_menu_button(name, label, 12 + i as i32 * 70, 464);
        }
        let current = tracks.get(self.bgm_selected).map(String::as_str).unwrap_or("-");
        self.canvas.draw_text(
            &format!("{}  {}/{}", current, page + 1, pages),
            372,
            484,
            210.0,
            15.0,
            20.0,
            [255, 255, 255, 255],
            true,
        );
    }

    fn render_config(&mut self) {
        self.render_background("x0400");
        let ranges = [5, 5, 5, 5, 1, 5, 5, 1];
        let labels = [
            "TEXT SPEED", "VOICE", "BGM", "SE", "EFFECT",
            "AUTO SPEED", "PAGE WAIT", "AUTO FX",
        ];
        let positions = [(0, 0), (0, 1), (0, 2), (0, 3), (0, 4), (1, 0), (1, 4), (1, 5)];
        if !self.has_ui("x0400") {
            for (i, label) in labels.iter().enumerate() {
                let y = 80 + i as i32 * 34;
                self.canvas.draw_text(
                    &format!("{} : {}", label, self.config_values[i].clamp(0, ranges[i])),
                    80,
                    y,
                    600.0,
                    20.0,
                    28.0,
                    [255, 255, 255, 255],
                    true,
                );
            }
        } else {
            for (i, (side, row)) in positions.iter().enumerate() {
                let val = self.config_values[i].clamp(0, ranges[i]);
                let y = 58 + row * 22;
                if ranges[i] == 1 {
                    let on = val == 1;
                    let x = if *side == 0 {
                        if on { 218 } else { 296 }
                    } else if on {
                        574
                    } else {
                        648
                    };
                    self.canvas.fill_rect(x, y - 3, 58, 23, [255, 135, 20, 235]);
                    self.canvas.draw_text(
                        if on { "ON" } else { "OFF" },
                        x + 12,
                        y - 1,
                        48.0,
                        15.0,
                        20.0,
                        [255, 255, 255, 255],
                        false,
                    );
                } else {
                    let base_x = if *side == 0 { 229 } else { 572 };
                    let x = base_x + val as i32 * 20;
                    self.canvas.fill_rect(x - 2, y - 2, 21, 22, [255, 135, 20, 240]);
                    self.canvas.draw_text(
                        &val.to_string(),
                        x + 3,
                        y - 1,
                        20.0,
                        15.0,
                        20.0,
                        [255, 255, 255, 255],
                        false,
                    );
                }
            }
        }
        if !self.has_ui("x0400") {
            let buttons = [("x0480", "RETURN"), ("x0481", "RESET"), ("x0482", "CANCEL")];
            for (i, (name, label)) in buttons.iter().enumerate() {
                self.draw_menu_button(name, label, 570 + i as i32 * 70, 464);
            }
        }
    }

    fn apply_config(&mut self) {
        let to_gain = |value: i64| (value.clamp(0, 5) as f32) / 5.0;
        self.audio.send(AudioCommand::SetVolumes {
            bgm: to_gain(self.config_values[2]),
            se: to_gain(self.config_values[3]),
            voice: to_gain(self.config_values[1]),
        });
    }

    fn reset_config(&mut self) {
        self.config_values = [2, 2, 2, 2, 1, 2, 2, 1];
        self.apply_config();
    }

    fn auto_delay_ms(&self) -> u64 {
        let speed = self.config_values[5].clamp(0, 5) as u64;
        let wait = self.config_values[6].clamp(0, 5) as u64;
        2000u64.saturating_sub(speed * 250).saturating_add(wait * 100)
    }

    fn play_selected_bgm(&mut self) {
        let tracks = self.data.bgm_tracks.len();
        let base = self.data.bgm_tracks.get(self.bgm_selected).cloned();
        self.trace_log(&format!(
            "BGM PLAY selected={} tracks={} base={:?}",
            self.bgm_selected, tracks, base
        ));
        let Some(base) = base else { return };
        if let Some(bytes) = self.data.bgm_bytes_base(&base) {
            self.trace_log(&format!("BGM BYTES {} +{}", base, bytes.len()));
            self.bgm_name = Some(base);
            self.audio.send(AudioCommand::Bgm { bytes: Some(bytes) });
        } else {
            self.trace_log(&format!("BGM MISSING {}", base));
        }
    }

    fn render_full_cg(&mut self) {
        self.canvas.fill(0, 0, 0);
        let name = self.full_image.clone();
        if let Some(name) = name {
            if let Some(img) = self.load_image(&name) {
                self.canvas.blit_fit(&img, 0, 0, SCREEN_W, SCREEN_H, 1.0);
            }
        }
    }

    fn start_story(&mut self, slot: i64) {
        self.vars.insert("B".into(), slot);
        self.vars.insert("KAISOU".into(), 0);
        self.text_lines.clear();
        self.text_window_type = 1;
        self.voice_page_active = false;
        self.wait_kind = None;
        self.pending_load_resume = None;
        self.pending_movie = None;
        self.effect = None;
        self.al_frames.clear();
        self.bgm_name = None;
        self.audio.send(AudioCommand::StopBgm);
        self.audio.send(AudioCommand::StopSe);
        self.audio.send(AudioCommand::StopVoice);
        for layer in &mut self.layers {
            layer.visible = false;
        }
        self.bg_color = [0, 0, 0];
        self.mode = Mode::Novel;
        self.start_script("scr");
    }

    fn load_save_slot(&mut self, slot: usize) -> bool {
        let json_path = self.save_path(slot);
        let native_path = self.native_save_path(slot);
        let json_time = native_save::file_mtime(&json_path);
        let native_time = native_save::file_mtime(&native_path);
        let prefer_native = match (json_time, native_time) {
            (Some(j), Some(n)) => n > j,
            (None, Some(_)) => true,
            _ => false,
        };
        let order = if prefer_native { [true, false] } else { [false, true] };
        for native_first in order {
            if native_first {
                if let Some(data) = self.read_native_save(slot) {
                    return self.apply_save_data(data);
                }
            } else if let Ok(bytes) = std::fs::read(&json_path) {
                if let Ok(data) = serde_json::from_slice::<SaveData>(&bytes) {
                    return self.apply_save_data(data);
                }
            }
        }
        false
    }

    fn apply_save_data(&mut self, data: SaveData) -> bool {
        if !self.data.scripts.contains_key(&data.current_file) {
            return false;
        }
        self.vars = data.vars;
        self.current_file = Some(data.current_file);
        self.pc = data.pc;
        self.call_stack = data.call_stack;
        self.layers = std::array::from_fn(|_| Layer::new());
        for (i, saved) in data.layers.iter().take(7).enumerate() {
            let image = saved.image.as_ref().and_then(|n| self.load_image(n));
            self.layers[i] = Layer {
                name: saved.image.clone(),
                image,
                visible: saved.visible,
                x: saved.x,
                y: saved.y,
            };
        }
        self.bg_color = data.bg_color;
        self.text_lines = data.text_lines;
        self.text_window_type = data.window_type;
        self.voice_page_active = false;
        self.audio.send(AudioCommand::StopVoice);
        self.bgm_name = data.bgm.clone();
        if let Some(name) = &data.bgm {
            if let Some(bytes) = self.data.bgm_bytes(name) {
                self.audio.send(AudioCommand::Bgm { bytes: Some(bytes) });
            }
        }
        self.pending_load_resume =
            Some(if data.wait_kind == 1 { TextWaitKind::Hold } else { TextWaitKind::Page });
        self.mode = Mode::Novel;
        self.render_novel();
        self.publish();
        true
    }

    fn native_script_key(&self, name: &str) -> Option<String> {
        let base = name.rsplit(['\\', '/']).next().unwrap_or(name).to_ascii_lowercase();
        let key = if base.ends_with(".dsf") {
            base
        } else {
            format!("{base}.dsf")
        };
        self.data.scripts.contains_key(&key).then_some(key)
    }

    fn read_native_save(&self, slot: usize) -> Option<SaveData> {
        let path = self.native_save_path(slot);
        let bytes = std::fs::read(&path).ok()?;
        let player = native_save::parse_player(&bytes)?;
        let saved_at = native_save::file_mtime(&path).unwrap_or(0);
        let mut vars: BTreeMap<String, i64> =
            self.data.defs.iter().map(|(k, v)| (k.clone(), *v)).collect();
        for (k, v) in &self.profile.vars {
            if self.data.defs.contains_key(k) {
                vars.insert(k.clone(), *v);
            }
        }
        let mut present = std::collections::HashSet::new();
        for rec in &player.records {
            let key = rec.name.trim_start_matches('$').to_ascii_uppercase();
            if self.data.defs.contains_key(&key) {
                present.insert(key.clone());
                vars.insert(key, rec.value as i64);
            }
        }
        // Original player saves only carry player.def records. Reset system
        // variables that are absent, then recover the route from the script
        // stack so scr_a/scr_b/scr_c resumes on the right branch.
        for (key, kind) in &self.data.var_types {
            if *kind == 1 && !present.contains(key) {
                vars.insert(key.clone(), self.data.defs.get(key).copied().unwrap_or(0));
            }
        }
        if let Some(route) = infer_route_from_names(&player.names[..=player.callers.len()]) {
            vars.insert("B".into(), route);
        }
        vars.insert("KAISOU".into(), 0);

        let mut call_stack = Vec::with_capacity(player.callers.len());
        for (i, frame) in player.callers.iter().enumerate() {
            let name = player.names.get(i)?;
            let key = self.native_script_key(name)?;
            let script = self.data.scripts.get(&key)?;
            call_stack.push((key, script.pc_from_raw(frame.cursor as usize)));
        }
        let current_file = self.native_script_key(&player.current_name)?;
        let script = self.data.scripts.get(&current_file)?;
        let pc = script.pc_from_raw(player.current.cursor as usize);
        let wait_kind = if pc > 0 {
            let cmd = command_token(&script.lines[pc - 1]);
            cmd.eq_ignore_ascii_case("TH")
        } else {
            false
        };
        let text_lines = native_page_text(script, pc);
        let stem = current_file.trim_end_matches(".dsf");
        let snippet: String = text_lines.join(" ").chars().take(24).collect();
        let label = if snippet.is_empty() {
            format!("{stem} native")
        } else {
            format!("{stem} {snippet}")
        };
        let layers = player
            .layers
            .iter()
            .map(|layer| LayerSaved {
                image: (!layer.name.is_empty()).then(|| layer.name.clone()),
                visible: layer.visible,
                x: layer.x,
                y: layer.y,
            })
            .collect();
        Some(SaveData {
            version: 1,
            saved_at,
            label,
            current_file,
            pc,
            call_stack,
            vars,
            layers,
            bg_color: [0, 0, 0],
            text_lines,
            wait_kind: u8::from(wait_kind),
            window_type: match player.window_style {
                0 => 0,
                1 => 1,
                _ => 2,
            },
            bgm: None,
            saved_canvas_png: None,
        })
    }

    fn save_slot(&mut self, slot: usize) {
        let Some(wait_kind) = self.wait_kind else {
            return;
        };
        let (file, pc, stack) = match (&self.current_file, self.pc) {
            (Some(f), pc) => (f.clone(), pc, self.call_stack.clone()),
            _ => return,
        };
        let layers: Vec<LayerSaved> = self
            .layers
            .iter()
            .map(|l| LayerSaved {
                image: l.name.clone(),
                visible: l.visible,
                x: l.x,
                y: l.y,
            })
            .collect();
        let stem = self.current_file.as_deref().unwrap_or("").trim_end_matches(".dsf");
        let snippet: String = self.text_lines.join(" ").chars().take(24).collect();
        let label = if snippet.is_empty() {
            stem.to_string()
        } else {
            format!("{} {}", stem, snippet)
        };
        let data = SaveData {
            version: 1,
            saved_at: SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),
            label,
            current_file: file,
            pc,
            call_stack: stack,
            vars: self.vars.clone(),
            layers,
            bg_color: self.bg_color,
            text_lines: self.text_lines.clone(),
            wait_kind: if wait_kind == TextWaitKind::Hold { 1 } else { 0 },
            window_type: self.text_window_type,
            bgm: self.bgm_name.clone(),
            saved_canvas_png: None,
        };
        let dir = self.data.game_dir.join(".shinki").join("flyingshine");
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(bytes) = serde_json::to_vec(&data) {
            let _ = std::fs::write(self.save_path(slot), bytes);
        }
        self.write_native_save(slot, &data);
        self.flush_profile();
    }

    fn write_native_save(&self, slot: usize, data: &SaveData) {
        let Some(current_script) = self.data.scripts.get(&data.current_file) else {
            return;
        };
        let mut values = data.vars.clone();
        for (key, value) in native_save::timestamp_vars(data.saved_at) {
            values.insert(key.to_string(), value);
        }
        let mut keys: Vec<String> = self
            .data
            .var_types
            .iter()
            .filter(|(_, kind)| matches!(**kind, 1 | 4))
            .map(|(key, _)| key.clone())
            .collect();
        keys.sort();
        let records: Vec<Record> = keys
            .into_iter()
            .map(|key| {
                let value = values
                    .get(&key)
                    .copied()
                    .unwrap_or_else(|| self.data.defs.get(&key).copied().unwrap_or(0));
                Record {
                    kind: 4,
                    value: value as i32,
                    name: key,
                }
            })
            .collect();
        let export_pc = native_export_pc(current_script, data.pc);
        let cursor = current_script.raw_cursor_for_pc(export_pc);
        let current = FrameState {
            cursor: cursor.min(u32::MAX as usize) as u32,
            len: current_script.raw_len.min(u32::MAX as usize) as u32,
            line: current_script.raw_line_number(cursor),
        };
        let mut callers = Vec::with_capacity(data.call_stack.len());
        for (file, pc) in &data.call_stack {
            let Some(script) = self.data.scripts.get(file) else {
                return;
            };
            let cursor = script.raw_after_pc(*pc);
            callers.push((
                file.clone(),
                FrameState {
                    cursor: cursor.min(u32::MAX as usize) as u32,
                    len: script.raw_len.min(u32::MAX as usize) as u32,
                    line: script.raw_line_number(cursor),
                },
            ));
        }
        if callers.len() > 7 {
            return;
        }
        let layers: Vec<LayerState> = data
            .layers
            .iter()
            .map(|layer| LayerState {
                name: layer.image.clone().unwrap_or_default(),
                visible: layer.visible,
                x: layer.x,
                y: layer.y,
            })
            .collect();
        let export = PlayerExport {
            records: &records,
            callers: &callers,
            current_name: &data.current_file,
            current,
            window_style: match data.window_type {
                0 => 0,
                1 => 1,
                _ => 2,
            },
            layers: &layers,
        };
        let _ = native_save::write_player(&self.native_save_path(slot), &export);
    }

    fn quick_save(&mut self) {
        self.save_slot(100);
    }

    fn quick_load(&mut self) -> bool {
        self.load_save_slot(100)
    }

    fn latest_save_slot(&self) -> Option<usize> {
        let mut best: Option<(u64, usize)> = None;
        for slot in 0..=101 {
            let mut time: Option<u64> = None;
            for path in [self.save_path(slot), self.native_save_path(slot)] {
                if let Some(t) = native_save::file_mtime(&path) {
                    time = Some(time.map_or(t, |old| old.max(t)));
                }
            }
            if let Some(t) = time {
                if best.is_none_or(|(best_time, _)| t >= best_time) {
                    best = Some((t, slot));
                }
            }
        }
        best.map(|(_, slot)| slot)
    }

    fn show_dialog(&mut self, text: &str, return_mode: Option<Mode>) {
        self.dialog_text = text.to_string();
        self.dialog_return = return_mode;
        self.mode = Mode::Dialog;
        self.render_dialog();
        self.publish();
    }

    fn render_ingame_menu(&mut self) {
        self.render_novel();
        self.canvas.darken(0.55);
        self.canvas.fill_rect(280, 120, 240, 360, [20, 20, 24, 235]);
        self.canvas.fill_rect(280, 120, 240, 2, [255, 170, 40, 255]);
        let items = ["SAVE", "LOAD", "AUTO", "CONFIG", "TITLE", "RETURN"];
        for (i, item) in items.iter().enumerate() {
            let y = 150 + i as i32 * 50;
            self.canvas.fill_rect(310, y, 180, 36, [50, 45, 45, 230]);
            self.canvas.draw_text(item, 370, y + 4, 160.0, 20.0, 28.0, [255, 255, 255, 255], true);
        }
    }

    fn in_game_menu(&mut self) -> u8 {
        self.menu_open = true;
        self.render_ingame_menu();
        self.publish();
        let choice = loop {
            if self.cancelled() {
                return 0;
            }
            let mut picked = None;
            for ev in self.input.drain() {
                match ev {
                    InputEvent::Press { button: 1, x, y } => {
                        for i in 0..6 {
                            let oy = 150 + i as i32 * 50;
                            if x >= 310 && x <= 490 && y >= oy && y <= oy + 36 {
                                picked = Some(i);
                            }
                        }
                        if x < 280 || x > 520 || y < 120 || y > 480 {
                            picked = Some(5);
                        }
                    }
                    InputEvent::Key { physical, pressed: true, repeat: false, .. } => {
                        if physical == "Escape" {
                            picked = Some(5);
                        }
                    }
                    InputEvent::Press { button: 2, .. } => picked = Some(5),
                    _ => {}
                }
            }
            if let Some(p) = picked {
                break p;
            }
            std::thread::sleep(Duration::from_millis(8));
        };
        self.menu_open = false;
        match choice {
            0 => {
                let previous_mode = self.mode.clone();
                self.mode = Mode::Save;
                loop {
                    self.render_save_load();
                    self.publish();
                    let Some((x, y)) = self.wait_ui_click() else {
                        self.mode = previous_mode;
                        return 0;
                    };
                    if y >= 458 && y < 532 && x >= 660 {
                        self.mode = previous_mode;
                        return 0;
                    }
                    if y >= 458 && y < 532 && x >= 20 && x < 470 {
                        self.save_page = (((x - 30) / 41).clamp(0, 9)) as usize;
                        continue;
                    }
                    if x >= 55 && x <= 765 && y >= 26 && y < 430 {
                        let slot = self.save_page * 10 + ((y - 26) / 40).clamp(0, 9) as usize;
                        self.save_slot(slot);
                        continue;
                    }
                }
            }
            1 => {
                let previous_mode = self.mode.clone();
                self.mode = Mode::Load;
                loop {
                    self.render_save_load();
                    self.publish();
                    let Some((x, y)) = self.wait_ui_click() else {
                        self.mode = previous_mode;
                        return 0;
                    };
                    if y >= 458 && y < 532 && x >= 660 {
                        self.mode = previous_mode;
                        return 0;
                    }
                    if y >= 458 && y < 532 && x >= 20 && x < 470 {
                        self.save_page = (((x - 30) / 41).clamp(0, 9)) as usize;
                        continue;
                    }
                    if x >= 55 && x <= 765 && y >= 26 && y < 430 {
                        let slot = self.save_page * 10 + ((y - 26) / 40).clamp(0, 9) as usize;
                        if self.load_save_slot(slot) {
                            return 4;
                        }
                        self.render_save_load();
                        self.canvas.fill_rect(200, 250, 400, 84, [20, 20, 24, 238]);
                        self.canvas.draw_text(
                            "该存档为空。",
                            236,
                            276,
                            340.0,
                            20.0,
                            28.0,
                            [255, 255, 255, 255],
                            true,
                        );
                        self.publish();
                        let _ = self.wait_ui_click();
                    }
                }
            }
            2 => {
                self.auto_advance = !self.auto_advance;
                0
            }
            3 => 3, // configuration screen
            4 => 1, // title
            _ => 0,
        }
    }

    /// Blocking idle loop for menu / title modes. Returns when a script starts.
    fn run_ui_idle(&mut self) {
        loop {
            if self.cancelled() {
                return;
            }
            if self.current_file.is_some() {
                return;
            }
            if let Some(kind) = self.pending_load_resume {
                self.pending_load_resume = None;
                self.wait_kind = Some(kind);
                self.render_novel();
                self.publish();
                // Wait for the first click on the restored page.
                self.cmd_text_wait_resume(kind);
                if self.current_file.is_some() {
                    return;
                }
                continue;
            }
            match self.mode.clone() {
                Mode::Title => {
                    self.render_title();
                    self.publish();
                    match self.wait_ui_click() {
                        Some((x, y)) => {
                            if y >= 464 && y < 528 {
                                let idx = (x - 14) / 72;
                                if (0..6).contains(&idx) && (x - 14) % 72 < 64 {
                                    match idx {
                                        0 => {
                                            self.mode = Mode::Sinario;
                                            continue;
                                        }
                                        1 => {
                                            if let Some(slot) = self.latest_save_slot() {
                                                if self.load_save_slot(slot) {
                                                    continue;
                                                }
                                            }
                                            self.show_dialog("没有可读取的存档。", Some(Mode::Title));
                                        }
                                        2 => {
                                            self.return_mode = Some(Mode::Title);
                                            self.mode = Mode::Load;
                                            self.save_page = 0;
                                        }
                                        3 => {
                                            self.mode = Mode::Extra;
                                        }
                                        4 => {
                                            self.return_mode = Some(Mode::Title);
                                            self.mode = Mode::Config;
                                        }
                                        _ => {
                                            // EXIT: show confirmation.
                                            self.show_dialog("已退出到标题。可直接关闭窗口。", Some(Mode::Title));
                                        }
                                    }
                                }
                            }
                        }
                        None => return,
                    }
                }
                Mode::Sinario => {
                    self.render_sinario();
                    self.publish();
                    if let Some((x, y)) = self.wait_ui_click() {
                        if y >= 464 && y < 528 {
                            let total = self.data.route_count.max(1);
                            let available = (self.var("N_SINARIO") + 1).clamp(1, total) as i32;
                            let idx = (x - 14) / 72;
                            if (0..=available).contains(&idx) && (x - 14) % 72 < 64 {
                                if idx < available {
                                    self.start_story(i64::from(idx + 1));
                                    return;
                                } else {
                                    self.mode = Mode::Title;
                                }
                            }
                        }
                    }
                }
                Mode::Extra => {
                    self.render_extra();
                    self.publish();
                    if let Some((x, y)) = self.wait_ui_click() {
                        if y >= 464 && y < 528 {
                            let idx = (x - 14) / 72;
                            if (0..4).contains(&idx) {
                                match idx {
                                    0 => {
                                        self.mode = Mode::CgGallery;
                                        self.gallery_page = 0;
                                    }
                                    1 => {
                                        self.mode = Mode::SceneList;
                                        self.scene_page = 0;
                                    }
                                    2 => {
                                        self.mode = Mode::Bgm;
                                        self.bgm_page = 0;
                                        self.bgm_selected = 0;
                                    }
                                    _ => self.mode = Mode::Title,
                                }
                            }
                        }
                    }
                }
                Mode::CgGallery => {
                    self.render_cg_gallery();
                    self.publish();
                    if let Some((x, y)) = self.wait_ui_click() {
                        let entries = self.gallery_entries();
                        let per_page = 25;
                        let pages = entries.len().div_ceil(per_page).max(1);
                        let page = self.gallery_page.min(pages - 1);
                        if y >= 458 && y < 532 {
                            if x >= 660 {
                                self.mode = Mode::Extra;
                            } else if x >= 20 && x < 460 {
                                self.gallery_page =
                                    (((x - 45) / 40).clamp(0, pages.saturating_sub(1) as i32)) as usize;
                            }
                        } else {
                            let start = page * per_page;
                            for (idx, entry) in entries.iter().skip(start).take(per_page).enumerate() {
                                let col = idx % 5;
                                let row = idx / 5;
                                let bx = 42 + col as i32 * 146;
                                let by = 26 + row as i32 * 82;
                                if x >= bx && x < bx + 112 && y >= by && y < by + 63 {
                                    if self.var(&entry.var) != 0 {
                                        self.full_image = Some(entry.image.clone());
                                        self.mode = Mode::FullCg;
                                    }
                                    break;
                                }
                            }
                        }
                    }
                }
                Mode::FullCg => {
                    self.render_full_cg();
                    self.publish();
                    if self.wait_ui_click().is_some() {
                        self.mode = Mode::CgGallery;
                    }
                }
                Mode::SceneList => {
                    self.render_scene_list();
                    self.publish();
                    if let Some((x, y)) = self.wait_ui_click() {
                        if y >= 458 && y < 532 {
                            if x >= 660 {
                                self.mode = Mode::Extra;
                            } else if x >= 20 && x < 300 {
                                let pages = self.data.scenes.len().div_ceil(6).max(1);
                                self.scene_page =
                                    (((x - 45) / 40).clamp(0, pages.saturating_sub(1) as i32)) as usize;
                            }
                        } else if x >= 100 && x < 700 && y >= 46 && y < 400 {
                            let scenes = self.data.scenes.clone();
                            let pages = scenes.len().div_ceil(6).max(1);
                            let page = self.scene_page.min(pages - 1);
                            let row = ((y - 46) / 57).clamp(0, 5) as usize;
                            if let Some(scene) = scenes.get(page * 6 + row) {
                                let unlocked = scene
                                    .unlock_var
                                    .as_ref()
                                    .is_none_or(|var| self.var(var) != 0);
                                if unlocked {
                                    self.vars.insert("KAISOU".into(), 1);
                                    self.vars.insert("B".into(), scene.number);
                                    self.vars.insert("CIA".into(), 0);
                                    self.text_lines.clear();
                                    self.text_window_type = 1;
                                    self.voice_page_active = false;
                                    self.wait_kind = None;
                                    self.effect = None;
                                    self.al_frames.clear();
                                    self.pending_movie = None;
                                    self.bgm_name = None;
                                    self.audio.send(AudioCommand::StopBgm);
                                    self.audio.send(AudioCommand::StopSe);
                                    self.audio.send(AudioCommand::StopVoice);
                                    for layer in &mut self.layers {
                                        layer.visible = false;
                                    }
                                    self.bg_color = [0, 0, 0];
                                    self.mode = Mode::Novel;
                                    self.start_script("zkaisou");
                                    return;
                                }
                            }
                        }
                    }
                }
                Mode::Bgm => {
                    self.render_bgm();
                    self.publish();
                    if let Some((x, y)) = self.wait_ui_click() {
                        if y >= 458 && y < 532 {
                            let tracks = self.data.bgm_tracks.clone();
                            if x < 80 {
                                self.bgm_name = None;
                                self.audio.send(AudioCommand::StopBgm);
                            } else if x < 150 {
                                self.mode = Mode::Extra;
                            } else if x < 220 {
                                self.play_selected_bgm();
                            } else if x < 290 {
                                if !tracks.is_empty() {
                                    self.bgm_selected = (self.bgm_selected + 1) % tracks.len();
                                    self.bgm_page = self.bgm_selected / 15;
                                }
                            } else if x < 360 {
                                self.play_selected_bgm();
                            }
                        } else if y >= 50 && y < 455 && x >= 50 && x < 760 {
                            let tracks = self.data.bgm_tracks.clone();
                            let pages = tracks.len().div_ceil(15).max(1);
                            let page = self.bgm_page.min(pages - 1);
                            let local = if self.has_ui("x0900") && page == 0 {
                                let mut best = 0usize;
                                let mut best_distance = i64::MAX;
                                for candidate in 0..15.min(tracks.len()) {
                                    let cx = 60 + candidate as i32 * 39;
                                    let cy = 55 + candidate as i32 * 24;
                                    let distance = i64::from(x - cx).pow(2) + i64::from(y - cy).pow(2);
                                    if distance < best_distance {
                                        best_distance = distance;
                                        best = candidate;
                                    }
                                }
                                best
                            } else {
                                ((y - 50) / 25).clamp(0, 14) as usize
                            };
                            let idx = page * 15 + local;
                            if idx < tracks.len() {
                                self.bgm_selected = idx;
                            }
                        }
                    }
                }
                Mode::Config => {
                    self.run_config_screen();
                    self.exit_config();
                    continue;
                }
                Mode::Save => {
                    self.render_save_load();
                    self.publish();
                    if let Some((x, y)) = self.wait_ui_click() {
                        if y >= 458 && y < 532 && x >= 20 && x < 470 {
                            self.save_page = (((x - 30) / 41).clamp(0, 9)) as usize;
                            continue;
                        }
                        if y >= 458 && y < 532 && x >= 660 {
                            self.mode = self.return_mode.take().unwrap_or(Mode::Title);
                            continue;
                        }
                        if x >= 55 && x <= 765 && y >= 26 && y < 430 {
                            let slot = self.save_page * 10 + ((y - 26) / 40).clamp(0, 9) as usize;
                            self.save_slot(slot);
                            self.mode = self.return_mode.take().unwrap_or(Mode::Title);
                        }
                    }
                }
                Mode::Load => {
                    self.render_save_load();
                    self.publish();
                    if let Some((x, y)) = self.wait_ui_click() {
                        if y >= 458 && y < 532 && x >= 20 && x < 470 {
                            self.save_page = (((x - 30) / 41).clamp(0, 9)) as usize;
                            continue;
                        }
                        if y >= 458 && y < 532 && x >= 660 {
                            self.mode = self.return_mode.take().unwrap_or(Mode::Title);
                            continue;
                        }
                        if x >= 55 && x <= 765 && y >= 26 && y < 430 {
                            let slot = self.save_page * 10 + ((y - 26) / 40).clamp(0, 9) as usize;
                            if self.load_save_slot(slot) {
                                return;
                            }
                            self.show_dialog("该存档为空。", Some(Mode::Load));
                        }
                    }
                }
                Mode::Dialog => {
                    self.render_dialog();
                    self.publish();
                    if self.wait_ui_click().is_some() {
                        let back = self.dialog_return.take();
                        self.mode = back.unwrap_or(Mode::Title);
                    }
                }
                Mode::Novel | Mode::Demo => {
                    // Restored save with no active script and no pending resume.
                    self.current_file = None;
                    self.mode = Mode::Title;
                }
            }
        }
    }

    fn cmd_text_wait_resume(&mut self, kind: TextWaitKind) {
        // Same wait loop as cmd_text_wait, without executing an instruction.
        self.cmd_text_wait(kind);
    }
    fn commit_config(&mut self) {
        self.profile.config = Some(self.config_values);
        self.profile_dirty = true;
        self.flush_profile();
    }

    fn run_config_screen(&mut self) {
        let backup = self.config_values;
        loop {
            if self.cancelled() {
                self.config_values = backup;
                self.apply_config();
                return;
            }
            self.render_config();
            self.publish();
            let Some((x, y)) = self.wait_ui_click() else {
                self.config_values = backup;
                self.apply_config();
                return;
            };
            if y >= 455 && y < 532 {
                if x >= 575 && x < 640 {
                    self.commit_config();
                    return;
                } else if x >= 640 && x < 708 {
                    self.reset_config();
                    continue;
                } else if x >= 708 && x < 776 {
                    self.config_values = backup;
                    self.apply_config();
                    return;
                }
                continue;
            }
            let ranges = [5, 5, 5, 5, 1, 5, 5, 1];
            let row = ((y - 54) / 22).clamp(0, 10) as usize;
            let setting = if x < 410 && y >= 54 && row < 5 {
                Some(row)
            } else if x >= 410 && x < 720 && y >= 54 {
                match row {
                    0 => Some(5),
                    4 => Some(6),
                    5 => Some(7),
                    _ => None,
                }
            } else {
                None
            };
            if let Some(idx) = setting {
                self.config_values[idx] = (self.config_values[idx] + 1) % (ranges[idx] + 1);
                self.apply_config();
            }
        }
    }

    fn exit_config(&mut self) {
        self.mode = self.return_mode.take().unwrap_or(Mode::Title);
    }

    fn wait_ui_click(&mut self) -> Option<(i32, i32)> {
        loop {
            if self.cancelled() {
                return None;
            }
            for ev in self.input.drain() {
                match ev {
                    InputEvent::Press { button: 1, x, y } => return Some((x, y)),
                    InputEvent::Key { physical, logical, pressed: true, repeat: false } => {
                        if physical == "Enter" || logical == "Enter" {
                            return Some((400, 500));
                        } else if physical == "Escape" {
                            return Some((760, 560));
                        }
                    }
                    _ => {}
                }
            }
            std::thread::sleep(Duration::from_millis(8));
        }
    }

    fn error_dialog(&mut self, text: &str) {
        self.show_dialog(text, Some(Mode::Title));
    }
}

fn s_key(_data: &GameData, name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".dsf") {
        lower
    } else {
        format!("{lower}.dsf")
    }
}

fn script_key_for(data: &GameData, name: &str) -> Option<String> {
    let key = s_key(data, name);
    data.scripts.contains_key(&key).then_some(key)
}

fn parse_ints(rest: &str) -> Vec<i64> {
    rest.split_whitespace()
        .filter_map(|v| v.parse::<i64>().ok())
        .collect()
}

fn load_profile(game_dir: &Path) -> Profile {
    let path = game_dir.join(".shinki").join("flyingshine").join("profile.json");
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn import_native_profile(
    data: &GameData,
    game_dir: &Path,
    profile_mtime: Option<u64>,
    profile: &mut Profile,
) -> bool {
    let mut changed = false;
    for (file, kind) in [("global.dat", 2u8), ("omake.dat", 3u8)] {
        let path = game_dir.join(file);
        let Some(records) = native_save::read_record_file(&path) else {
            continue;
        };
        let file_mtime = native_save::file_mtime(&path).unwrap_or(0);
        let fresh = profile_mtime.is_none_or(|profile_time| file_mtime > profile_time);
        for rec in records {
            let key = rec.name.trim_start_matches('$').to_ascii_uppercase();
            if data.var_types.get(&key).copied() != Some(kind) {
                continue;
            }
            let value = rec.value as i64;
            let apply = if fresh {
                true
            } else {
                profile.vars.get(&key).is_none_or(|old| *old < value)
            };
            if apply && profile.vars.get(&key).copied() != Some(value) {
                profile.vars.insert(key, value);
                changed = true;
            }
        }
    }
    changed
}

fn infer_route_from_names(names: &[String]) -> Option<i64> {
    for name in names {
        let base = name
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(name)
            .to_ascii_lowercase();
        match base.trim_end_matches(".dsf") {
            "scr_a" => return Some(1),
            "scr_b" => return Some(2),
            "scr_c" => return Some(3),
            _ => {}
        }
    }
    None
}

fn command_token(line: &str) -> &str {
    line.trim().split_whitespace().next().unwrap_or("")
}

fn is_native_boundary(cmd: &str) -> bool {
    [
        "TP", "TH", "TC", "CSQ", "CALL", "RET", "JF", "JMP", "SWITCH",
    ]
    .iter()
    .any(|name| cmd.eq_ignore_ascii_case(name))
}

/// When exporting a wait checkpoint, point the original VM at the first text
/// line of the current page so it can redraw the text before hitting TP/TH
/// without replaying side-effect commands from earlier in the page.
fn native_export_pc(script: &Script, pc: usize) -> usize {
    if pc == 0 {
        return 0;
    }
    let wait_cmd = command_token(&script.lines[pc - 1]);
    if !wait_cmd.eq_ignore_ascii_case("TP") && !wait_cmd.eq_ignore_ascii_case("TH") {
        return pc;
    }
    let mut start = 0usize;
    let mut i = pc - 1;
    while i > 0 {
        i -= 1;
        if is_native_boundary(command_token(&script.lines[i])) {
            start = i + 1;
            break;
        }
    }
    for idx in start..pc {
        if is_native_text_line(&script.lines[idx]) {
            return idx;
        }
    }
    pc
}

fn is_native_command(cmd: &str) -> bool {
    [
        "WOPEN", "WCLOSE", "GL", "GS", "GI", "GO", "GP", "AL", "SEF", "SEF109", "BC", "TS",
        "TWS", "TWP", "TL", "TP", "TH", "TC", "TN", "CSQ", "IF", "JMP", "CALL", "RET", "JF",
        "WT", "WVP", "WVS", "MVP", "MVS", "TEXT", "FSZ", "FCO", "SCL", "SCM", "GD", "GR",
        "GEF", "CIN", "CR", "CP", "AD", "AS", "AE", "AR", "SWITCH", "CH", ">",
    ]
    .iter()
    .any(|name| cmd.eq_ignore_ascii_case(name))
}

fn is_native_text_line(raw: &str) -> bool {
    let line = raw.trim();
    if line.is_empty()
        || line.starts_with(':')
        || line.starts_with("NUM ")
        || line.starts_with("//")
        || line.starts_with(';')
    {
        return false;
    }
    if line.starts_with('$') && line.contains('=') && !line.starts_with("IF ") {
        return false;
    }
    let cmd = command_token(line);
    if is_native_command(cmd) {
        return false;
    }
    cmd.starts_with('"')
        || cmd.starts_with('　')
        || cmd.chars().next().is_some_and(|c| c as u32 > 0x7f)
        || !cmd.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn native_page_text(script: &Script, pc: usize) -> Vec<String> {
    if pc == 0 {
        return Vec::new();
    }
    let mut start = 0usize;
    let mut i = pc;
    while i > 0 {
        i -= 1;
        let cmd = command_token(&script.lines[i]);
        if i == pc - 1
            && (cmd.eq_ignore_ascii_case("TP") || cmd.eq_ignore_ascii_case("TH"))
        {
            continue;
        }
        if is_native_boundary(cmd) {
            start = i + 1;
            break;
        }
    }
    script.lines[start..pc]
        .iter()
        .filter(|line| is_native_text_line(line))
        .cloned()
        .collect()
}

fn format_timestamp(secs: u64) -> String {
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let _ = days;
    format!("{:02}:{:02}", rem / 3600, (rem % 3600) / 60)
}

pub(crate) fn run_session(runtime: &mut Runtime) {
    if runtime.data.find_script("start").is_some() {
        runtime.start_script("start");
    } else if runtime.data.find_script("adstart").is_some() {
        runtime.start_script("adstart");
    } else {
        runtime.mode = Mode::Title;
    }
    loop {
        if runtime.cancelled() {
            break;
        }
        if let Some(kind) = runtime.pending_load_resume.take() {
            runtime.wait_kind = Some(kind);
            runtime.render_novel();
            runtime.publish();
            runtime.cmd_text_wait_resume(kind);
            continue;
        }
        if runtime.current_file.is_some() {
            runtime.run_script_until_yield();
            continue;
        }
        runtime.run_ui_idle();
    }
    runtime.flush_profile();
    runtime.trace_log(&format!("SESSION END N_SINARIO={} END={}", runtime.var("N_SINARIO"), runtime.var("END")));
    runtime.audio.send(AudioCommand::Shutdown);
}

pub(crate) fn open_runtime(
    game_dir: &Path,
    encoding: Option<&str>,
    audio: AudioEngine,
    input: Arc<InputState>,
    cancel: Arc<AtomicBool>,
    canvas_shared: Arc<CanvasShared>,
    canvas: Canvas,
) -> Result<Runtime, String> {
    Runtime::open(game_dir, encoding, audio, input, cancel, canvas_shared, canvas)
}
