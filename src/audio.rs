use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::core::{Error, Result};
use windows::Win32::Foundation::{E_INVALIDARG, HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::*;

const N: usize = 1024;
const HOP: usize = N / 2;
const BANDS: usize = 12;
const EQ_DB: [f32; BANDS] = [2.5, 1.5, 1.0, 0.0, 0.8, 1.8, 3.2, 4.8, 6.6, 8.5, 10.2, 11.5];
static CONSUMED: AtomicBool = AtomicBool::new(true);
static AUDIBLE: AtomicBool = AtomicBool::new(false);
static LEVELS: [AtomicU32; BANDS] = [const { AtomicU32::new(0) }; BANDS];

fn volume_level(current: f32, steps: i32) -> f32 {
    (current + steps as f32 * 0.04).clamp(0.0, 1.0)
}

pub(crate) struct VolumeState {
    pub(crate) previous: f32,
    pub(crate) level: f32,
    pub(crate) muted: bool,
}

pub(crate) unsafe fn adjust_volume(steps: i32) -> Result<VolumeState> {
    // The UI renderer owns the COM apartment. Resolve the current endpoint per
    // gesture so device switches and disconnected devices need no cached state.
    let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
    let volume: Endpoints::IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
    let read_level = || -> Result<f32> {
        let level = volume.GetMasterVolumeLevelScalar()?;
        if !(0.0..=1.0).contains(&level) { return Err(E_INVALIDARG.into()); }
        Ok(level)
    };
    let previous = read_level()?;
    volume.SetMasterVolumeLevelScalar(volume_level(previous, steps), std::ptr::null())?;
    if steps > 0 && volume.GetMute()?.as_bool() {
        volume.SetMute(false, std::ptr::null())?;
    }
    Ok(VolumeState { previous, level: read_level()?, muted: volume.GetMute()?.as_bool() })
}

pub(crate) fn has_signal() -> bool {
    AUDIBLE.load(Ordering::Acquire)
}

pub(crate) fn levels() -> [f32; 12] {
    let snapshot = std::array::from_fn(|i| f32::from_bits(LEVELS[i].load(Ordering::Relaxed)));
    CONSUMED.store(true, Ordering::Release);
    snapshot
}

fn publish(hwnd: HWND, values: [f32; BANDS]) {
    for (slot, value) in LEVELS.iter().zip(values) {
        slot.store(value.to_bits(), Ordering::Relaxed);
    }
    let audible = crate::render::audible(&values);
    let was_audible = AUDIBLE.swap(audible, Ordering::AcqRel);
    if audible && !was_audible {
        let _ = unsafe { PostMessageW(hwnd, crate::WM_APP_AUDIO_ACTIVE, WPARAM(0), LPARAM(0)) };
    }
}

#[derive(Default)]
struct State { active: bool, quit: bool, generation: u64 }

#[derive(Default)]
struct Control { state: Mutex<State>, wake: Condvar }

impl Control {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn delay(&self, generation: u64, ms: u64) {
        let state = self.lock();
        if state.generation == generation && !state.quit {
            drop(self.wake.wait_timeout(state, Duration::from_millis(ms)));
        }
    }

    fn running(&self, generation: u64) -> bool {
        let state = self.lock();
        !state.quit && state.active && state.generation == generation
    }
}

pub(crate) struct Handle { control: Arc<Control>, worker: JoinHandle<()> }

impl Handle {
    pub(crate) fn set_active(&self, active: bool) {
        let mut state = self.control.lock();
        if state.active != active {
            state.active = active;
            state.generation = state.generation.wrapping_add(1);
            self.control.wake.notify_one();
        }
    }

    pub(crate) fn shutdown(self) {
        self.control.lock().quit = true;
        self.control.wake.notify_one();
        let _ = self.worker.join();
    }
}

pub(crate) fn start(hwnd: HWND) -> std::io::Result<Handle> {
    let hwnd = hwnd.0 as usize;
    let control = Arc::new(Control::default());
    let shared = control.clone();
    let worker = thread::Builder::new().name("WASAPI loopback".into()).stack_size(256 * 1024).spawn(move || unsafe {
        if let Err(err) = CoInitializeEx(None, COINIT_MULTITHREADED).ok() {
            crate::log(format_args!("WARN audio COM initialization: {err}"));
            return;
        }
        let hwnd = HWND(hwnd as *mut core::ffi::c_void);
        let _apartment = Apartment;
        let mut warned = false;
        loop {
            let mut state = shared.lock();
            while !state.active && !state.quit {
                state = shared.wake.wait(state).unwrap_or_else(|e| e.into_inner());
            }
            if state.quit { break; }
            let generation = state.generation;
            drop(state);
            let result = capture(hwnd, &shared, generation, &mut warned);
            publish(hwnd, [0.0; BANDS]);
            if let Err(err) = result {
                if !warned { crate::log(format_args!("WARN loopback capture: {err}")); }
                warned = true;
                shared.delay(generation, 500);
            }
        }
    })?;
    Ok(Handle { control, worker })
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) { unsafe { CoUninitialize() } }
}

