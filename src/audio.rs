//! Clocked audio thread: decodes Ogg Vorbis through CoreKit's SDK and mixes
//! BGM / SE / voice into the host's single 48 kHz stereo f32 AudioOutputV1.
use shinki_emu_sdk::host_audio::HostAudioSink;
use shinki_emu_sdk::runtime::AudioSink;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, Sender},
};
use std::thread::JoinHandle;
use std::collections::VecDeque;
use std::time::Duration;

pub enum AudioCommand {
    Bgm { bytes: Option<Vec<u8>> },
    SetVolumes { bgm: f32, se: f32, voice: f32 },
    StopBgm,
    Se { bytes: Vec<u8> },
    StopSe,
    Voice { bytes: Vec<u8>, new_page: bool },
    StopVoice,
    Shutdown,
}

struct Track {
    pcm: Arc<Vec<f32>>,
    pos: usize,
    looped: bool,
    gain: f32,
    fading: bool,
}

#[derive(Default)]
struct Mixer {
    bgm: Option<Track>,
    se: Option<Track>,
    voice: Option<Track>,
    voice_queue: VecDeque<Arc<Vec<f32>>>,
    bgm_volume: f32,
    se_volume: f32,
    voice_volume: f32,
}

impl Mixer {
    fn set_volumes(&mut self, bgm: f32, se: f32, voice: f32) {
        self.bgm_volume = bgm.clamp(0.0, 1.0);
        self.se_volume = se.clamp(0.0, 1.0);
        self.voice_volume = voice.clamp(0.0, 1.0);
    }
}

pub struct AudioEngine {
    sender: Sender<AudioCommand>,
    join: Option<JoinHandle<()>>,
}

impl AudioEngine {
    pub fn start(sink: Option<HostAudioSink>) -> Self {
        let (sender, receiver) = mpsc::channel::<AudioCommand>();
        let cancelled = Arc::new(AtomicBool::new(false));
        let join = std::thread::Builder::new()
            .name("flyingshine-audio".into())
            .spawn(move || run_audio(receiver, sink, cancelled))
            .ok();
        Self { sender, join }
    }

    pub fn send(&self, command: AudioCommand) {
        let _ = self.sender.send(command);
    }

