use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::thread::{self, JoinHandle};

use windows::core::{Error, Interface, Result, RuntimeType};
use windows::Foundation::{
    AsyncOperationCompletedHandler, AsyncStatus, EventRegistrationToken, IAsyncInfo,
    IAsyncOperation, TypedEventHandler,
};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionMediaProperties as Properties,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Media::MediaPlaybackAutoRepeatMode as Repeat;
use windows::Storage::Streams::DataReader;
use windows::Win32::Foundation::{E_ABORT, E_OUTOFMEMORY, HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::{config::Config, log, netease_cdp as cdp, netease_log::NetEaseLog, WM_APP_MEDIA_UPDATE};

mod delivery;
mod subscription;
pub(crate) use delivery::Change;
use delivery::Shared;
use subscription::{Event, Subscription};

const MANAGER_TIMEOUT: Duration = Duration::from_millis(2500);
const PROPS_TIMEOUT: Duration = Duration::from_millis(1500);
const COVER_TIMEOUT: Duration = Duration::from_millis(1500);
const COMMAND_TIMEOUT: Duration = Duration::from_millis(1000);
const TICKS_PER_MS: i64 = 10_000;
const SNAPSHOT_RETRY_DELAYS_MS: [u64; 2] = [250, 750];

#[derive(Default)]
struct SnapshotRetry {
    due: Option<Instant>,
    failures: usize,
}

impl SnapshotRetry {
    fn schedule(&mut self, now: Instant) {
        self.due = SNAPSHOT_RETRY_DELAYS_MS.get(self.failures)
            .map(|&ms| now + Duration::from_millis(ms));
        self.failures = self.failures.saturating_add(1);
    }
}

#[derive(Default)]
struct CancelState {
    shutdown: bool,
    wait_id: u64,
    completed_id: u64,
}

struct Cancel {
    state: Mutex<CancelState>,
    wake: Condvar,
    target: Mutex<Option<isize>>,
}

impl Cancel {
    fn new(raw: isize) -> Self {
        Self {
            state: Mutex::new(CancelState::default()),
            wake: Condvar::new(),
            target: Mutex::new(Some(raw)),
        }
    }

    fn lock(&self) -> MutexGuard<'_, CancelState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn is_shutdown(&self) -> bool {
        self.lock().shutdown
    }

    fn shutdown(&self) {
        *self.target.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let mut st = self.lock();
        st.shutdown = true;
        self.wake.notify_all();
    }

    fn post_update(&self) -> Result<bool> {
        let target = self.target.lock().unwrap_or_else(|e| e.into_inner());
        let Some(raw) = *target else {
            return Ok(false);
        };
        unsafe {
            PostMessageW(
                HWND(raw as *mut core::ffi::c_void),
                WM_APP_MEDIA_UPDATE,
                WPARAM(0),
                LPARAM(0),
            )?;
        }
        Ok(true)
    }
}

