//! ShinkiEMU ABI v4 entry for the FlyingShine DSF engine family.
#![deny(unsafe_op_in_unsafe_fn)]

mod native_save;
mod archive;
mod audio;
mod render;
mod vm;

use audio::AudioEngine;
use shinki_emu_abi as abi;
use shinki_emu_sdk::host_audio::HostAudioSink;
use shinki_emu_sdk::native::lease_cpu;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::ptr;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
};
use std::thread::JoinHandle;
use vm::{CanvasShared, InputEvent, InputState};

const PLUGIN_ID: abi::Bytes = abi::Bytes::from_static(b"shinki.emu.flyingshine-dsf");
const FAMILY_ID: abi::Bytes = abi::Bytes::from_static(b"flyingshine-dsf");
const DISPLAY_NAME: &str = "Shinki FlyingShine DSF";
const FAMILY_NAME: abi::Bytes = abi::Bytes::from_static(b"FlyingShine DSF");
const FORMATS: [abi::Bytes; 1] = [FAMILY_ID];
const VERSION: &str = match option_env!("SHINKI_EMU_PRODUCT_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

const CONFIGS: [abi::Bytes; 3] = [
    abi::Bytes::from_static(b"auto"),
    abi::Bytes::from_static(b"gbk"),
    abi::Bytes::from_static(b"sjis"),
];
const CONFIG_LABELS: [abi::Bytes; 3] = [
    abi::Bytes::from_static(b"Auto detect"),
    abi::Bytes::from_static(b"Simplified Chinese (GBK)"),
    abi::Bytes::from_static(b"Japanese (Shift-JIS)"),
];

const ENCODING_FIELD: abi::ConfigField = abi::ConfigField {
    id: abi::Bytes::from_static(b"text_encoding"),
    label: abi::Bytes::from_static(b"Script text encoding"),
    group: abi::Bytes::from_static(b"Language"),
    default_value: abi::ConfigValue {
        kind: abi::VALUE_ENUM,
        reserved: 0,
        integer: 0,
        number: 0.0,
        text: CONFIGS[0],
    },
    integer_min: 0,
    integer_max: 0,
    number_min: 0.0,
    number_max: 0.0,
    max_bytes: 0,
    flags: 0,
    choices: CONFIGS.as_ptr(),
    choice_count: CONFIGS.len(),
    description: abi::Bytes::from_static(
        b"Decode .dsf scripts as GBK (Chinese patches) or Shift-JIS (original releases).",
    ),
    choice_labels: CONFIG_LABELS.as_ptr(),
    step: 0.0,
    unit: abi::Bytes::EMPTY,
};
const CONFIGURATION: [abi::ConfigField; 1] = [ENCODING_FIELD];

struct Session {
    session_epoch: u64,
    output_epoch: u64,
    state: Arc<AtomicU32>,
    error: Mutex<Option<abi::Error>>,
    canvas: Arc<CanvasShared>,
    leases: Arc<AtomicUsize>,
    cancel: Arc<AtomicBool>,
    input: Arc<InputState>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

fn set_error(error: *mut abi::Error, code: &str, message: &str) -> abi::Status {
    if !error.is_null() {
        let mut e = abi::Error::default();
        e.set(code, message);
        unsafe { error.write(e) };
    }
    abi::CORE_ERROR
}

fn boundary(error: *mut abi::Error, run: impl FnOnce() -> Result<(), (abi::Status, &'static str, String)>) -> abi::Status {
    let result = catch_unwind(AssertUnwindSafe(run)).unwrap_or_else(|_| {
        Err((abi::PANICKED, "FLYINGSHINE_PANICKED", "core callback panicked".into()))
    });
    match result {
        Ok(()) => {
            if !error.is_null() {
                unsafe { error.write(abi::Error::default()) };
            }
            abi::OK
        }
        Err((abi::NO_MATCH, _, _)) => {
            if !error.is_null() {
                unsafe { error.write(abi::Error::default()) };
            }
            abi::NO_MATCH
        }
        Err((status, code, message)) => {
            let _ = set_error(error, code, &message);
            status
        }
    }
}

unsafe extern "C" fn describe(output: *mut abi::Descriptor, error: *mut abi::Error) -> abi::Status {
    boundary(error, || {
        if output.is_null() {
            return Err((abi::INVALID_ARGUMENT, "FLYINGSHINE_DESCRIBE", "null descriptor".into()));
        }
        let descriptor = abi::Descriptor {
            header: abi::Header::of::<abi::Descriptor>(),
            family_id: FAMILY_ID,
            plugin_id: PLUGIN_ID,
            version: abi::Bytes::from_static(VERSION.as_bytes()),
            behavior: Some(abi::behaviors!(abi::CAP_CPU_SURFACE => 1)),
            formats: FORMATS.as_ptr(),
            format_count: FORMATS.len(),
            configuration: CONFIGURATION.as_ptr(),
            configuration_count: CONFIGURATION.len(),
            display_name: abi::Bytes::from_static(DISPLAY_NAME.as_bytes()),
            family_name: FAMILY_NAME,
            render: abi::RenderExtentSupport::default(),
        };
        unsafe { output.write(descriptor) };
        Ok(())
    })
}

thread_local! {
    static GAME_ID: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

fn check_pack(dir: &std::path::Path, name: &str) -> bool {
    use std::io::Read;
    let Some(path) = crate::archive::find_case_insensitive(dir, name) else {
        return false;
    };
    let Ok(len) = std::fs::metadata(&path).map(|meta| meta.len()) else {
        return false;
    };
    if len < 0x34 {
        return false;
    }
    let mut buf = [0u8; 0x34];
    let Ok(mut file) = std::fs::File::open(&path) else {
        return false;
    };
    if file.read_exact(&mut buf).is_err() {
        return false;
    }
    if &buf[0..8] != b"PackOnly" && &buf[0..8] != b"PackPlus" {
        return false;
    }
    let count = u64::from(u32::from_le_bytes(buf[0x2c..0x30].try_into().unwrap()));
    let index = u64::from(u32::from_le_bytes(buf[0x30..0x34].try_into().unwrap()));
    if count == 0 || count > 1_000_000 || index < 0x34 {
        return false;
    }
    index
        .checked_add(count * 0x30)
        .is_some_and(|end| end <= len)
}

unsafe extern "C" fn probe(
    path: abi::Bytes,
    output: *mut abi::ProbeResult,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || {
        if output.is_null() {
            return Err((abi::INVALID_ARGUMENT, "FLYINGSHINE_PROBE", "null probe output".into()));
        }
        let path_text = unsafe { path.text(32768) }.map_err(|_| (abi::INVALID_ARGUMENT, "FLYINGSHINE_PROBE", "invalid path".into()))?;
        let dir = std::path::Path::new(path_text);
        if !check_pack(dir, "script.pd") || !check_pack(dir, "cg.pd") {
            return Err((abi::NO_MATCH, "", String::new()));
        }
        let game_id = GAME_ID.with(|storage| {
            let mut id = storage.borrow_mut();
            *id = dir
                .file_name()
                .map_or_else(|| "flyingshine".to_string(), |n| n.to_string_lossy().into_owned());
            abi::Bytes::new(id.as_bytes())
        });
        unsafe {
            output.write(abi::ProbeResult {
                game_id,
                format: FAMILY_ID,
                confidence_permyriad: 10_000,
                reserved: 0,
            });
        }
        Ok(())
    })
}

unsafe extern "C" fn initialize(
    _diagnostics: *const abi::Diagnostics,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || Ok(()))
}

struct OpenOptions {
    encoding: Option<String>,
}

fn parse_config(entries: &[abi::ConfigEntry]) -> Result<OpenOptions, String> {
    let mut options = OpenOptions { encoding: None };
    for entry in entries {
        let id = unsafe { entry.id.text(128) }.map_err(|_| "invalid configuration id".to_string())?;
        let field = CONFIGURATION
            .iter()
            .find(|f| unsafe { f.id.text(128) }.ok() == Some(id))
            .ok_or_else(|| format!("unknown configuration field {id}"))?;
        let accepts = unsafe { field.accepts(&entry.value) }
            .map_err(|_| format!("invalid value for {id}"))?;
        if !accepts {
            return Err(format!("invalid value for {id}"));
        }
        if id == "text_encoding" {
            let choice = unsafe { entry.value.text.text(128) }.map_err(|_| "invalid encoding".to_string())?;
            options.encoding = match choice {
                "auto" | "" => None,
                "gbk" => Some("gbk".into()),
                "sjis" => Some("sjis".into()),
                _ => return Err("invalid text_encoding".into()),
            };
        }
    }
    Ok(options)
}

unsafe extern "C" fn open(
    raw_request: *const abi::OpenRequest,
    output: *mut abi::OpenResult,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || {
        if output.is_null() {
            return Err((abi::INVALID_ARGUMENT, "FLYINGSHINE_OPEN", "null open output".into()));
        }
        unsafe { (&raw mut (*output).session).write(ptr::null_mut()) };
        if !raw_request.is_aligned() {
            return Err((abi::INVALID_ARGUMENT, "FLYINGSHINE_OPEN", "misaligned request".into()));
        }
        let request = unsafe { raw_request.as_ref() }
            .ok_or_else(|| (abi::INVALID_ARGUMENT, "FLYINGSHINE_OPEN", "null request".into()))?;
        if !request.header.accepts::<abi::OpenRequest>()
            || !request.host.header.accepts::<abi::HostServices>()
            || request.session_epoch == 0
            || request.host.cancellation.is_cancelled.is_none()
        {
            return Err((abi::INVALID_ARGUMENT, "FLYINGSHINE_OPEN", "invalid open request".into()));
        }
        if request.render_extent != abi::Extent::default() {
            return Err((abi::INVALID_ARGUMENT, "FLYINGSHINE_OPEN", "dynamic render extent is not supported".into()));
        }
        let entries = unsafe {
            abi::borrowed_array(
                request.configuration,
                request.configuration_count,
                CONFIGURATION.len() + 8,
            )
        }
        .map_err(|_| (abi::INVALID_ARGUMENT, "FLYINGSHINE_OPEN", "invalid configuration array".into()))?;
        if entries.len() > CONFIGURATION.len() {
            return Err((abi::INVALID_ARGUMENT, "FLYINGSHINE_OPEN", "too many configuration entries".into()));
        }
        let options = parse_config(entries)
            .map_err(|m| (abi::INVALID_ARGUMENT, "FLYINGSHINE_CONFIG", m))?;
        let path_text = unsafe { request.game_path.text(32768) }
            .map_err(|_| (abi::INVALID_ARGUMENT, "FLYINGSHINE_OPEN", "invalid game path".into()))?;
        let game_dir = PathBuf::from(path_text);
        if !game_dir.is_dir() {
            return Err((abi::INVALID_ARGUMENT, "FLYINGSHINE_OPEN", "game path is not a directory".into()));
        }
        if !check_pack(&game_dir, "script.pd") || !check_pack(&game_dir, "cg.pd") {
            return Err((abi::NO_MATCH, "", String::new()));
        }
        let sink = unsafe { HostAudioSink::from_request(raw_request) }
            .map_err(|_| (abi::CORE_ERROR, "FLYINGSHINE_AUDIO_SERVICE", "invalid audio output service".into()))?;
        let cancel = Arc::new(AtomicBool::new(false));
        let input = Arc::new(InputState::new());
        let canvas = Arc::new(CanvasShared::new());
        let audio = AudioEngine::start(sink);
        let mut runtime = vm::open_runtime(
            &game_dir,
            options.encoding.as_deref(),
            audio,
            Arc::clone(&input),
            Arc::clone(&cancel),
            Arc::clone(&canvas),
        )
        .map_err(|m| (abi::CORE_ERROR, "FLYINGSHINE_GAME_LOAD", m))?;
        let state = Arc::new(AtomicU32::new(abi::SESSION_RUNNING));
        let worker_state = Arc::clone(&state);
        let worker_cancel = Arc::clone(&cancel);
        let worker = std::thread::Builder::new()
            .name("flyingshine-vm".into())
            .spawn(move || {
                let result = catch_unwind(AssertUnwindSafe(|| {
                    vm::run_session(&mut runtime);
                }));
                if result.is_err() {
                    worker_state.store(abi::SESSION_FAILED, Ordering::Release);
                } else if worker_cancel.load(Ordering::Acquire) {
                    worker_state.store(abi::SESSION_FINISHED, Ordering::Release);
                }
            })
            .map_err(|e| (abi::CORE_ERROR, "FLYINGSHINE_WORKER", e.to_string()))?;
        let session = Box::new(Session {
            session_epoch: request.session_epoch,
            output_epoch: 1,
            state,
            error: Mutex::new(None),
            canvas,
            leases: Arc::new(AtomicUsize::new(0)),
            cancel,
            input,
            worker: Mutex::new(Some(worker)),
        });
        unsafe {
            output.write(abi::OpenResult {
                session: Box::into_raw(session).cast(),
                context_epoch: 1,
                output_epoch: 1,
                surface: abi::SurfaceInfo {
                    kind: abi::SURFACE_CPU,
                    pixel_format: abi::PIXEL_RGBA8,
                    color: abi::COLOR_SRGB,
                    alpha: abi::ALPHA_OPAQUE,
                    rows: abi::ROWS_TOP_DOWN,
                    logical: abi::Extent { width: vm::SCREEN_W as u32, height: vm::SCREEN_H as u32 },
                    raster: abi::Extent { width: vm::SCREEN_W as u32, height: vm::SCREEN_H as u32 },
                    stride: u64::from(vm::SCREEN_W as u32) * 4,
                },
            });
        }
        Ok(())
    })
}

fn translate_input(event: &abi::InputEvent) -> Option<InputEvent> {
    let x = event.x.round() as i32;
    let y = event.y.round() as i32;
    match event.kind {
        abi::INPUT_POINTER_MOVE => Some(InputEvent::Move { x, y }),
        abi::INPUT_POINTER_BUTTON | abi::INPUT_POINTER_CANCEL => {
            if event.pressed != 0 && event.kind != abi::INPUT_POINTER_CANCEL {
                Some(InputEvent::Press { button: event.button, x, y })
            } else {
                Some(InputEvent::Release { x, y })
            }
        }
        abi::INPUT_WHEEL => Some(InputEvent::Wheel),
        abi::INPUT_KEY => {
            let physical = unsafe { event.physical_key.text(64) }.ok()?.to_string();
            let logical = unsafe { event.logical_key.text(32 * 1024) }.ok()?.to_string();
            Some(InputEvent::Key {
                physical,
                logical,
                pressed: event.pressed != 0,
                repeat: event.repeat != 0,
            })
        }
        _ => None,
    }
}

unsafe extern "C" fn input(
    handle: abi::Session,
    events: *const abi::InputEvent,
    count: usize,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || {
        let session = unsafe { handle.cast::<Session>().as_ref() }
            .ok_or_else(|| (abi::INVALID_ARGUMENT, "FLYINGSHINE_INPUT", "null session".into()))?;
        let events = unsafe { abi::borrowed_array(events, count, 256) }
            .map_err(|_| (abi::INVALID_ARGUMENT, "FLYINGSHINE_INPUT", "invalid input array".into()))?;
        for event in events {
            if let Some(translated) = translate_input(event) {
                session.input.push(translated);
            }
        }
        Ok(())
    })
}

