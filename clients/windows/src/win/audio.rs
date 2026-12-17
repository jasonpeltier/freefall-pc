//! Native Windows audio backends:
//! - `MicCapture`: WASAPI shared-mode microphone capture -> 40 ms chunks of
//!   24 kHz mono PCM16 LE + RMS level (`audio::CaptureConverter` + `PcmChunker`).
//! - `WinVoiceOut`: implements `VoiceOut` with WASAPI render for brain-streamed
//!   `MediaKind::VoiceOut` PCM16 chunks and Win32 SAPI 5 (`ISpVoice`) for
//!   local offline `say` replies, both interruptible immediately on `stop()`.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use freefall_client_core::backend::VoiceOut;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE_ACTIVE, IAudioCaptureClient, IAudioClient,
    IAudioRenderClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
    eCapture, eConsole, eRender,
};
use windows::Win32::Media::Speech::{ISpVoice, SPF_ASYNC, SPF_PURGEBEFORESPEAK, SpVoice};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, STGM_READ,
};
use windows::core::{GUID, PCWSTR, PWSTR};

use crate::audio::{CaptureConverter, DEFAULT_CHUNK_MS, PcmChunker, RenderConverter, SampleFormat, rms_level};

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const KSDATAFORMAT_SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
/// 100 ms buffer in 100-nanosecond REFERENCE_TIME units.
const BUFFER_DURATION_100NS: i64 = 1_000_000;
/// Acoustic tail hold after the last speaker audio frame so desktop speakers don't echo back into the mic.
const ECHO_TAIL_MS: u64 = 350;

static AUDIO_EPOCH: OnceLock<Instant> = OnceLock::new();
static VOICE_OUT_UNTIL_MS: AtomicU64 = AtomicU64::new(0);

fn audio_now_ms() -> u64 {
    AUDIO_EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn mark_voice_out_active(extra_ms: u64) {
    let until = audio_now_ms().saturating_add(extra_ms).saturating_add(ECHO_TAIL_MS);
    VOICE_OUT_UNTIL_MS.fetch_max(until, Ordering::SeqCst);
}

fn clear_voice_out_active() {
    VOICE_OUT_UNTIL_MS.store(0, Ordering::SeqCst);
}

/// Returns `true` while Freefall is actively speaking through WASAPI/SAPI (plus echo tail).
/// Used to gate microphone input on desktop speakers so Live mode never talks to itself.
pub fn voice_output_active() -> bool {
    audio_now_ms() < VOICE_OUT_UNTIL_MS.load(Ordering::SeqCst)
}

/// One captured chunk ready for `Client::send_audio_chunk` plus UI meter level (`0.0..=1.0`).
#[derive(Debug, Clone)]
pub struct AudioChunk {
    pub pcm16: Vec<u8>,
    pub level: f32,
}

struct FormatSpec {
    sample_rate: u32,
    channels: u16,
    block_align: usize,
    sample_format: SampleFormat,
}

/// Inspect a `WAVEFORMATEX` pointer returned by `IAudioClient::GetMixFormat`.
///
/// # Safety
/// `fmt` must be a valid pointer returned by `GetMixFormat`.
unsafe fn parse_mix_format(fmt: *const WAVEFORMATEX) -> Result<FormatSpec, String> {
    let base = unsafe { &*fmt };
    let sample_rate = base.nSamplesPerSec;
    let channels = base.nChannels;
    let block_align = base.nBlockAlign as usize;
    let bits = base.wBitsPerSample;
    let tag = base.wFormatTag;

    let sample_format = match tag {
        WAVE_FORMAT_IEEE_FLOAT if bits == 32 => SampleFormat::F32,
        WAVE_FORMAT_PCM if bits == 16 => SampleFormat::I16,
        WAVE_FORMAT_EXTENSIBLE => {
            let ext = unsafe { &*(fmt as *const WAVEFORMATEXTENSIBLE) };
            let sub = ext.SubFormat;
            if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && bits == 32 {
                SampleFormat::F32
            } else if sub == KSDATAFORMAT_SUBTYPE_PCM && bits == 16 {
                SampleFormat::I16
            } else {
                return Err(format!("audio: unsupported extensible mix format ({bits}-bit)"));
            }
        }
        other => return Err(format!("audio: unsupported mix format tag={other} bits={bits}")),
    };
    if block_align == 0 {
        return Err("audio: zero block align".into());
    }
    Ok(FormatSpec {
        sample_rate,
        channels,
        block_align,
        sample_format,
    })
}

struct ComGuard;

impl ComGuard {
    fn init() -> Result<Self, String> {
        // SAFETY: thread-local MTA initialization matched by Drop.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_err() {
            return Err(format!("audio COM init: {}", windows::core::Error::from(hr)));
        }
        Ok(ComGuard)
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        // SAFETY: paired with CoInitializeEx on the same thread.
        unsafe { CoUninitialize() };
    }
}