fn wait_op<T: RuntimeType + 'static>(
    op: &IAsyncOperation<T>,
    cancel: &Arc<Cancel>,
    timeout: Duration,
) -> Result<T> {
    let info: IAsyncInfo = op.cast()?;
    let id = {
        let mut st = cancel.lock();
        if st.shutdown {
            let _ = info.Cancel();
            return Err(Error::from(E_ABORT));
        }
        if info.Status()? != AsyncStatus::Started {
            return op.GetResults();
        }
        st.wait_id = st.wait_id.wrapping_add(1);
        st.wait_id
    };
    let notify = cancel.clone();
    if let Err(err) = op.SetCompleted(&AsyncOperationCompletedHandler::new(move |_, _| {
        let mut st = notify.lock();
        if st.wait_id == id {
            st.completed_id = id;
            notify.wake.notify_all();
        }
        Ok(())
    })) {
        let _ = info.Cancel();
        return Err(err);
    }
    let deadline = Instant::now() + timeout;
    let completed = {
        let mut st = cancel.lock();
        loop {
            if st.shutdown {
                break false;
            }
            if st.completed_id == id {
                break true;
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break false;
            };
            if remaining.is_zero() {
                break false;
            }
            let (guard, result) = cancel
                .wake
                .wait_timeout(st, remaining)
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
            if result.timed_out() && st.completed_id != id {
                break false;
            }
        }
    };
    if !completed {
        let _ = info.Cancel();
        return Err(Error::from(E_ABORT));
    }
    op.GetResults()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct TimelineSnapshot {
    pub(crate) track_id: u64,
    pub(crate) frozen: bool,
    pub start_ms: i64,
    pub end_ms: i64,
    pub position_ms: i64,
    pub captured_at: Instant,
}

impl TimelineSnapshot {
    pub fn progress_at(&self, now: Instant, playing: bool) -> Option<f32> {
        if self.end_ms <= self.start_ms { return None; }
        let elapsed = if playing && !self.frozen { now.saturating_duration_since(self.captured_at).as_secs_f64() * 1000.0 } else { 0.0 };
        Some(((self.position_ms as f64 - self.start_ms as f64 + elapsed)
            / (self.end_ms as f64 - self.start_ms as f64)).clamp(0.0, 1.0) as f32)
    }

    fn seek_ticks(&self, progress: f32, min_seek: i64, max_seek: i64) -> Option<i64> {
        if !progress.is_finite() || self.end_ms <= self.start_ms { return None; }
        let start = self.start_ms.saturating_mul(TICKS_PER_MS);
        let end = self.end_ms.saturating_mul(TICKS_PER_MS);
        // A player may leave both seek limits at zero. Otherwise the available
        // range can be narrower than the full duration drawn on the card.
        let (min, max) = if (min_seek, max_seek) == (0, 0) {
            (start.max(0), end)
        } else {
            (start.max(0).max(min_seek), end.min(max_seek))
        };
        if max <= min { return None; }
        let fraction = f64::from(progress.clamp(0.0, 1.0));
        let target = start as f64 + (end as f64 - start as f64) * fraction;
        Some((target.round() as i64).clamp(min, max))
    }
}

fn timeline(session: &Session, playing: bool, track_id: u64) -> Result<TimelineSnapshot> {
    let props = session.GetTimelineProperties()?;
    let start_ms = props.StartTime()?.Duration / TICKS_PER_MS;
    let end_ms = props.EndTime()?.Duration / TICKS_PER_MS;
    let mut position_ms = props.Position()?.Duration / TICKS_PER_MS;
    if playing {
        if let Ok(updated) = props.LastUpdatedTime() {
            if updated.UniversalTime > 0 {
                if let Ok(unix) = SystemTime::now().duration_since(UNIX_EPOCH) {
                    let windows_ms = unix.as_millis() as i64 + 11_644_473_600_000;
                    let delta = windows_ms - updated.UniversalTime / TICKS_PER_MS;
                    if delta > 0 && end_ms > start_ms && delta <= end_ms - start_ms {
                        position_ms = position_ms.saturating_add(delta);
                    }
                }
            }
        }
    }
    Ok(TimelineSnapshot { track_id, frozen: false, start_ms, end_ms, position_ms, captured_at: Instant::now() })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Order { Sequential, List, Track, Shuffle }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PlaybackOrder {
    pub mode: Option<Order>,
    repeat: Option<Repeat>,
    shuffle: Option<bool>,
    can_repeat: bool,
    can_shuffle: bool,
}

impl PlaybackOrder {
    fn read(session: &Session) -> Result<Self> {
        let info = session.GetPlaybackInfo()?;
        let controls = info.Controls()?;
        let repeat = info.AutoRepeatMode().and_then(|v| v.Value()).ok();
        let shuffle = info.IsShuffleActive().and_then(|v| v.Value()).ok();
        let can_repeat = controls.IsRepeatEnabled().unwrap_or(false);
        let can_shuffle = controls.IsShuffleEnabled().unwrap_or(false);
        let mode = match (repeat, shuffle) {
            (_, Some(true)) => Some(Order::Shuffle),
            (_, None) if can_shuffle => None,
            (Some(Repeat::Track), _) => Some(Order::Track),
            (Some(Repeat::List), _) => Some(Order::List),
            (Some(Repeat::None), _) => Some(Order::Sequential),
            (None, Some(false)) if !can_repeat => Some(Order::Sequential),
            _ => None,
        };
        Ok(Self { mode, repeat, shuffle, can_repeat, can_shuffle })
    }

    pub fn next(self) -> Option<Order> {
        let modes = [Order::Sequential, Order::List, Order::Track, Order::Shuffle];
        let start = modes.iter().position(|mode| Some(*mode) == self.mode)?;
        (1..4).map(|step| modes[(start + step) % 4]).find(|target| {
            if *target == Order::Shuffle { return self.can_shuffle && self.shuffle.is_some(); }
            let repeat = match target { Order::List => Repeat::List, Order::Track => Repeat::Track, _ => Repeat::None };
            (self.shuffle != Some(true) || self.can_shuffle)
                && (self.repeat == Some(repeat) || (self.can_repeat && self.repeat.is_some())
                    || (self.repeat.is_none() && !self.can_repeat && repeat == Repeat::None))
        })
    }

    fn advance(session: &Session, cancel: &Arc<Cancel>) -> Result<bool> {
        let current = Self::read(session)?;
        let Some(target) = current.next() else { return Ok(false) };
        if target == Order::Shuffle {
            let op = session.TryChangeShuffleActiveAsync(true)?;
            return wait_op(&op, cancel, COMMAND_TIMEOUT);
        }
        let repeat = match target { Order::Track => Repeat::Track, Order::List => Repeat::List, _ => Repeat::None };
        if current.shuffle == Some(true) {
            let op = session.TryChangeShuffleActiveAsync(false)?;
            if !wait_op(&op, cancel, COMMAND_TIMEOUT)? {
                return Ok(false);
            }
        }
        if current.repeat.is_some() && current.repeat != Some(repeat) {
            let op = session.TryChangeAutoRepeatModeAsync(repeat)?;
            return wait_op(&op, cancel, COMMAND_TIMEOUT);
        }
        Ok(true)
    }
}

// All position updates for one track share the pending stream. The first
// render replaces it with immutable pixels, even if more snapshots survive.
#[derive(Default)]
pub(crate) struct Thumbnail {
    pub(crate) len: usize,
    format: &'static str,
    encoded: Mutex<Vec<u8>>,
    decoded: OnceLock<Option<Arc<crate::render::Image>>>,
}

impl Thumbnail {
    pub(crate) fn new(bytes: Vec<u8>) -> Self {
        Self { len: bytes.len(), format: format_of(&bytes), encoded: Mutex::new(bytes), decoded: OnceLock::new() }
    }

    pub(crate) fn image(&self, decode: impl FnOnce(&[u8]) -> Option<Arc<crate::render::Image>>)
        -> Option<Arc<crate::render::Image>> {
        self.decoded.get_or_init(|| {
            let bytes = std::mem::take(&mut *self.encoded.lock().unwrap_or_else(|e| e.into_inner()));
            decode(&bytes)
        }).clone()
    }
}

#[derive(Clone)]
pub(crate) struct MediaSnapshot {
    pub(crate) ncm_id: Option<u64>,
    pub(crate) track_id: u64,
    pub(crate) liked: Option<bool>,
    pub(crate) order: PlaybackOrder,
    pub(crate) timeline: Option<TimelineSnapshot>,
    pub(crate) app: String,
    pub(crate) status: &'static str,
    pub(crate) title: String,
    pub(crate) artist: String,
    pub(crate) album: String,
    pub(crate) thumbnail: Arc<Thumbnail>,
    pub(crate) cover_hash: u64,
}

impl MediaSnapshot {
    pub(crate) fn is_cloudmusic(&self) -> bool {
        let app = self.app.rsplit(['/', '\\']).next().unwrap_or_default();
        app.eq_ignore_ascii_case("cloudmusic") || app.eq_ignore_ascii_case("cloudmusic.exe")
    }

    pub(crate) fn advancing(&self) -> bool {
        self.status == "Playing" && self.timeline.is_some_and(|t| !t.frozen && t.end_ms > t.start_ms)
    }
}

struct Sources {
    preferred: String,
    fallback: bool,
    use_log: bool,
    lyrics: bool,
    port: u16,
    hotkey: String,
}

impl From<&Config> for Sources {
    fn from(c: &Config) -> Self {
        Self {
            preferred: c.preferred_app.as_deref().unwrap_or("").trim().to_lowercase(),
            fallback: c.fallback_any_player,
            use_log: c.netease_log_progress,
            lyrics: c.enable_lyrics,
            port: c.netease_cdp_port,
            hotkey: c.favorite_hotkey.clone(),
        }
    }
}

const LOG_INTERVAL: Duration = Duration::from_millis(400);

#[derive(Default)]
struct NetEase {
    log: NetEaseLog,
    log_due: Option<Instant>,
    log_after: Option<Instant>,
    cdp_due: Option<Instant>,
    cdp_time: Option<TimelineSnapshot>,
    liked: Option<bool>,
    // A new read or a command supersedes an in-flight read, even on the same track.
    pending: Option<Arc<()>>,
}

struct CloudSample {
    request: Arc<()>,
    state: Option<cdp::Snapshot>,
    captured_at: Instant,
}

fn valid_time(t: &TimelineSnapshot) -> bool {
    t.end_ms > t.start_ms.max(0)
}

fn use_log(media: &MediaSnapshot, sources: &Sources) -> bool {
    sources.use_log && media.is_cloudmusic() && !media.timeline.as_ref().is_some_and(valid_time)
}

fn cloud_port(media: &MediaSnapshot, sources: &Sources) -> Option<u16> {
    (sources.port >= 1024 && media.is_cloudmusic()).then_some(sources.port)
}

fn can_fallback<T>(result: &std::result::Result<T, cdp::Error>) -> bool {
    matches!(result, Err(cdp::Error::Unavailable))
}

impl NetEase {
    fn deadline(&self) -> Option<Instant> {
        self.log_due.into_iter().chain(self.cdp_due).min()
    }

    fn refresh_cloud(&mut self, delay: Duration) {
        self.pending = None;
        self.cdp_due = Some(Instant::now() + delay);
    }

    // Do not let the optional HTTP timeout block SMTC pause/track events or
    // the log timer. There is no resident network thread or disabled-port timer.
    fn read_cloud(&mut self, port: u16, track_id: u64, sender: &mpsc::Sender<Signal>) {
        let request = Arc::new(());
        self.pending = Some(request.clone());
        self.cdp_due = None;
        let tx = sender.clone();
        let result = thread::Builder::new().name("cattleya-player-read".into()).spawn(move || {
            let state = cdp::snapshot(port, track_id);
            let _ = tx.send(Signal::Sample(CloudSample { request, state, captured_at: Instant::now() }));
        });
        if let Err(err) = result {
            self.pending = None;
            log(format_args!("WARN player read unavailable: {err}"));
        }
    }

    fn receive(&mut self, sample: CloudSample, media: &MediaSnapshot) {
        if !self.pending.as_ref().is_some_and(|p| Arc::ptr_eq(p, &sample.request)) { return; }
        self.pending = None;
        self.liked = sample.state.and_then(|s| s.get_liked());
        let playing = media.status == "Playing";
        self.cdp_time = sample.state.and_then(|s| s.timeline).map(|(position_ms, end_ms)| TimelineSnapshot {
            track_id: media.track_id, start_ms: 0, position_ms, end_ms,
            captured_at: sample.captured_at, frozen: !playing,
        });
        // Active clients can also be changed from their own UI. An unavailable
        // endpoint sleeps until the next track, playback, setting or user action.
        self.cdp_due = (playing && sample.state.is_some())
            .then(|| Instant::now() + Duration::from_secs(4));
    }

    // Operate on a copy: a fallback timeline must never become a native one.
    fn enrich(&mut self, media: &mut MediaSnapshot, cfg: &Sources, tx: &mpsc::Sender<Signal>,
              external: bool, resync: bool) {
        media.timeline = media.timeline.filter(valid_time);
        if !media.is_cloudmusic() { return; }
        let now = Instant::now();
        let playing = media.status == "Playing";
        let fallback = use_log(media, cfg);
        if fallback || (cfg.use_log && cfg.lyrics) {
            if !playing {
                self.log_due = None;
            } else if self.log_due.map_or_else(
                || external && (fallback || self.log_after.is_none_or(|at| now >= at)),
                |at| now >= at,
            ) {
                let next = now + LOG_INTERVAL;
                self.log_after = Some(next);
                self.log_due = self.log.poll().then_some(next);
            }
            if let Some(mut t) = self.log.match_timeline(&media.title, &media.artist, playing) {
                media.ncm_id = Some(t.track_id);
                if fallback {
                    t.track_id = media.track_id;
                    t.frozen = !playing || !self.log.advancing();
                    media.timeline = Some(t);
                } else {
                    self.log_due = None;
                }
            }
        } else {
            self.log_due = None;
        }

        let Some(port) = cloud_port(media, cfg) else { return };
        if resync { self.refresh_cloud(Duration::ZERO); }
        if self.cdp_due.is_some_and(|at| now >= at) {
            self.read_cloud(port, media.track_id, tx);
        }
        media.liked = self.liked;
        if let Some(t) = self.cdp_time.as_mut() {
            if t.frozen == playing {
                if !playing {
                    let elapsed = now.saturating_duration_since(t.captured_at).as_millis() as i64;
                    t.position_ms = t.position_ms.saturating_add(elapsed).min(t.end_ms);
                }
                t.frozen = !playing;
                t.captured_at = now;
            }
            if media.timeline.is_none() && t.track_id == media.track_id {
                media.timeline = Some(*t);
            }
        }
    }
}

static SNAPSHOT: OnceLock<Shared> = OnceLock::new();
// The active track survives position and playback updates.
// Invalidate queued seeks in the callback, before the worker can process Refresh.
static TRACK_ID: AtomicU64 = AtomicU64::new(0);

pub(crate) fn track_epoch() -> u64 {
    TRACK_ID.load(Ordering::Relaxed)
}

pub(crate) fn shared_snapshot() -> (u64, Option<Arc<MediaSnapshot>>) {
    let Some(shared) = SNAPSHOT.get() else { return (0, None) };
    shared.lock().unwrap_or_else(|err| err.into_inner()).current()
}

pub(crate) fn initial_scan_handled() -> bool {
    SNAPSHOT.get().is_some_and(|shared| shared.lock().unwrap_or_else(|e| e.into_inner()).initial_delivered)
}

pub(crate) fn take_update() -> Change {
    let Some(shared) = SNAPSHOT.get() else { return Change::None };
    shared.lock().unwrap_or_else(|e| e.into_inner()).drain()
}

fn diagnostic(m: &MediaSnapshot) -> String {
    format!("status={} cover bytes={} format={} order={:?} order_next={:?}",
        m.status, m.thumbnail.len, m.thumbnail.format, m.order.mode, m.order.next())
}

pub(crate) fn log_update() {
    if crate::LOG.get().is_none() { return; }
    let (generation, snapshot) = shared_snapshot(); // mutex released before formatting and I/O
    if let Some(m) = snapshot {
        log(format_args!("generation={generation} {}", diagnostic(&m)));
    } else {
        log(format_args!("generation={generation} no active session"));
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum MediaCommand {
    CycleOrder, Previous, PlayPause, Next,
    Favorite { track_id: u64 },
    /// Use the track_id captured at pointer-down, not the one at release.
    Seek { track_id: u64, progress: f32 },
}

enum Signal {
    Select, Event(subscription::Source, Event), Shutdown,
    Command(MediaCommand),
    Configure(Sources),
    Poll,
    Sample(CloudSample),
}

fn execute(binding: &mut Binding, cmd: MediaCommand, cfg: &Sources, cancel: &Arc<Cancel>) -> Result<bool> {
    let session = &binding.session;
    match cmd {
        MediaCommand::Favorite { track_id } => {
            let Some(m) = binding.cached.as_ref().filter(|m| m.is_cloudmusic()) else { return Ok(false) };
            let current = || track_id == m.track_id && track_id == TRACK_ID.load(Ordering::Relaxed)
                && !cancel.is_shutdown();
            if !current() { return Ok(false); }
            let extra = &mut binding.extra;
            if let Some(port) = cloud_port(m, cfg) {
                let result = cdp::toggle_like(port, track_id);
                if !current() { return Ok(false); }
                extra.liked = result.ok().flatten();
                extra.refresh_cloud(Duration::from_millis(250));
                if !can_fallback(&result) { return Ok(result.is_ok()); }
            }
            Ok(current() && !cfg.hotkey.trim().is_empty() && unsafe { crate::desktop::send_hotkey(&cfg.hotkey) })
        }
        MediaCommand::Seek { track_id, progress } => {
            let Some(m) = binding.cached.as_ref() else { return Ok(false) };
            let current = || m.track_id == track_id && track_epoch() == track_id && !cancel.is_shutdown();
            if !progress.is_finite() || !current() { return Ok(false); }
            if let Some(port) = cloud_port(m, cfg) {
                // Use the duration the user actually dragged, including fallback clocks.
                let Some(t) = shared_snapshot().1.and_then(|m| m.timeline)
                    .filter(|t| t.track_id == track_id && valid_time(t)) else { return Ok(false) };
                let seconds = (t.end_ms as f64 - t.start_ms as f64) * f64::from(progress.clamp(0.0, 1.0)) / 1000.0;
                let result = cdp::seek(port, seconds, track_id);
                // A connection can fail because the track changed while waiting.
                if !current() { return Ok(false); }
                if !can_fallback(&result) {
                    binding.extra.refresh_cloud(Duration::from_millis(120));
                    return Ok(result.is_ok());
                }
            }
            let Some(snapshot) = m.timeline.filter(valid_time) else { return Ok(false) };
            if snapshot.track_id != track_id || !session.GetPlaybackInfo()?.Controls()?.IsPlaybackPositionEnabled()? {
                return Ok(false);
            }
            let props = session.GetTimelineProperties()?;
            // Some players expose the new duration before their media-change event.
            if props.StartTime()?.Duration / TICKS_PER_MS != snapshot.start_ms
                || props.EndTime()?.Duration / TICKS_PER_MS != snapshot.end_ms
            {
                return Ok(false);
            }
            let min = props.MinSeekTime()?.Duration;
            let max = props.MaxSeekTime()?.Duration;
            let Some(ticks) = snapshot.seek_ticks(progress, min, max) else { return Ok(false) };
            if !current() { return Ok(false); }
            let op = session.TryChangePlaybackPositionAsync(ticks)?;
            wait_op(&op, cancel, COMMAND_TIMEOUT)
        }
        MediaCommand::CycleOrder => PlaybackOrder::advance(session, cancel),
        MediaCommand::Previous => {
            let op = session.TrySkipPreviousAsync()?;
            wait_op(&op, cancel, COMMAND_TIMEOUT)
        }
        MediaCommand::Next => {
            let op = session.TrySkipNextAsync()?;
            wait_op(&op, cancel, COMMAND_TIMEOUT)
        }
        MediaCommand::PlayPause => {
            let toggled = session
                .TryTogglePlayPauseAsync()
                .and_then(|op| wait_op(&op, cancel, COMMAND_TIMEOUT));
            if matches!(toggled, Ok(true)) { return Ok(true); }
            if cancel.is_shutdown() { return Err(Error::from(E_ABORT)); }
            log(format_args!("SMTC toggle={toggled:?}; trying explicit play/pause"));
            if status(session)? == Status::Playing {
                let op = session.TryPauseAsync()?;
                wait_op(&op, cancel, COMMAND_TIMEOUT)
            } else {
                let op = session.TryPlayAsync()?;
                wait_op(&op, cancel, COMMAND_TIMEOUT)
            }
        }
    }
}

pub(crate) struct Handle {
    tx: mpsc::Sender<Signal>,
    cancel: Arc<Cancel>,
    worker: JoinHandle<()>,
}

impl Handle {
    pub(crate) fn command(&self, cmd: MediaCommand) {
        if self.tx.send(Signal::Command(cmd)).is_err() { log(format_args!("WARN SMTC worker unavailable")); }
    }

    pub(crate) fn configure(&self, c: &Config) {
        if self.tx.send(Signal::Configure(c.into())).is_err() { log(format_args!("WARN SMTC worker unavailable")); }
    }

    pub(crate) fn shutdown(self) {
        self.cancel.shutdown();
        let _ = self.tx.send(Signal::Shutdown);
        if self.worker.is_finished() {
            if self.worker.join().is_err() {
                log(format_args!("WARN SMTC worker panicked"));
            }
        }
    }
}

pub(crate) fn start(hwnd: HWND, config: &Config) -> std::io::Result<Handle> {
    let sources = Sources::from(config);
    let raw = hwnd.0 as isize;
    let shared = SNAPSHOT.get_or_init(Shared::default).clone();
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(Cancel::new(raw));
    let worker_cancel = cancel.clone();
    let sender = tx.clone();
    let worker = thread::Builder::new().name("cattleya-smtc".into()).stack_size(256 * 1024).spawn(move || {
        if let Err(err) = monitor(shared, sender, rx, worker_cancel.clone(), sources) {
            if !worker_cancel.is_shutdown() {
                log(format_args!("ERROR SMTC worker: {err}"));
                // Complete startup even if the system media manager is unavailable.
                let _ = worker_cancel.post_update();
            }
        }
    })?;
    Ok(Handle { tx, cancel, worker })
}

struct ComGuard;
impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn removed(name: &str, result: Result<()>) {
    log(format_args!("SMTC remove {name}: {result:?}"));
}

struct Binding {
    subscription: Subscription,
    cached: Option<MediaSnapshot>,
    extra: NetEase,
    session: Session,
    media: EventRegistrationToken,
    timeline_token: Option<EventRegistrationToken>,
    playback: Option<EventRegistrationToken>,
}

impl Binding {
    fn new(session: Session, subscription: Subscription, tx: &mpsc::Sender<Signal>) -> Result<Self> {
        let media_event = subscription.listener(tx, Event::Media);
        let media = session.MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| {
            media_event();
            Ok(())
        }))?;
        let mut binding = Self { subscription, cached: None, extra: NetEase::default(),
            session, media, timeline_token: None, playback: None };
        let playback = binding.subscription.listener(tx, Event::Playback);
        binding.playback = Some(binding.session.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
            playback();
            Ok(())
        }))?);
        let timeline = binding.subscription.listener(tx, Event::Timeline);
        binding.timeline_token = Some(binding.session.TimelinePropertiesChanged(&TypedEventHandler::new(move |_, _| {
            timeline();
            Ok(())
        }))?);
        Ok(binding)
    }
}