unsafe extern "C" fn control(
    handle: abi::Session,
    code: u32,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || {
        let session = unsafe { handle.cast::<Session>().as_ref() }
            .ok_or_else(|| (abi::INVALID_ARGUMENT, "FLYINGSHINE_CONTROL", "null session".into()))?;
        match code {
            abi::CONTROL_PAUSE | abi::CONTROL_RESUME | abi::CONTROL_RETRY => {
                let _ = session;
                Ok(())
            }
            _ => Err((abi::UNSUPPORTED, "FLYINGSHINE_CONTROL", "unsupported control".into())),
        }
    })
}

unsafe extern "C" fn state(
    handle: abi::Session,
    output: *mut abi::SessionState,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || {
        let session = unsafe { handle.cast::<Session>().as_ref() }
            .ok_or_else(|| (abi::INVALID_ARGUMENT, "FLYINGSHINE_STATE", "null session".into()))?;
        if output.is_null() {
            return Err((abi::INVALID_ARGUMENT, "FLYINGSHINE_STATE", "null state output".into()));
        }
        let mut state_value = session.state.load(Ordering::Acquire);
        if session.cancel.load(Ordering::Acquire) && state_value == abi::SESSION_RUNNING {
            state_value = abi::SESSION_FINISHED;
        }
        let err = if state_value == abi::SESSION_FAILED {
            session.error.lock().unwrap().clone().unwrap_or_else(|| {
                let mut e = abi::Error::default();
                e.set("FLYINGSHINE_RUNTIME", "session failed");
                e
            })
        } else {
            abi::Error::default()
        };
        unsafe {
            output.write(abi::SessionState {
                state: state_value,
                flags: 0,
                context_epoch: 1,
                output_epoch: session.output_epoch,
                error: err,
            });
        }
        Ok(())
    })
}