/// Active Windows microphone capture endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MicDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

unsafe fn take_pwstr(raw: PWSTR) -> String {
    if raw.is_null() {
        return String::new();
    }
    let text = unsafe { raw.to_string().unwrap_or_default() };
    unsafe { CoTaskMemFree(Some(raw.0.cast())) };
    text
}

unsafe fn device_id(dev: &IMMDevice) -> Option<String> {
    let raw = unsafe { dev.GetId().ok()? };
    let id = unsafe { take_pwstr(raw) };
    (!id.is_empty()).then_some(id)
}

unsafe fn device_friendly_name(dev: &IMMDevice) -> String {
    let Ok(store) = (unsafe { dev.OpenPropertyStore(STGM_READ) }) else {
        return String::new();
    };
    let Ok(prop) = (unsafe { store.GetValue(&PKEY_Device_FriendlyName) }) else {
        return String::new();
    };
    let Ok(raw) = (unsafe { PropVariantToStringAlloc(&prop) }) else {
        return String::new();
    };
    unsafe { take_pwstr(raw) }
}

/// Enumerate active WASAPI audio capture (microphone) endpoints.
/// Safe to call from any thread (initializes COM if needed).
pub fn list_microphones() -> Vec<MicDevice> {
    // SAFETY: best-effort MTA init on this thread; only uninit if we initialized it.
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let uninit = hr.is_ok();
    let list = unsafe {
        let Ok(enumerator): Result<IMMDeviceEnumerator, _> = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            if uninit {
                CoUninitialize();
            }
            return Vec::new();
        };
        let default_id = enumerator
            .GetDefaultAudioEndpoint(eCapture, eConsole)
            .ok()
            .and_then(|d| device_id(&d));
        let Ok(collection) = enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) else {
            if uninit {
                CoUninitialize();
            }
            return Vec::new();
        };
        let count = collection.GetCount().unwrap_or(0);
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            let Ok(dev) = collection.Item(i) else { continue };
            let Some(id) = device_id(&dev) else { continue };
            let mut name = device_friendly_name(&dev);
            if name.trim().is_empty() {
                name = format!("Microphone {}", i + 1);
            }
            let is_default = default_id.as_deref() == Some(id.as_str());
            out.push(MicDevice { id, name, is_default });
        }
        out
    };
    if uninit {
        unsafe { CoUninitialize() };
    }
    list
}

/// Active WASAPI microphone capture stream emitting 40 ms 24 kHz mono PCM16 chunks.
pub struct MicCapture {
    rx: Receiver<AudioChunk>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl MicCapture {
    /// Open the system default microphone and begin streaming chunks.
    pub fn start() -> Result<Self, String> {
        Self::start_device(None)
    }

    /// Open a specific WASAPI capture endpoint by device ID (or the system default
    /// when `device_id` is `None`, empty, or no longer available).
    pub fn start_device(device_id: Option<&str>) -> Result<Self, String> {
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let requested_id = device_id.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);

        let thread = thread::Builder::new()
            .name("freefall-mic-capture".into())
            .spawn(move || {
                capture_thread(requested_id, tx, ready_tx, stop_flag);
            })
            .map_err(|e| format!("mic: {e}"))?;

        ready_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "mic: capture thread did not start".to_string())??;

        Ok(MicCapture {
            rx,
            stop,
            thread: Some(thread),
        })
    }

    /// Drain all captured 40 ms audio chunks ready since the last poll.
    pub fn drain(&self) -> Vec<AudioChunk> {
        self.rx.try_iter().collect()
    }

    /// Stop capturing and return any remaining flushed audio tail.
    pub fn stop_and_flush(mut self) -> Vec<AudioChunk> {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
        self.rx.try_iter().collect()
    }
}