    pub fn stop(&mut self) {
        let _ = self.sender.send(AudioCommand::Shutdown);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

fn repair_ogg(bytes: &[u8]) -> Option<Vec<u8>> {
    // DSF archives mask the first Ogg page's segment-count byte while leaving
    // the CRC and the 30-byte Vorbis identification packet in place.
    if bytes.len() >= 62
        && &bytes[..4] == b"OggS"
        && bytes[4] == 0
        && bytes[5] & 0x02 != 0
        && bytes[26] != 1
        && bytes[27] == 30
        && bytes[28] == 1
        && &bytes[29..35] == b"vorbis"
        && &bytes[58..62] == b"OggS"
    {
        let mut repaired = bytes.to_vec();
        repaired[26] = 1;
        Some(repaired)
    } else {
        None
    }
}

pub(crate) fn decode_ogg(bytes: &[u8], max_seconds: u32, stop: &AtomicBool) -> Option<(u32, Vec<f32>)> {
    let max_frames = 48_000usize.saturating_mul(max_seconds as usize);
    let repaired = repair_ogg(bytes);
    let source = repaired.as_deref().unwrap_or(bytes);
    let data = match shinki_emu_sdk::decode_audio(source, max_frames, stop) {
        Ok(data) => data,
        Err(error) => {
            if std::env::var_os("FLYINGSHINE_AUDIO_TRACE").is_some() {
                eprintln!("FLYINGSHINE_AUDIO decode error {}: {}", error.code(), error.message());
            }
            return None;
        }
    };
    let rate = data.sample_rate;
    let mut pcm = Vec::with_capacity(data.frames.len() * 2);
    for f in data.frames.iter() {
        pcm.push(f.left.clamp(-1.0, 1.0));
        pcm.push(f.right.clamp(-1.0, 1.0));
    }
    Some((rate, pcm))
}

fn resample_48k(rate: u32, input: &[f32]) -> Vec<f32> {
    if rate == 0 || input.len() < 2 {
        return Vec::new();
    }
    if rate == 48_000 {
        return input.to_vec();
    }
    let in_frames = input.len() / 2;
    let step = f64::from(rate) / 48_000.0;
    let out_frames = ((in_frames as f64) / step).ceil() as usize;
    let mut out = Vec::with_capacity(out_frames * 2);
    for i in 0..out_frames {
        let s = i as f64 * step;
        let j = (s.floor() as usize).min(in_frames - 1);
        let t = (s - j as f64) as f32;
        let k = (j + 1).min(in_frames - 1);
        for c in 0..2 {
            let a = input[j * 2 + c];
            let b = input[k * 2 + c];
            out.push(a + (b - a) * t);
        }
    }
    out
}

fn prepare(bytes: &[u8], max_seconds: u32, stop: &AtomicBool) -> Option<Arc<Vec<f32>>> {
    let (rate, pcm) = decode_ogg(bytes, max_seconds, stop)?;
    let resampled = resample_48k(rate, &pcm);
    (!resampled.is_empty()).then(|| Arc::new(resampled))
}

fn run_audio(receiver: Receiver<AudioCommand>, sink: Option<HostAudioSink>, stop: Arc<AtomicBool>) {
    let mixer = Arc::new(Mutex::new(Mixer::default()));
    mixer.lock().unwrap().set_volumes(0.4, 0.4, 0.4);
    if let Some(s) = &sink {
        let _ = s.configure(shinki_emu_sdk::runtime::PcmFormatSpec {
            sample_rate: 48_000,
            channels: 2,
            format: shinki_emu_sdk::runtime::PcmFormat::F32,
        });
    }
    let mut last_tick = std::time::Instant::now();
    let mut logged_write = false;
    let audio_trace = std::env::var_os("FLYINGSHINE_AUDIO_TRACE").is_some();
    loop {
        while let Ok(cmd) = receiver.try_recv() {
            match cmd {
                AudioCommand::Shutdown => {
                    stop.store(true, Ordering::Release);
                    if let Some(s) = &sink {
                        let _ = s.flush();
                    }
                    return;
                }
                AudioCommand::Bgm { bytes: Some(bytes), .. } => {
                    if let Some(pcm) = prepare(&bytes, 600, &stop) {
                        if audio_trace {
                            eprintln!("FLYINGSHINE_AUDIO bgm decoded {} samples", pcm.len());
                        }
                        mixer.lock().unwrap().bgm = Some(Track {
                            pcm,
                            pos: 0,
                            looped: true,
                            gain: 0.85,
                            fading: false,
                        });
                    }
                }
                AudioCommand::Bgm { bytes: None, .. } => mixer.lock().unwrap().bgm = None,
                AudioCommand::StopBgm => {
                    if let Some(t) = &mut mixer.lock().unwrap().bgm {
                        t.fading = true;
                    }
                }
                AudioCommand::SetVolumes { bgm, se, voice } => {
                    mixer.lock().unwrap().set_volumes(bgm, se, voice);
                }
                AudioCommand::Se { bytes } => {
                    if let Some(pcm) = prepare(&bytes, 30, &stop) {
                        if audio_trace {
                            eprintln!("FLYINGSHINE_AUDIO se decoded {} samples", pcm.len());
                        }
                        mixer.lock().unwrap().se = Some(Track {
                            pcm,
                            pos: 0,
                            looped: false,
                            gain: 1.0,
                            fading: false,
                        });
                    }
                }
                AudioCommand::StopSe => mixer.lock().unwrap().se = None,
                AudioCommand::Voice { bytes, new_page } => {
                    if new_page {
                        let mut m = mixer.lock().unwrap();
                        m.voice = None;
                        m.voice_queue.clear();
                    }
                    if let Some(pcm) = prepare(&bytes, 120, &stop) {
                        if audio_trace {
                            eprintln!("FLYINGSHINE_AUDIO voice decoded {} samples", pcm.len());
                        }
                        let mut m = mixer.lock().unwrap();
                        if m.voice.is_none() {
                            m.voice = Some(Track {
                                pcm,
                                pos: 0,
                                looped: false,
                                gain: 1.0,
                                fading: false,
                            });
                        } else {
                            m.voice_queue.push_back(pcm);
                        }
                    }
                }
                AudioCommand::StopVoice => {
                    let mut m = mixer.lock().unwrap();
                    m.voice = None;
                    m.voice_queue.clear();
                }
            }
        }
        if stop.load(Ordering::Acquire) {
            if let Some(s) = &sink {
                let _ = s.flush();
            }
            return;
        }
        const FRAMES: usize = 960;
        let mut block = vec![0.0f32; FRAMES * 2];
        {
            let mut m = mixer.lock().unwrap();
            let bgm_volume = m.bgm_volume;
            let se_volume = m.se_volume;
            let voice_volume = m.voice_volume;
            mix_track(&mut m.bgm, &mut block, bgm_volume);
            mix_track(&mut m.se, &mut block, se_volume);
            mix_track(&mut m.voice, &mut block, voice_volume);
            if m.bgm.as_ref().is_some_and(|t| t.pos >= t.pcm.len()) {
                m.bgm = None;
            }
            if m.se.as_ref().is_some_and(|t| t.pos >= t.pcm.len()) {
                m.se = None;
            }
            if m.voice.as_ref().is_some_and(|t| t.pos >= t.pcm.len()) {
                m.voice = m.voice_queue.pop_front().map(|pcm| Track {
                    pcm,
                    pos: 0,
                    looped: false,
                    gain: 1.0,
                    fading: false,
                });
            }
        }
        for s in &mut block {
            *s = s.clamp(-1.0, 1.0);
        }
        if let Some(s) = &sink {
            if s.write(block).is_err() {
                return;
            }
            if audio_trace && !logged_write {
                logged_write = true;
                eprintln!("FLYINGSHINE_AUDIO sink write ok");
            }
        } else {
            let target = Duration::from_millis(20);
            let elapsed = last_tick.elapsed();
            if elapsed < target {
                std::thread::sleep(target - elapsed);
            }
            last_tick = std::time::Instant::now();
        }
    }
}

fn mix_track(track: &mut Option<Track>, out: &mut [f32], master: f32) {
    let mut remove = false;
    if let Some(t) = track.as_mut() {
        if t.fading {
            t.gain = (t.gain - 0.04).max(0.0);
            if t.gain <= 0.0 {
                remove = true;
            }
        }
        if !remove && master > 0.0 {
            let frames = out.len() / 2;
            let total = t.pcm.len();
            let gain = t.gain * master;
            for i in 0..frames {
                if t.pos >= total {
                    if t.looped && total > 0 {
                        t.pos = 0;
                    } else {
                        break;
                    }
                }
                let l = t.pcm[t.pos];
                let r = t.pcm[(t.pos + 1).min(total - 1)];
                out[i * 2] += l * gain;
                out[i * 2 + 1] += r * gain;
                t.pos += 2;
            }
        }
    }
    if remove {
        *track = None;
    }
}