unsafe extern "C" fn frame_extension(
    handle: abi::Session,
    previous: abi::FrameIdentity,
    output: *mut abi::FrameSurface,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || {
        let session = unsafe { handle.cast::<Session>().as_ref() }
            .ok_or_else(|| (abi::INVALID_ARGUMENT, "FLYINGSHINE_FRAME", "null session".into()))?;
        if output.is_null() {
            return Err((abi::INVALID_ARGUMENT, "FLYINGSHINE_FRAME", "null frame output".into()));
        }
        let info = abi::SurfaceInfo {
            kind: abi::SURFACE_CPU,
            pixel_format: abi::PIXEL_RGBA8,
            color: abi::COLOR_SRGB,
            alpha: abi::ALPHA_OPAQUE,
            rows: abi::ROWS_TOP_DOWN,
            logical: abi::Extent { width: vm::SCREEN_W as u32, height: vm::SCREEN_H as u32 },
            raster: abi::Extent { width: vm::SCREEN_W as u32, height: vm::SCREEN_H as u32 },
            stride: u64::from(vm::SCREEN_W as u32) * 4,
        };
        let mut surface = abi::FrameSurface {
            state: abi::FRAME_PENDING,
            reserved: 0,
            identity: abi::FrameIdentity {
                session_epoch: session.session_epoch,
                output_epoch: session.output_epoch,
                generation: 0,
            },
            timestamp_ns: 0,
            info,
            cpu: abi::CpuLease {
                pixels: abi::Bytes::EMPTY,
                owner: ptr::null_mut(),
                release: None,
            },
        };
        if let Some(published) = session.canvas.output.lock().unwrap().as_ref() {
            surface.identity.generation = published.generation;
            surface.timestamp_ns = published.timestamp_ns;
            if surface.identity == previous {
                surface.state = abi::FRAME_UNCHANGED;
            } else if let Some(lease) = lease_cpu(&published.pixels, &session.leases, |pixels| pixels.as_slice()) {
                surface.cpu = lease;
                surface.state = abi::FRAME_READY;
            }
        }
        unsafe { output.write(surface) };
        Ok(())
    })
}