impl Drop for Binding {
    fn drop(&mut self) {
        self.subscription.retire();
        removed("MediaPropertiesChanged", self.session.RemoveMediaPropertiesChanged(self.media));
        if let Some(token) = self.timeline_token.take() {
            removed("TimelinePropertiesChanged", self.session.RemoveTimelinePropertiesChanged(token));
        }
        if let Some(token) = self.playback.take() {
            removed("PlaybackInfoChanged", self.session.RemovePlaybackInfoChanged(token));
        }
    }
}

fn monitor(shared: Shared, tx: mpsc::Sender<Signal>, rx: mpsc::Receiver<Signal>,
           cancel: Arc<Cancel>, mut sources: Sources) -> Result<()> {
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
    let _com = ComGuard;
    let manager_op = Manager::RequestAsync()?;
    let manager = wait_op(&manager_op, &cancel, MANAGER_TIMEOUT)?;
    let sender = tx.clone();
    let sessions = manager.SessionsChanged(&TypedEventHandler::new(move |_, _| {
        let _ = sender.send(Signal::Select);
        Ok(())
    }))?;
    let sender = tx.clone();
    let current = manager.CurrentSessionChanged(&TypedEventHandler::new(move |_, _| {
        TRACK_ID.fetch_add(1, Ordering::Relaxed);
        let _ = sender.send(Signal::Select);
        Ok(())
    }));
    if let Ok(current) = current {
        let mut binding: Option<Binding> = None;
        let mut signal = Signal::Select;
        let mut pending = None;
        let mut retry = SnapshotRetry::default();
        'events: loop {
            if cancel.is_shutdown() { break; }
            // Only coalesce consecutive notifications. Commands and filter changes
            // are FIFO barriers, each followed by its own snapshot refresh.
            let tick = matches!(signal, Signal::Poll | Signal::Sample(_));
            let configured = matches!(signal, Signal::Configure(_));
            let notification = matches!(signal, Signal::Select | Signal::Event(..));
            let seek = matches!(signal, Signal::Command(MediaCommand::Seek { .. }));
            let (mut select, mut refresh, mut playback, mut timeline_changed) = (false, false, false, false);
            match signal {
                Signal::Shutdown => break,
                Signal::Configure(next) => {
                    select = next.preferred != sources.preferred || next.fallback != sources.fallback;
                    if let Some(b) = binding.as_mut() {
                        if sources.port != next.port || sources.use_log != next.use_log {
                            b.extra = NetEase::default();
                        }
                    }
                    sources = next;
                }
                Signal::Sample(sample) => {
                    if let Some(b) = binding.as_mut() {
                        if let Some(m) = b.cached.as_ref() { b.extra.receive(sample, m); }
                    }
                }
                Signal::Poll => {}
                Signal::Command(cmd) => {
                    let result = binding.as_mut().map(|b| execute(b, cmd, &sources, &cancel));
                    if cancel.is_shutdown() { break; }
                    refresh = matches!(cmd, MediaCommand::Next | MediaCommand::Previous);
                    timeline_changed = matches!(cmd, MediaCommand::Seek { .. });
                    playback = !(refresh || timeline_changed || matches!(cmd, MediaCommand::Favorite { .. }));
                    log(format_args!("SMTC command={cmd:?} result={result:?}"));
                }
                first @ (Signal::Select | Signal::Event(..)) => {
                    let mut item = Some(first);
                    while let Some(next) = item {
                        match next {
                            Signal::Shutdown => break 'events,
                            Signal::Select => select = true,
                            Signal::Event(source, kind) => {
                                if binding.as_ref().is_some_and(|b| b.subscription.accepts(&source)) {
                                    match kind {
                                        Event::Media => refresh = true,
                                        Event::Playback => playback = true,
                                        Event::Timeline => timeline_changed = true,
                                    }
                                }
                            }
                            other => { pending = Some(other); break; }
                        }
                        item = rx.try_recv().ok();
                    }
                }
            }
            let result = (|| -> Result<()> {
                if cancel.is_shutdown() { return Ok(()); }
                if notification && !(select || refresh || playback || timeline_changed) { return Ok(()); }
                if refresh || select { retry = SnapshotRetry::default(); }
                if refresh {
                    if let Some(b) = binding.as_mut() { b.cached = None; }
                }
                let timeline_only = timeline_changed && !(refresh || playback || select);
                let mut state = if timeline_only || tick { None } else {
                    binding.as_ref().and_then(|b| status(&b.session).ok())
                };
                if select || (playback && state != Some(Status::Playing)) {
                    let next = choose(&manager, &sources.preferred, sources.fallback)?;
                    let identity = next.as_ref().and_then(|s| s.cast::<windows::core::IUnknown>().ok());
                    let live = state.is_some_and(|s| s != Status::Closed);
                    // A pause alone should not switch between two idle players.
                    let keep_idle = !select && live && !next.as_ref()
                        .is_some_and(|s| status(s).ok() == Some(Status::Playing));
                    if !binding.as_ref().is_some_and(|b| b.subscription.keep(identity.as_ref(), live, keep_idle)) {
                        retry = SnapshotRetry::default();
                        if let Some(previous) = binding.take() {
                            drop(previous);
                            TRACK_ID.fetch_add(1, Ordering::Relaxed);
                            // A failed rebind/read must not leave the previous session actionable.
                            shared.lock().unwrap_or_else(|e| e.into_inner()).publish(None, false);
                        }
                        state = None;
                        if let Some(session) = next {
                            binding = Some(Binding::new(session, Subscription::new(identity), &tx)?);
                        }
                    }
                }
                let snapshot = if let Some(b) = binding.as_mut() {
                    if select && b.cached.as_ref().is_some_and(|m| m.track_id != TRACK_ID.load(Ordering::Relaxed)) {
                        b.cached = None;
                    }
                    let mut resync = configured;
                    if let Some(cached) = b.cached.as_mut() {
                        let old_status = cached.status;
                        if !timeline_only && !tick {
                            cached.order = PlaybackOrder::read(&b.session).unwrap_or_default();
                            cached.status = status_name(match state {
                                Some(value) => value,
                                None => status(&b.session)?,
                            });
                        }
                        resync |= old_status != cached.status;
                        if timeline_changed || playback || old_status != cached.status {
                            cached.timeline = timeline(&b.session, cached.status == "Playing", cached.track_id).ok();
                        }
                    } else if (!timeline_only && !tick) || retry.due.is_some_and(|at| Instant::now() >= at) {
                        // The deadline may fall during a stream of timeline events.
                        // Preserve the file cursor, not the previous track's remote state.
                        b.extra = NetEase { log: std::mem::take(&mut b.extra.log), ..Default::default() };
                        match read_snapshot(&b.session, &cancel) {
                            Ok(fresh) => {
                                retry = SnapshotRetry::default();
                                b.cached = Some(fresh);
                                resync = true;
                            }
                            Err(err) => {
                                if !cancel.is_shutdown() {
                                    shared.lock().unwrap_or_else(|e| e.into_inner()).publish(None, false);
                                    retry.schedule(Instant::now());
                                }
                                return Err(err);
                            }
                        }
                    } else {
                        return Ok(());
                    }
                    let mut shown = b.cached.clone();
                    if let Some(m) = shown.as_mut() {
                        if m.track_id != TRACK_ID.load(Ordering::Relaxed) {
                            // A refresh is queued. Do not sample or publish the old track.
                            b.extra.log_due = None;
                            b.extra.cdp_due = None;
                            return Ok(());
                        }
                        b.extra.enrich(m, &sources, &tx, !tick, resync);
                        if m.track_id != TRACK_ID.load(Ordering::Relaxed) { return Ok(()); }
                    }
                    shown
                } else { None };
                if cancel.is_shutdown() { return Ok(()); }
                shared.lock().unwrap_or_else(|e| e.into_inner()).publish(snapshot, seek);
                Ok(())
            })();
            if cancel.is_shutdown() { break; }
            if let Err(err) = result { log(format_args!("WARN SMTC update: {err}")); }
            let mut deadline = binding.as_ref().and_then(|b| b.extra.deadline())
                .into_iter().chain(retry.due).min();
            match delivery::wake(&shared, || cancel.post_update()) {
                Ok(false) => break,
                Ok(true) => {}
                Err(_) => {
                    let retry = Instant::now() + Duration::from_millis(100);
                    deadline = Some(deadline.map_or(retry, |d| d.min(retry)));
                }
            }
            match pending.take().or_else(|| match deadline {
                None => rx.recv().ok(),
                Some(at) => match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                    Ok(msg) => Some(msg),                    Err(mpsc::RecvTimeoutError::Timeout) => Some(Signal::Poll),
                    Err(mpsc::RecvTimeoutError::Disconnected) => None,
                }
            }) {
                Some(next) => signal = next,
                None => break,
            }
        }
        drop(binding);
        removed("CurrentSessionChanged", manager.RemoveCurrentSessionChanged(current));
    } else {
        removed("SessionsChanged", manager.RemoveSessionsChanged(sessions));
        return current.map(|_| ());
    }
    removed("SessionsChanged", manager.RemoveSessionsChanged(sessions));
    Ok(())
}