impl Drop for MicCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

fn capture_thread(
    requested_id: Option<String>,
    tx: Sender<AudioChunk>,
    ready_tx: Sender<Result<(), String>>,
    stop: Arc<AtomicBool>,
) {
    let _com = match ComGuard::init() {
        Ok(c) => c,
        Err(e) => {
            let _ = ready_tx.send(Err(e));
            return;
        }
    };

    let setup = || -> Result<(IAudioClient, IAudioCaptureClient, FormatSpec), String> {
        // SAFETY: COM initialized above; interfaces live on this thread.
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| format!("mic enumerator: {e}"))?;
            let device = requested_id
                .as_deref()
                .and_then(|id| {
                    let wide: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
                    enumerator.GetDevice(PCWSTR(wide.as_ptr())).ok()
                })
                .map_or_else(
                    || {
                        enumerator
                            .GetDefaultAudioEndpoint(eCapture, eConsole)
                            .map_err(|e| format!("mic device: {e}"))
                    },
                    Ok,
                )?;
            let client: IAudioClient = device
                .Activate(CLSCTX_ALL, None)
                .map_err(|e| format!("mic activate: {e}"))?;
            let fmt_ptr = client.GetMixFormat().map_err(|e| format!("mic mix format: {e}"))?;
            let spec = parse_mix_format(fmt_ptr);
            let init_res = client
                .Initialize(AUDCLNT_SHAREMODE_SHARED, 0, BUFFER_DURATION_100NS, 0, fmt_ptr, None)
                .map_err(|e| format!("mic initialize: {e}"));
            CoTaskMemFree(Some(fmt_ptr.cast()));
            let spec = spec?;
            init_res?;
            let capture: IAudioCaptureClient = client.GetService().map_err(|e| format!("mic capture client: {e}"))?;
            client.Start().map_err(|e| format!("mic start: {e}"))?;
            Ok((client, capture, spec))
        }
    };

    let (client, capture, spec) = match setup() {
        Ok(v) => v,
        Err(e) => {
            let _ = ready_tx.send(Err(e));
            return;
        }
    };

    let mut conv = match CaptureConverter::new(spec.sample_rate, spec.channels, spec.sample_format) {
        Ok(c) => c,
        Err(e) => {
            let _ = ready_tx.send(Err(e));
            return;
        }
    };
    let mut chunker = PcmChunker::new(DEFAULT_CHUNK_MS);
    let _ = ready_tx.send(Ok(()));

    while !stop.load(Ordering::Relaxed) {
        // SAFETY: `capture` is a valid initialized IAudioCaptureClient on this thread.
        unsafe {
            loop {
                let Ok(packet_frames) = capture.GetNextPacketSize() else {
                    break;
                };
                if packet_frames == 0 {
                    break;
                }
                let mut data_ptr = std::ptr::null_mut();
                let mut num_frames = 0u32;
                let mut flags = 0u32;
                if capture
                    .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
                    .is_err()
                {
                    break;
                }
                let samples = if (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null() {
                    let zeros = vec![0u8; num_frames as usize * spec.block_align];
                    conv.push_bytes(&zeros)
                } else {
                    let byte_len = num_frames as usize * spec.block_align;
                    let slice = std::slice::from_raw_parts(data_ptr, byte_len);
                    conv.push_bytes(slice)
                };
                let _ = capture.ReleaseBuffer(num_frames);
                let level = rms_level(&samples);
                for pcm16 in chunker.push(&samples) {
                    if tx.send(AudioChunk { pcm16, level }).is_err() {
                        stop.store(true, Ordering::Relaxed);
                        break;
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(10));
    }

    if let Some(tail) = chunker.flush() {
        let _ = tx.send(AudioChunk {
            pcm16: tail,
            level: 0.0,
        });
    }
    // SAFETY: stop WASAPI stream before releasing COM.
    unsafe {
        let _ = client.Stop();
    }
}

enum VoiceCmd {
    PlayPcm { epoch: u64, pcm: Vec<u8> },
    Speak { epoch: u64, text: String },
    Stop,
    Shutdown,
}

/// Optional streaming neural TTS callback: synthesizes `text` into 24 kHz mono
/// PCM16 LE chunks passed to `on_pcm`, stopping early if `generation != epoch`.
/// Returns `true` when neural playback handled the request (so SAPI fallback is skipped).
pub type NeuralTtsFn = Arc<dyn Fn(&str, u64, &AtomicU64, &mut dyn FnMut(&[u8])) -> bool + Send + Sync>;

/// Native Windows voice output: WASAPI playback for `MediaKind::VoiceOut` PCM16
/// chunks + optional streaming neural TTS (Gemini 3.8 TTS) + Win32 SAPI 5 fallback.
pub struct WinVoiceOut {
    tx: Sender<VoiceCmd>,
    generation: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
}

impl WinVoiceOut {
    pub fn start() -> Result<Self, String> {
        Self::start_with_tts(None)
    }

    pub fn start_with_tts(neural_tts: Option<NeuralTtsFn>) -> Result<Self, String> {
        let (tx, rx) = mpsc::channel();
        let generation = Arc::new(AtomicU64::new(0));
        let gen_ref = generation.clone();
        let thread = thread::Builder::new()
            .name("freefall-voice-out".into())
            .spawn(move || voice_out_thread(rx, gen_ref, neural_tts))
            .map_err(|e| format!("voice-out: {e}"))?;
        Ok(WinVoiceOut {
            tx,
            generation,
            thread: Some(thread),
        })
    }
}

impl VoiceOut for WinVoiceOut {
    fn play_pcm(&mut self, pcm: &[u8]) {
        if pcm.is_empty() {
            return;
        }
        let epoch = self.generation.load(Ordering::SeqCst);
        let _ = self.tx.send(VoiceCmd::PlayPcm {
            epoch,
            pcm: pcm.to_vec(),
        });
    }

    fn speak(&mut self, text: &str) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let epoch = self.generation.load(Ordering::SeqCst);
        let _ = self.tx.send(VoiceCmd::Speak {
            epoch,
            text: trimmed.chars().take(4_000).collect(),
        });
    }

    fn stop(&mut self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        clear_voice_out_active();
        let _ = self.tx.send(VoiceCmd::Stop);
    }
}

impl Drop for WinVoiceOut {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        let _ = self.tx.send(VoiceCmd::Shutdown);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

struct WasapiPlayer {
    client: IAudioClient,
    render: IAudioRenderClient,
    buffer_frames: u32,
    block_align: usize,
    converter: RenderConverter,
}

impl WasapiPlayer {
    fn open() -> Result<Self, String> {
        // SAFETY: COM is initialized on the voice_out worker thread.
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| format!("render enum: {e}"))?;
            let device = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(|e| format!("render device: {e}"))?;
            let client: IAudioClient = device
                .Activate(CLSCTX_ALL, None)
                .map_err(|e| format!("render activate: {e}"))?;
            let fmt_ptr = client.GetMixFormat().map_err(|e| format!("render mix format: {e}"))?;
            let spec = parse_mix_format(fmt_ptr);
            let init_res = client
                .Initialize(AUDCLNT_SHAREMODE_SHARED, 0, BUFFER_DURATION_100NS * 2, 0, fmt_ptr, None)
                .map_err(|e| format!("render init: {e}"));
            CoTaskMemFree(Some(fmt_ptr.cast()));
            let spec = spec?;
            init_res?;
            let buffer_frames = client.GetBufferSize().map_err(|e| format!("render buffer size: {e}"))?;
            let render: IAudioRenderClient = client.GetService().map_err(|e| format!("render client: {e}"))?;
            client.Start().map_err(|e| format!("render start: {e}"))?;
            let converter = RenderConverter::new(spec.sample_rate, spec.channels, spec.sample_format)?;
            Ok(WasapiPlayer {
                client,
                render,
                buffer_frames,
                block_align: spec.block_align,
                converter,
            })
        }
    }

    fn write_wire_pcm(&mut self, wire_pcm: &[u8], epoch: u64, current_gen: &AtomicU64) {
        // 24 kHz mono PCM16 = 48 bytes per millisecond.
        let chunk_ms = (wire_pcm.len() as u64 / 48).max(20);
        mark_voice_out_active(chunk_ms);
        let converted = self.converter.convert_wire_bytes(wire_pcm);
        let mut offset = 0usize;
        while offset + self.block_align <= converted.len() {
            if current_gen.load(Ordering::SeqCst) != epoch {
                self.reset();
                return;
            }
            // SAFETY: valid WASAPI render client on this COM thread.
            unsafe {
                let Ok(padding) = self.client.GetCurrentPadding() else {
                    return;
                };
                let avail = self.buffer_frames.saturating_sub(padding) as usize;
                if avail == 0 {
                    mark_voice_out_active(40);
                    thread::sleep(Duration::from_millis(5));
                    continue;
                }
                let remaining_frames = (converted.len() - offset) / self.block_align;
                let to_write = avail.min(remaining_frames);
                let Ok(ptr) = self.render.GetBuffer(to_write as u32) else {
                    return;
                };
                let byte_count = to_write * self.block_align;
                std::ptr::copy_nonoverlapping(converted.as_ptr().add(offset), ptr, byte_count);
                let _ = self.render.ReleaseBuffer(to_write as u32, 0);
                mark_voice_out_active(chunk_ms);
                offset += byte_count;
            }
        }
    }

    fn reset(&mut self) {
        self.converter.reset();
        // SAFETY: Stop + Reset + Start clears queued audio immediately.
        unsafe {
            let _ = self.client.Stop();
            let _ = self.client.Reset();
            let _ = self.client.Start();
        }
    }
}

impl Drop for WasapiPlayer {
    fn drop(&mut self) {
        // SAFETY: stop render stream before releasing COM.
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

fn sapi_speak(voice: &ISpVoice, text: &str, purge: bool) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let flags = if purge {
        (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0) as u32
    } else {
        SPF_ASYNC.0 as u32
    };
    // SAFETY: null-terminated UTF-16 string; ISpVoice copies the text when SPF_ASYNC is set.
    unsafe {
        let _ = voice.Speak(PCWSTR(wide.as_ptr()), flags, None);
    }
}

fn voice_out_thread(rx: Receiver<VoiceCmd>, generation: Arc<AtomicU64>, neural_tts: Option<NeuralTtsFn>) {
    let Ok(_com) = ComGuard::init() else {
        return;
    };
    let mut player: Option<WasapiPlayer> = None;
    let mut sapi: Option<ISpVoice> = None;

    while let Ok(cmd) = rx.recv() {
        match cmd {
            VoiceCmd::PlayPcm { epoch, pcm } => {
                if generation.load(Ordering::SeqCst) != epoch {
                    continue;
                }
                if player.is_none() {
                    player = WasapiPlayer::open().ok();
                }
                if let Some(p) = player.as_mut() {
                    p.write_wire_pcm(&pcm, epoch, &generation);
                }
            }
            VoiceCmd::Speak { epoch, text } => {
                if generation.load(Ordering::SeqCst) != epoch {
                    continue;
                }
                if let Some(ref synth) = neural_tts {
                    if player.is_none() {
                        player = WasapiPlayer::open().ok();
                    }
                    if let Some(p) = player.as_mut() {
                        let handled = synth(&text, epoch, &generation, &mut |pcm| {
                            if generation.load(Ordering::SeqCst) == epoch && !pcm.is_empty() {
                                p.write_wire_pcm(pcm, epoch, &generation);
                            }
                        });
                        if handled {
                            continue;
                        }
                    }
                }
                if generation.load(Ordering::SeqCst) != epoch {
                    continue;
                }
                if sapi.is_none() {
                    // SAFETY: COM initialized on this thread.
                    sapi = unsafe { CoCreateInstance(&SpVoice, None, CLSCTX_ALL).ok() };
                }
                if let Some(v) = sapi.as_ref() {
                    let est_ms = ((text.chars().count() as u64) * 65).clamp(400, 8_000);
                    mark_voice_out_active(est_ms);
                    sapi_speak(v, &text, false);
                }
            }
            VoiceCmd::Stop => {
                if let Some(p) = player.as_mut() {
                    p.reset();
                }
                if let Some(v) = sapi.as_ref() {
                    sapi_speak(v, "", true);
                }
            }
            VoiceCmd::Shutdown => {
                if let Some(v) = sapi.as_ref() {
                    sapi_speak(v, "", true);
                }
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_microphones_returns_valid_entries() {
        let mics = list_microphones();
        for mic in &mics {
            assert!(!mic.id.is_empty());
            assert!(!mic.name.is_empty());
        }
    }
}