struct TaskMem<T>(*mut T);
impl<T> Drop for TaskMem<T> {
    fn drop(&mut self) { unsafe { CoTaskMemFree(Some(self.0.cast())) } }
}

struct Started(IAudioClient);
impl Drop for Started {
    fn drop(&mut self) { unsafe { let _ = self.0.Stop(); } }
}

struct Packet<'a> { capture: &'a IAudioCaptureClient, frames: u32 }
impl Drop for Packet<'_> {
    fn drop(&mut self) { unsafe { let _ = self.capture.ReleaseBuffer(self.frames); } }
}

unsafe fn endpoint_id(device: &IMMDevice) -> Result<Vec<u16>> {
    let id = device.GetId()?;
    let _memory = TaskMem(id.0);
    Ok(id.as_wide().to_vec())
}

unsafe fn capture(hwnd: HWND, control: &Control, generation: u64, warned: &mut bool) -> Result<()> {
    let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
    let id = endpoint_id(&device)?;
    let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
    let mix = TaskMem(client.GetMixFormat()?);
    let format = Format::parse(mix.0)?;
    client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, 400_000,
        0, mix.0, None)?;
    let packets: IAudioCaptureClient = client.GetService()?;
    let mut fft = Spectrum::new(hwnd, format.rate);
    if !control.running(generation) { return Ok(()); }
    client.Start()?;
    let _started = Started(client);
    let mut checked = Instant::now();
    let mut last_audio = checked;
    while control.running(generation) {
        if checked.elapsed() >= Duration::from_secs(1) {
            if endpoint_id(&devices.GetDefaultAudioEndpoint(eRender, eConsole)?)? != id { break; }
            checked = Instant::now();
        }
        while control.running(generation) && packets.GetNextPacketSize()? != 0 {
            let mut data = std::ptr::null_mut();
            let (mut frames, mut flags) = (0, 0);
            packets.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
            let _packet = Packet { capture: &packets, frames };
            if (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 {
                fft.silence();
            } else if frames != 0 && !data.is_null() {
                let len = (frames as usize).checked_mul(format.stride)
                    .filter(|n| *n <= isize::MAX as usize).ok_or(E_INVALIDARG)?;
                let bytes = std::slice::from_raw_parts(data, len);
                for frame in bytes.chunks_exact(format.stride) {
                    fft.push(format.mono(frame));
                }
                last_audio = Instant::now();
            }
        }
        if last_audio.elapsed() > Duration::from_millis(80) {
            fft.silence();
        }
        *warned = false;
        control.delay(generation, 8);
    }
    Ok(())
}

struct Format { float: bool, width: usize, channels: usize, stride: usize, rate: u32 }