fn status(session: &Session) -> Result<Status> {
    session.GetPlaybackInfo()?.PlaybackStatus()
}

fn status_name(value: Status) -> &'static str {
    match value {
        Status::Playing => "Playing",
        Status::Paused => "Paused",
        Status::Stopped => "Stopped",
        Status::Opened => "Opened",
        Status::Changing => "Changing",
        Status::Closed => "Closed",
        _ => "Unknown",
    }
}

fn choose(manager: &Manager, preferred: &str, fallback: bool) -> Result<Option<Session>> {
    let sessions = manager.GetSessions()?;
    let current = manager.GetCurrentSession().ok();
    let mut first = None;
    let mut playing = None;
    let mut matched = None;
    log(format_args!("SMTC sessions count={}", sessions.Size()?));
    for session in &sessions {
        let app = session.SourceAppUserModelId().map(|id| id.to_string_lossy());
        let state = status(&session).map(status_name);
        first.get_or_insert_with(|| session.clone());
        if matches!(state, Ok("Playing")) {
            playing.get_or_insert_with(|| session.clone());
        }
        if !preferred.is_empty() && app.is_ok_and(|id| id.to_lowercase().contains(preferred)) {
            matched.get_or_insert(session);
        }
    }
    // A preferred app can expose several simultaneous sessions. Among
    // matches, follow the manager's playing session rather than list order.
    let current_playing = current.as_ref().and_then(|s| status(s).ok()) == Some(Status::Playing);
    let current_matches = !preferred.is_empty() && current.as_ref().is_some_and(|s|
        s.SourceAppUserModelId().is_ok_and(|v| v.to_string_lossy().to_lowercase().contains(preferred)));
    let selected = if current_playing && current_matches {
        current
    } else if matched.is_some() || (!preferred.is_empty() && !fallback) {
        matched
    } else if current_playing {
        current
    } else {
        playing.or(current).or(first)
    };
    Ok(selected)
}

