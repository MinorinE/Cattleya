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

use crate::{log, WM_APP_MEDIA_UPDATE};

const MANAGER_TIMEOUT: Duration = Duration::from_millis(2500);
const PROPS_TIMEOUT: Duration = Duration::from_millis(1500);
const COVER_TIMEOUT: Duration = Duration::from_millis(1500);
const COMMAND_TIMEOUT: Duration = Duration::from_millis(1000);
const TICKS_PER_MS: i64 = 10_000;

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

    fn post_update(&self, generation: u64) -> Result<bool> {
        let target = self.target.lock().unwrap_or_else(|e| e.into_inner());
        let Some(raw) = *target else {
            return Ok(false);
        };
        unsafe {
            PostMessageW(
                HWND(raw as *mut core::ffi::c_void),
                WM_APP_MEDIA_UPDATE,
                WPARAM(generation as usize),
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
    if cancel.is_shutdown() {
        let _ = info.Cancel();
        return Err(Error::from(E_ABORT));
    }
    if info.Status()? != AsyncStatus::Started {
        return op.GetResults();
    }
    let id = {
        let mut st = cancel.lock();
        if st.shutdown {
            None
        } else {
            st.wait_id = st.wait_id.wrapping_add(1);
            Some(st.wait_id)
        }
    };
    let Some(id) = id else {
        let _ = info.Cancel();
        return Err(Error::from(E_ABORT));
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
    pub start_ms: i64,
    pub end_ms: i64,
    pub position_ms: i64,
    pub captured_at: Instant,
}

impl TimelineSnapshot {
    pub fn progress_at(&self, now: Instant, playing: bool) -> Option<f32> {
        if self.end_ms <= self.start_ms { return None; }
        let elapsed = if playing { now.saturating_duration_since(self.captured_at).as_secs_f64() * 1000.0 } else { 0.0 };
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
    Ok(TimelineSnapshot { track_id, start_ms, end_ms, position_ms, captured_at: Instant::now() })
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

#[derive(Clone)]
pub(crate) struct MediaSnapshot {
    pub(crate) order: PlaybackOrder,
    pub(crate) timeline: Option<TimelineSnapshot>,
    pub(crate) app: String,
    pub(crate) status: &'static str,
    pub(crate) title: String,
    pub(crate) artist: String,
    pub(crate) album: String,
    pub(crate) cover_bytes: Arc<[u8]>,
    pub(crate) cover_hash: u64,
}

type Shared = Arc<Mutex<Option<Arc<MediaSnapshot>>>>;
static SNAPSHOT: OnceLock<Shared> = OnceLock::new();
// Guarded by the snapshot mutex, including updates that clear the snapshot.
static GENERATION: AtomicU64 = AtomicU64::new(0);
// The active track survives position and playback updates, unlike GENERATION.
// Invalidate queued seeks in the callback, before the worker can process Refresh.
static TRACK_ID: AtomicU64 = AtomicU64::new(0);

pub(crate) fn shared_snapshot() -> (u64, Option<Arc<MediaSnapshot>>) {
    let Some(shared) = SNAPSHOT.get() else { return (0, None) };
    current_snapshot(shared, &GENERATION)
}

fn current_snapshot(shared: &Shared, generation: &AtomicU64) -> (u64, Option<Arc<MediaSnapshot>>) {
    let slot = shared.lock().unwrap_or_else(|err| err.into_inner());
    (generation.load(Ordering::Relaxed), slot.clone())
}

fn publish_snapshot(shared: &Shared, generation: &AtomicU64, snapshot: Option<MediaSnapshot>) -> u64 {
    let mut slot = shared.lock().unwrap_or_else(|err| err.into_inner());
    *slot = snapshot.map(Arc::new);
    generation.fetch_add(1, Ordering::Relaxed) + 1
}

pub(crate) fn log_update(generation: u64) {
    let Some(shared) = SNAPSHOT.get() else { return };
    let slot = shared.lock().unwrap_or_else(|err| err.into_inner());
    if generation != GENERATION.load(Ordering::Relaxed) {
        return;
    }
    match slot.as_ref() {
        Some(s) => log(format_args!(
            "generation={generation} app={:?} status={} title={:?} artist={:?} album={:?} cover bytes={} format={} order={:?} order_next={:?}",
            s.app, s.status, s.title, s.artist, s.album, s.cover_bytes.len(), format_of(&s.cover_bytes), s.order.mode, s.order.next()
        )),
        None => log(format_args!("generation={generation} no active session")),
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum MediaCommand {
    CycleOrder, Previous, PlayPause, Next,
    /// Use the track_id captured at pointer-down, not the one at release.
    Seek { track_id: u64, progress: f32 },
}

enum Signal {
    Select, Refresh, Playback, Timeline, Shutdown,
    Command(MediaCommand),
    SetFilter(Option<String>, bool),
}

fn execute(binding: &Binding, cmd: MediaCommand, cancel: &Arc<Cancel>) -> Result<bool> {
    let session = &binding.session;
    match cmd {
        MediaCommand::Seek { track_id, progress } => {
            let Some(snapshot) = binding.cached.as_ref().and_then(|s| s.timeline) else {
                return Ok(false);
            };
            if snapshot.track_id != track_id
                || !session.GetPlaybackInfo()?.Controls()?.IsPlaybackPositionEnabled()?
            {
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
            if track_id != TRACK_ID.load(Ordering::Relaxed) || cancel.is_shutdown() { return Ok(false); }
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

    pub(crate) fn set_filter(&self, preferred_app: Option<String>, fallback: bool) {
        if self.tx.send(Signal::SetFilter(preferred_app, fallback)).is_err() { log(format_args!("WARN SMTC worker unavailable")); }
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

pub(crate) fn start(hwnd: HWND, preferred_app: Option<String>, fallback: bool) -> std::io::Result<Handle> {
    let raw = hwnd.0 as isize;
    let shared = SNAPSHOT.get_or_init(|| Arc::new(Mutex::new(None))).clone();
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(Cancel::new(raw));
    let worker_cancel = cancel.clone();
    let sender = tx.clone();
    let worker = thread::Builder::new().name("cattleya-smtc".into()).stack_size(256 * 1024).spawn(move || {
        if let Err(err) = monitor(shared, sender, rx, worker_cancel.clone(), preferred_app, fallback) {
            if !worker_cancel.is_shutdown() {
                log(format_args!("ERROR SMTC worker: {err}"));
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
    app: String,
    cached: Option<MediaSnapshot>,
    session: Session,
    media: EventRegistrationToken,
    timeline_token: Option<EventRegistrationToken>,
    playback: Option<EventRegistrationToken>,
}

impl Binding {
    fn new(session: Session, app: String, tx: &mpsc::Sender<Signal>) -> Result<Self> {
        let sender = tx.clone();
        let media = session.MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| {
            TRACK_ID.fetch_add(1, Ordering::Relaxed);
            let _ = sender.send(Signal::Refresh);
            Ok(())
        }))?;
        let mut binding = Self { app, cached: None, session, media, timeline_token: None, playback: None };
        let sender = tx.clone();
        binding.playback = Some(binding.session.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
            let _ = sender.send(Signal::Playback);
            Ok(())
        }))?);
        let sender = tx.clone();
        binding.timeline_token = Some(binding.session.TimelinePropertiesChanged(&TypedEventHandler::new(move |_, _| {
            let _ = sender.send(Signal::Timeline);
            Ok(())
        }))?);
        Ok(binding)
    }
}

impl Drop for Binding {
    fn drop(&mut self) {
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
           cancel: Arc<Cancel>, preferred: Option<String>, fallback: bool) -> Result<()> {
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
        let _ = sender.send(Signal::Select);
        Ok(())
    }));
    if let Ok(current) = current {
        let mut binding: Option<Binding> = None;
        let mut fallback = fallback;
        let mut preferred = preferred.as_deref().unwrap_or("").trim().to_lowercase();
        let mut last = None;
        let mut signal = Signal::Select;
        let mut pending = None;
        'events: loop {
            if cancel.is_shutdown() { break; }
            // Only coalesce consecutive notifications. Commands and filter changes
            // are FIFO barriers, each followed by its own snapshot refresh.
            let mut select = matches!(signal, Signal::Select);
            let mut refresh = matches!(signal, Signal::Refresh);
            let mut playback = matches!(signal, Signal::Playback);
            let mut timeline_changed = matches!(signal, Signal::Timeline);
            match signal {
                Signal::Shutdown => break,
                Signal::SetFilter(app, allow_fallback) => {
                    preferred = app.as_deref().unwrap_or("").trim().to_lowercase();
                    fallback = allow_fallback;
                    select = true;
                }
                Signal::Command(cmd) => {
                    let result = binding.as_ref().map(|b| execute(b, cmd, &cancel));
                    if cancel.is_shutdown() { break; }
                    refresh = matches!(cmd, MediaCommand::Next | MediaCommand::Previous);
                    timeline_changed = matches!(cmd, MediaCommand::Seek { .. });
                    playback = !(refresh || timeline_changed);
                    log(format_args!("SMTC command={cmd:?} result={result:?}"));
                }
                Signal::Select | Signal::Refresh | Signal::Playback | Signal::Timeline => {
                    while let Ok(next) = rx.try_recv() {
                        match next {
                            Signal::Shutdown => break 'events,
                            Signal::Select => select = true,
                            Signal::Refresh => refresh = true,
                            Signal::Timeline => timeline_changed = true,
                            Signal::Playback => playback = true,
                            other => { pending = Some(other); break; }
                        }
                    }
                }
            }
            let result = (|| -> Result<()> {
                if cancel.is_shutdown() { return Ok(()); }
                if refresh {
                    if let Some(b) = binding.as_mut() { b.cached = None; }
                }
                let timeline_only = timeline_changed && !(refresh || playback || select);
                let mut state = if timeline_only { None } else {
                    binding.as_ref().and_then(|b| status(&b.session).ok())
                };
                if select || (playback && state != Some(Status::Playing)) {
                    let next = choose(&manager, &preferred, fallback)?;
                    let app = next.as_ref().map(|s| s.SourceAppUserModelId()
                        .map(|id| id.to_string_lossy())).transpose()?;
                    let live = state.is_some_and(|s| s != Status::Closed);
                    let same_app = binding.as_ref().map(|b| &b.app) == app.as_ref();
                    // A pause alone should not switch between two idle players.
                    let keep_idle = !select && live && !next.as_ref()
                        .is_some_and(|s| status(s).ok() == Some(Status::Playing));
                    if !(live && same_app || keep_idle) {
                        drop(binding.take());
                        state = None;
                        if let (Some(session), Some(app)) = (next, app) {
                            binding = Some(Binding::new(session, app, &tx)?);
                        }
                    }
                }
                let snapshot = if let Some(b) = binding.as_mut() {
                    if let Some(cached) = b.cached.as_mut() {
                        let old_status = cached.status;
                        if !timeline_only {
                            cached.order = PlaybackOrder::read(&b.session).unwrap_or_default();
                            cached.status = status_name(match state {
                                Some(value) => value,
                                None => status(&b.session)?,
                            });
                        }
                        if timeline_changed || playback || old_status != cached.status {
                            let track_id = cached.timeline.map_or_else(|| TRACK_ID.load(Ordering::Relaxed), |t| t.track_id);
                            cached.timeline = timeline(&b.session, cached.status == "Playing", track_id).ok();
                        }
                    } else if !timeline_only {
                        b.cached = Some(read_snapshot(&b.session, &cancel)?);
                    }
                    b.cached.clone()
                } else { None };
                if cancel.is_shutdown() { return Ok(()); }
                let fingerprint = snapshot.as_ref().map(|s| (
                    s.app.clone(), s.status, s.title.clone(), s.artist.clone(), s.album.clone(),
                    s.cover_bytes.len(), s.cover_hash, s.timeline, s.order,
                ));
                if last.as_ref() == Some(&fingerprint) { return Ok(()); }
                let generation = publish_snapshot(&shared, &GENERATION, snapshot);
                if !cancel.post_update(generation)? {
                    return Ok(());
                }
                last = Some(fingerprint);
                Ok(())
            })();
            if cancel.is_shutdown() { break; }
            if let Err(err) = result { log(format_args!("WARN SMTC update: {err}")); }
            match pending.take().or_else(|| rx.recv().ok()) {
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
        log(format_args!("SMTC candidate app={app:?} status={state:?}"));
        first.get_or_insert_with(|| session.clone());
        if matches!(state, Ok("Playing")) {
            playing.get_or_insert_with(|| session.clone());
        }
        if !preferred.is_empty() && app.is_ok_and(|id| id.to_lowercase().contains(preferred)) {
            matched.get_or_insert(session);
        }
    }
    let selected = if matched.is_some() || (!preferred.is_empty() && !fallback) {
        matched
    } else if current.as_ref().and_then(|s| status(s).ok()) == Some(Status::Playing) {
        current
    } else {
        playing.or(current).or(first)
    };
    let id = selected.as_ref().map(|s| s.SourceAppUserModelId().map(|v| v.to_string_lossy()));
    log(format_args!("SMTC selected app={id:?}"));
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
        order: PlaybackOrder::read(session).unwrap_or_default(),
        timeline: timeline(session, state == Status::Playing, track_id).ok(),
        app: session.SourceAppUserModelId()?.to_string_lossy(),
        status: status_name(state),
        title: props.Title()?.to_string_lossy(),
        artist: props.Artist()?.to_string_lossy(),
        album: props.AlbumTitle()?.to_string_lossy(),
        cover_hash: fnv1a64(&cover_bytes),
        cover_bytes: cover_bytes.into(),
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
    else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") { "GIF" }
    else if bytes.starts_with(b"BM") { "BMP" }
    else if bytes.starts_with(b"II\x2a\0") || bytes.starts_with(b"MM\0\x2a") { "TIFF" }
    else if bytes.starts_with(b"\0\0\x01\0") { "ICO" }
    else { "unknown" }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(start_ms: i64, end_ms: i64) -> TimelineSnapshot {
        TimelineSnapshot { track_id: 1, start_ms, end_ms, position_ms: start_ms, captured_at: Instant::now() }
    }

    #[test]
    fn seek_uses_absolute_100ns_ticks_and_clamps_to_player_limits() {
        let t = track(1_000, 5_000);
        assert_eq!(t.seek_ticks(-0.25, 0, 0), Some(10_000_000));
        assert_eq!(t.seek_ticks(0.25, 0, 0), Some(20_000_000));
        assert_eq!(t.seek_ticks(1.25, 0, 0), Some(50_000_000));
        assert_eq!(t.seek_ticks(0.0, 15_000_001, 40_000_000), Some(15_000_001));
        assert_eq!(t.seek_ticks(1.0, 0, 40_000_000), Some(40_000_000));
        assert_eq!(track(0, 1).seek_ticks(0.5, 0, 0), Some(5_000));
        assert_eq!(track(-1, 1).seek_ticks(0.0, 0, 0), Some(0));
        assert_eq!(track(0, i64::MAX).seek_ticks(1.0, 0, 0), Some(i64::MAX));
    }

    #[test]
    fn seek_rejects_invalid_timelines_and_nonfinite_input() {
        for progress in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(track(0, 100).seek_ticks(progress, 0, 0), None);
        }
        assert_eq!(track(100, 100).seek_ticks(0.5, 0, 0), None);
        assert_eq!(track(100, 50).seek_ticks(0.5, 0, 0), None);
        assert_eq!(track(100, 200).seek_ticks(0.5, 0, 999_999), None);
        assert_eq!(track(100, 200).seek_ticks(0.5, 2_000_000, 1_000_000), None);
    }

    #[test]
    fn readers_share_a_publication_and_keep_it_after_clear() {
        let slot = Arc::new(Mutex::new(None));
        let generation = AtomicU64::new(0);
        assert!(matches!(current_snapshot(&slot, &generation), (0, None)));

        let snapshot = MediaSnapshot {
            order: PlaybackOrder::default(), timeline: None, app: "player".into(), status: "Playing",
            title: "song".into(), artist: String::new(), album: String::new(),
            cover_bytes: Arc::from([1u8, 2, 3]), cover_hash: 1,
        };
        assert_eq!(publish_snapshot(&slot, &generation, Some(snapshot)), 1);
        let first = current_snapshot(&slot, &generation);
        let second = current_snapshot(&slot, &generation);
        let ((1, Some(a)), (1, Some(b))) = (first, second) else { panic!("expected publication 1") };
        assert!(Arc::ptr_eq(&a, &b));

        assert_eq!(publish_snapshot(&slot, &generation, None), 2);
        assert!(matches!(current_snapshot(&slot, &generation), (2, None)));
        assert_eq!(a.title, "song");
        assert_eq!(&*b.cover_bytes, &[1, 2, 3]);
    }
}