impl Format {
    unsafe fn parse(ptr: *const WAVEFORMATEX) -> Result<Self> {
        let header = ptr.read_unaligned();
        let mut tag = u32::from(header.wFormatTag);
        if tag == WAVE_FORMAT_EXTENSIBLE {
            if header.cbSize < 22 { return Err(E_INVALIDARG.into()); }
            let subtype = (*ptr.cast::<WAVEFORMATEXTENSIBLE>()).SubFormat;
            tag = if subtype == KSDATAFORMAT_SUBTYPE_PCM { WAVE_FORMAT_PCM }
                else if subtype == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT { WAVE_FORMAT_IEEE_FLOAT }
                else { return Err(E_INVALIDARG.into()); };
        }
        let bits = header.wBitsPerSample;
        let float = match (tag, bits) {
            (WAVE_FORMAT_PCM, 8 | 16 | 24 | 32) => false,
            (WAVE_FORMAT_IEEE_FLOAT, 32 | 64) => true,
            _ => return Err(Error::new(E_INVALIDARG, "Unsupported loopback mix format")),
        };
        let width = usize::from(bits / 8);
        let channels = usize::from(header.nChannels);
        let stride = usize::from(header.nBlockAlign);
        let rate = header.nSamplesPerSec;
        if channels == 0 || stride < width * channels || rate == 0 { return Err(E_INVALIDARG.into()); }
        Ok(Self { float, width, channels, stride, rate })
    }

    fn mono(&self, frame: &[u8]) -> f32 {
        let mut sum = 0.0;
        for bytes in frame.chunks_exact(self.width).take(self.channels) {
            let sample = match (self.float, bytes) {
                (true, &[a,b,c,d]) => f32::from_le_bytes([a,b,c,d]),
                (true, &[a,b,c,d,e,f,g,h]) => f64::from_le_bytes([a,b,c,d,e,f,g,h]) as f32,
                (false, &[a]) => (a as f32 - 128.0) / 128.0,
                (false, &[a,b]) => i16::from_le_bytes([a,b]) as f32 / 32768.0,
                (false, &[a,b,c]) => i32::from_le_bytes([0,a,b,c]) as f32 / 2147483648.0,
                (false, &[a,b,c,d]) => i32::from_le_bytes([a,b,c,d]) as f32 / 2147483648.0,
                _ => 0.0,
            };
            if sample.is_finite() { sum += sample.clamp(-1.0, 1.0); }
        }
        sum / self.channels as f32
    }
}

struct Spectrum {
    hwnd: HWND,
    ref_db: f32,
    held: [f32; BANDS],
    samples: [f32; N],
    used: usize,
    window: [f32; N],
    edges: [usize; BANDS + 1],
}