fn read_snapshot(session: &Session, cancel: &Arc<Cancel>) -> Result<MediaSnapshot> {
    let track_id = TRACK_ID.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    let props_op = session.TryGetMediaPropertiesAsync()?;
    let props = wait_op(&props_op, cancel, PROPS_TIMEOUT)?;
    let cover_bytes = match read_cover(&props, cancel) {
        Ok(bytes) => bytes,
        Err(err) if cancel.is_shutdown() => return Err(err),
        Err(err) => {
            log(format_args!("WARN SMTC thumbnail read failed: {err}"));
            Vec::new()
        }
    };
    let state = status(session)?;
    Ok(MediaSnapshot {
        track_id, ncm_id: None, liked: None,
        order: PlaybackOrder::read(session).unwrap_or_default(),
        timeline: timeline(session, state == Status::Playing, track_id).ok(),
        app: session.SourceAppUserModelId()?.to_string_lossy(),
        status: status_name(state),
        title: props.Title()?.to_string_lossy(),
        artist: props.Artist()?.to_string_lossy(),
        album: props.AlbumTitle()?.to_string_lossy(),
        cover_hash: fnv1a64(&cover_bytes),
        thumbnail: Arc::new(Thumbnail::new(cover_bytes)),
    })
}

// Run each close action before its borrowed stream is released, including on ?.
struct CloseOnDrop<F: FnOnce()>(Option<F>);