unsafe extern "C" fn cancel(handle: abi::Session) {
    if let Some(session) = unsafe { handle.cast::<Session>().as_ref() } {
        session.cancel.store(true, Ordering::Release);
        session.input.push(InputEvent::Key {
            physical: "Escape".into(),
            logical: "Escape".into(),
            pressed: true,
            repeat: false,
        });
    }
}

unsafe extern "C" fn close(handle: abi::Session, error: *mut abi::Error) -> abi::Status {
    boundary(error, || {
        if handle.is_null() {
            return Err((abi::INVALID_ARGUMENT, "FLYINGSHINE_CLOSE", "null session".into()));
        }
        let session = unsafe { Box::from_raw(handle.cast::<Session>()) };
        session.cancel.store(true, Ordering::Release);
        if let Some(worker) = session.worker.lock().unwrap().take() {
            let _ = worker.join();
        }
        Ok(())
    })
}

static PROBE: abi::ProbeV1 = abi::ProbeV1 {
    header: abi::ProbeV1::HEADER,
    probe: Some(probe),
};
static CPU_FRAME: abi::CpuFrameV1 = abi::CpuFrameV1 {
    header: abi::CpuFrameV1::HEADER,
    frame: Some(frame_extension),
};
static SESSION_CONTROL: abi::SessionControlV1 = abi::SessionControlV1 {
    header: abi::SessionControlV1::HEADER,
    control: Some(control),
};
static DIAGNOSTICS: abi::DiagnosticsSinkV1 = abi::DiagnosticsSinkV1 {
    header: abi::DiagnosticsSinkV1::HEADER,
    initialize: Some(initialize),
};