impl Spectrum {
    fn new(hwnd: HWND, rate: u32) -> Self {
        let window = std::array::from_fn(|i| {
            0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / (N-1) as f32).cos()
        });
        let bin = rate as f32 / N as f32;
        let limit = ((14000.0 / bin).floor() as usize + 1).min(N/2 + 1);
        let mut edges = [0; BANDS + 1];
        for i in 0..BANDS {
            let hz = 40.0 * 350.0_f32.powf(i as f32 / BANDS as f32);
            let first = if i == 0 { 1 } else { edges[i-1] + 1 };
            edges[i] = ((hz / bin).ceil() as usize).max(first).min(limit);
        }
        edges[BANDS] = limit;
        Self { hwnd, samples: [0.0; N], used: 0, window, edges, ref_db: -36.0, held: [0.0; BANDS] }
    }

    fn decay(&mut self) {
        self.held = self.held.map(|v| if v < 0.002 { 0.0 } else { v * 0.78 });
        publish(self.hwnd, self.held);
    }

    fn silence(&mut self) {
        self.used = 0;
        self.decay();
    }

    fn push(&mut self, sample: f32) {
        self.samples[self.used] = sample;
        self.used += 1;
        if self.used != N { return; }
        self.analyze();
        self.samples.copy_within(HOP..N, 0);
        self.used = N - HOP;
    }

    fn analyze(&mut self) {
        let mean = self.samples.iter().sum::<f32>() / N as f32;
        let rms2 = self.samples.iter().map(|s| (s - mean).powi(2)).sum::<f32>() / N as f32;
        if rms2 < 1e-9 {
            self.decay();
            return;
        }
        let mut re = [0.0; N];
        let mut im = [0.0; N];
        for i in 0..N {
            let reversed = i.reverse_bits() >> (usize::BITS - N.trailing_zeros());
            re[reversed] = (self.samples[i] - mean) * self.window[i];
        }
        let mut span = 2;
        while span <= N {
            let half = span / 2;
            let (sin, cos) = (-std::f32::consts::TAU / span as f32).sin_cos();
            let (mut wr, mut wi) = (1.0, 0.0);
            for j in 0..half {
                for a in (j..N).step_by(span) {
                    let b = a + half;
                    let tr = wr * re[b] - wi * im[b];
                    let ti = wi * re[b] + wr * im[b];
                    re[b] = re[a] - tr;
                    im[b] = im[a] - ti;
                    re[a] += tr;
                    im[a] += ti;
                }
                (wr, wi) = (wr*cos - wi*sin, wi*cos + wr*sin);
            }
            span *= 2;
        }
        let db: [f32; BANDS] = std::array::from_fn(|i| {
            let pwr = (self.edges[i]..self.edges[i+1])
                .map(|k| re[k]*re[k] + im[k]*im[k]).sum::<f32>();
            let amp = pwr.sqrt() * 4.0 / N as f32;
            20.0 * amp.max(1e-9).log10() + EQ_DB[i]
        });
        let peak_db = db.into_iter().fold(f32::NEG_INFINITY, f32::max);
        if peak_db > -72.0 {
            let target = (peak_db + 0.5).clamp(-62.0, -2.0);
            let rate = if target > self.ref_db { 0.25 } else { 0.010 };
            self.ref_db += (target - self.ref_db) * rate;
        }
        let cur = db.map(|v| ((v - (self.ref_db - 19.0)) / 19.0).clamp(0.0, 1.0).powf(1.35));
        self.held = if CONSUMED.swap(false, Ordering::AcqRel) { cur } else {
            std::array::from_fn(|i| self.held[i].max(cur[i]))
        };
        publish(self.hwnd, self.held);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{MSG, PeekMessageW, PM_REMOVE};

    #[test]
    fn volume_steps_four_percent_and_clamps_at_both_ends() {
        for (level, steps, expected) in [(0.5, 1, 0.54), (0.5, -2, 0.42), (0.5, 0, 0.5),
            (0.99, 1, 1.0), (0.03, -1, 0.0), (1.0, 12, 1.0), (0.0, -12, 0.0)] {
            let next = volume_level(level, steps);
            assert!((0.0..=1.0).contains(&next));
            assert!((next - expected).abs() < f32::EPSILON);
        }
    }

    #[test]
    fn silence_discards_partial_window_and_wakes_once_on_fresh_audio() {
        // A null HWND posts to this thread's own queue; no desktop window or audio endpoint.
        let wake = || unsafe {
            let id = crate::WM_APP_AUDIO_ACTIVE;
            PeekMessageW(&mut MSG::default(), None, id, id, PM_REMOVE).as_bool()
        };
        assert!(!wake());
        let mut fft = Spectrum::new(HWND::default(), 48_000);
        for _ in 0..N-1 { fft.push(0.9); }
        fft.held[0] = 0.1;
        fft.held[1] = 0.001;
        fft.silence();
        assert_eq!(fft.held[0], 0.1 * 0.78);
        assert_eq!(fft.held[1], 0.0);
        let decayed = fft.held;
        let tone = |i: usize| (std::f32::consts::TAU * i as f32 / 32.0).sin();
        for i in 0..N-1 { fft.push(tone(i)); }
        assert_eq!(fft.used, N-1);
        assert_eq!(fft.held, decayed);
        assert!(!wake());
        fft.push(tone(N-1));
        assert_eq!(fft.used, N-HOP);
        assert!(has_signal() && wake());
        for i in N..N+HOP { fft.push(tone(i)); }
        assert!(!wake());
        publish(fft.hwnd, [0.0; BANDS]);
        assert_eq!(levels(), [0.0; BANDS]);
    }
}