impl<F: FnOnce()> Drop for CloseOnDrop<F> {
    fn drop(&mut self) {
        if let Some(close) = self.0.take() { close(); }
    }
}

fn read_cover(props: &Properties, cancel: &Arc<Cancel>) -> Result<Vec<u8>> {
    let Ok(reference) = props.Thumbnail() else { return Ok(Vec::new()) };
    let open_op = reference.OpenReadAsync()?;
    let stream = wait_op(&open_op, cancel, COVER_TIMEOUT)?;
    let _close_stream = CloseOnDrop(Some(|| { let _ = stream.Close(); }));
    let size = stream.Size()?;
    if size == 0 || size > 16 * 1024 * 1024 { return Ok(Vec::new()); }
    let input = stream.GetInputStreamAt(0)?;
    let _close_input = CloseOnDrop(Some(|| { let _ = input.Close(); }));
    let reader = DataReader::CreateDataReader(&input)?;
    let _close_reader = CloseOnDrop(Some(|| { let _ = reader.Close(); }));
    let load_op: IAsyncOperation<u32> = reader.LoadAsync(size as u32)?.cast()?;
    let loaded = wait_op(&load_op, cancel, COVER_TIMEOUT)?;
    if loaded == 0 || u64::from(loaded) > size {
        return Ok(Vec::new());
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(loaded as usize)
        .map_err(|_| Error::from(E_OUTOFMEMORY))?;
    bytes.resize(loaded as usize, 0);
    reader.ReadBytes(&mut bytes)?;
    Ok(bytes)
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    })
}