unsafe extern "C" fn extension(
    name: abi::Bytes,
    version: u32,
    output: *mut *const c_void,
) -> abi::Status {
    if output.is_null() {
        return abi::INVALID_ARGUMENT;
    }
    unsafe { output.write(ptr::null()) };
    if version != 1 {
        return abi::UNSUPPORTED;
    }
    let Ok(name) = (unsafe { name.text(64) }) else { return abi::INVALID_ARGUMENT };
    let table: Option<*const c_void> = match name.as_bytes() {
        abi::PROBE_EXTENSION => Some(ptr::from_ref(&PROBE).cast()),
        abi::CPU_FRAME_EXTENSION => Some(ptr::from_ref(&CPU_FRAME).cast()),
        abi::SESSION_CONTROL_EXTENSION => Some(ptr::from_ref(&SESSION_CONTROL).cast()),
        abi::DIAGNOSTICS_EXTENSION => Some(ptr::from_ref(&DIAGNOSTICS).cast()),
        abi::AUDIO_OUTPUT_EXTENSION => Some(ptr::from_ref(&abi::AUDIO_OUTPUT_MARKER).cast()),
        _ => None,
    };
    if let Some(table) = table {
        unsafe { output.write(table) };
        abi::OK
    } else {
        abi::UNSUPPORTED
    }
}

static CORE_API: abi::CoreApi = abi::CoreApi {
    header: abi::Header::of::<abi::CoreApi>(),
    layout: abi::CORE_LAYOUT,
    describe: Some(describe),
    open: Some(open),
    input: Some(input),
    state: Some(state),
    cancel: Some(cancel),
    close: Some(close),
    extension: Some(extension),
};

/// Query entry for a dynamically loaded core package.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn shinki_emu_query(
    version: u32,
    output: *mut *const abi::CoreApi,
) -> abi::Status {
    if output.is_null() {
        return abi::INVALID_ARGUMENT;
    }
    unsafe { output.write(ptr::null()) };
    if version != abi::ABI_VERSION {
        return abi::UNSUPPORTED;
    }
    unsafe { output.write(&CORE_API) };
    abi::OK
}

// Keep AtomicU64 import used on all targets where lease bookkeeping changes.
#[allow(dead_code)]
fn _touch(_: AtomicU64) {}

#[test]
fn published_core_name_matches_the_abi() {
    let runtime: serde_json::Value =
        serde_json::from_str(include_str!("../.shinki/runtime.json")).unwrap();
    assert_eq!(runtime["display_name"], DISPLAY_NAME);
}