fn format_of(bytes: &[u8]) -> &'static str {
    if bytes.is_empty() { "none" }
    else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") { "PNG" }
    else if bytes.starts_with(b"\xff\xd8\xff") { "JPEG" }
    else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") { "WebP" }
    else { "other" }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(start_ms: i64, end_ms: i64) -> TimelineSnapshot {
        TimelineSnapshot { track_id: 1, frozen: false, start_ms, end_ms, position_ms: start_ms, captured_at: Instant::now() }
    }
    fn player(app: &str) -> MediaSnapshot {
        MediaSnapshot {
            track_id: 19, ncm_id: None, liked: None, order: PlaybackOrder::default(), timeline: None,
            app: app.into(), status: "Playing", title: "A".into(), artist: "B".into(),
            album: String::new(), thumbnail: Default::default(), cover_hash: 0,
        }
    }

    #[test]
    fn netease_fallback_respects_app_native_timeline_and_pause() {
        let cfg = Sources::from(&Config { netease_cdp_port: 9223, ..Config::default() });
        let (tx, _) = mpsc::channel();
        assert!(!use_log(&player("Spotify.exe"), &cfg) && cloud_port(&player("Spotify.exe"), &cfg).is_none());
        let mut m = player(r"C:\Player\CLOUDMUSIC.EXE");
        assert!(use_log(&m, &cfg) && cloud_port(&m, &cfg) == Some(9223));
        let mut remote = track(0, 200_000);
        remote.track_id = m.track_id;
        let mut extra = NetEase { log_due: Some(Instant::now()), cdp_time: Some(remote), liked: Some(true), pending: Some(Arc::new(())), ..Default::default() };
        m.status = "Paused";
        extra.receive(CloudSample { request: Arc::new(()), state: None, captured_at: Instant::now() }, &m);
        extra.enrich(&mut m, &cfg, &tx, true, false);
        assert!(m.liked == Some(true) && extra.deadline().is_none() && !m.advancing());
        assert!(can_fallback::<()>(&Err(cdp::Error::Unavailable)) && !can_fallback::<()>(&Err(cdp::Error::Indeterminate)));
    }

    #[test]
    fn failed_snapshot_reads_have_two_retry_deadlines() {
        let mut retry = SnapshotRetry::default();
        let now = Instant::now();
        for delay in [Some(250), Some(750), None, None] {
            retry.schedule(now);
            assert_eq!(retry.due, delay.map(|ms| now + Duration::from_millis(ms)));
        }
    }

    #[test]
    fn seek_ticks_clamps_limits_and_rejects_invalid_inputs() {
        let t = track(1_000, 5_000);
        assert_eq!(t.seek_ticks(0.25, 0, 0), Some(20_000_000));
        assert_eq!(t.seek_ticks(0.0, 15_000_001, 40_000_000), Some(15_000_001));
        assert_eq!(track(0, 100).seek_ticks(f32::NAN, 0, 0), None);
        assert_eq!(track(100, 100).seek_ticks(0.5, 0, 0), None);
        assert_eq!(track(100, 200).seek_ticks(0.5, 2_000_000, 1_000_000), None);
    }

    #[test]
    fn rendering_releases_the_stream_and_shares_the_result_across_snapshots() {
        let mut a = player("test");
        a.thumbnail = Arc::new(Thumbnail::new(vec![1; 512 * 1024]));
        let b = a.clone();
        let first = a.thumbnail.image(|bytes| {
            assert_eq!(bytes.len(), 512 * 1024);
            Some(Arc::new(crate::render::Image { w: 1, h: 1, pixels: vec![42] }))
        }).unwrap();
        assert_eq!(b.thumbnail.encoded.lock().unwrap().capacity(), 0);
        assert_eq!(b.thumbnail.len, 512 * 1024);
        let second = b.thumbnail.image(|_| panic!("a timeline update decoded the cover again")).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        let bad = Thumbnail::new(vec![1; 1024]);
        assert!(bad.image(|_| None).is_none());
        assert_eq!(bad.encoded.lock().unwrap().capacity(), 0);
        assert!(bad.image(|_| panic!("retried malformed bytes")).is_none());
    }

    #[test]
    fn publications_are_shared_and_diagnostics_omit_metadata() {
        let mut slot = delivery::Inbox::default();
        let mut item = player("secret-executable");
        item.title = "secret-title".into();
        assert!(!diagnostic(&item).contains("secret"));
        assert_eq!(slot.publish(Some(item), false), 1);
        let ((1, Some(a)), (1, Some(b))) = (slot.current(), slot.current()) else { panic!("expected pub 1") };
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(slot.publish(None, false), 2);
        assert_eq!(a.title, "secret-title");
    }
}
