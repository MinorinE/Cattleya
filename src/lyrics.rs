//! Per-track synchronized lyrics. Only the worker touches the disk or network.
use std::collections::VecDeque;
use std::ffi::c_void;
use std::io::Read;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::{config, smtc::MediaSnapshot};

pub(crate) const WM_LYRICS_READY: u32 = WM_APP + 8;
const DEBOUNCE: Duration = Duration::from_millis(320);
const NEGATIVE_TTL: Duration = Duration::from_secs(300);
const TEMPORARY_TTL: Duration = Duration::from_secs(5);
const CACHE_LIMIT: usize = 30;
const MAX_LRC: usize = 256 * 1024;
const MAX_RESPONSE: usize = 2 * 1024 * 1024;

// The service limit outlives a player session and any individual worker.
static LRCLIB_COOLDOWN: Cooldown = Cooldown(Mutex::new(None));

#[derive(Default)]
struct Cooldown(Mutex<Option<Instant>>);

impl Cooldown {
    fn check(&self, now: Instant) -> Result<(), Miss> {
        let until = *self.0.lock().unwrap_or_else(|e| e.into_inner());
        match until {
            Some(at) if at > now => Err(Miss::RateLimited(at)),
            _ => Ok(()),
        }
    }

    fn extend(&self, until: Instant) {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        *slot = (*slot).max(Some(until));
    }

    fn fetch(&self, now: impl Fn() -> Instant, send: impl FnOnce() -> Option<String>) -> Result<String, Miss> {
        self.check(now())?;
        if let Some(body) = send() { return Ok(body); }
        // A 429/503 or an overlapping response may have extended the limit.
        self.check(now())?;
        Err(Miss::Temporary)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Word {
    pub(crate) start_ms: i64,
    pub(crate) end_ms: i64,
    pub(crate) byte_start: usize,
    pub(crate) byte_end: usize,
}

#[derive(Clone, Debug, Eq, PartialEq, Default)]
pub(crate) struct LyricLine {
    pub(crate) end_ms: Option<i64>,
    pub(crate) words: Arc<[Word]>,
    pub(crate) at_ms: i64,
    pub(crate) text: Arc<str>,
    pub(crate) translation: Option<Arc<str>>,
}

type Lines = Arc<[LyricLine]>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Caption {
    Line { line: LyricLine, next: Option<Arc<str>> },
    Notice(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Miss { NoMatch, Temporary, RateLimited(Instant) }

type Lookup = Result<Lines, Miss>;

fn stamp(s: &str) -> Option<i64> {
    let (min, rest) = s.split_once(':')?;
    let (sec, frac) = rest.split_once('.').unwrap_or((rest, ""));
    if min.is_empty() || min.len() > 4 || sec.len() != 2 || frac.len() > 3
        || (frac.is_empty() && rest.contains('.'))
        || !min.bytes().chain(sec.bytes()).chain(frac.bytes()).all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let seconds = sec.parse::<i64>().ok()?;
    if seconds >= 60 { return None; }
    let millis = frac.parse::<i64>().unwrap_or(0) * 10_i64.pow(3 - frac.len() as u32);
    Some((min.parse::<i64>().ok()? * 60 + seconds) * 1000 + millis)
}

fn parse_lrc(raw: &str) -> Option<Lines> {
    if raw.len() > MAX_LRC { return None; }
    let mut entries = Vec::new();
    let mut offset = 0i64;
    for row in raw.trim_start_matches('\u{feff}').lines() {
        let mut rest = row.trim();
        if let Some(tag) = rest.strip_prefix("[offset:").and_then(|s| s.strip_suffix(']')) {
            offset = tag.trim().parse::<i32>().unwrap_or(0) as i64;
            continue;
        }
        let start = entries.len();
        while let Some((tag, tail)) = rest.strip_prefix('[').and_then(|s| s.split_once(']')) {
            let Some(ms) = stamp(tag) else { break };
            if entries.len() == 8192 { return None; }
            entries.push((ms, ""));
            rest = tail.trim_start();
        }
        for (_, text) in &mut entries[start..] { *text = rest; }
    }
    // Stable ordering preserves the first displayed language at duplicate times.
    entries.sort_by_key(|&(at, _)| at);
    let mut lines: Vec<LyricLine> = Vec::new();
    let mut bytes = 0;
    for (ms, text) in entries {
        let at_ms = (ms - offset).max(0);
        bytes += text.len();
        if bytes > MAX_LRC * 2 { return None; }
        if let Some(prev) = lines.last_mut().filter(|line| line.at_ms == at_ms) {
            if prev.text.is_empty() {
                prev.text = text.into();
            } else if !text.is_empty() && text != prev.text.as_ref() && prev.translation.is_none() {
                prev.translation = Some(text.into());
            }
        } else {
            lines.push(LyricLine { at_ms, text: text.into(), ..Default::default() });
        }
    }
    // Empty timed lines are intentional breaks, not text to keep showing.
    lines.iter().any(|l| !l.text.is_empty()).then(|| lines.into())
}

fn clock(value: &str) -> Option<i64> {
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    let mut seconds = 0i64;
    for (i, part) in whole.split(':').enumerate() {
        if i > 2 || part.len() > 5 || !part.bytes().all(|b| b.is_ascii_digit()) { return None; }
        let n = part.parse::<i64>().ok()?;
        if i > 0 && n >= 60 { return None; }
        seconds = seconds * 60 + n;
    }
    if fraction.len() > 3 || !fraction.bytes().all(|b| b.is_ascii_digit()) { return None; }
    Some(seconds * 1000 + fraction.parse::<i64>().unwrap_or(0) * 10_i64.pow(3 - fraction.len() as u32))
}

fn xml_text(mut src: &str, out: &mut String) -> Option<()> {
    while let Some((prefix, tail)) = src.split_once('&') {
        out.push_str(prefix);
        let (entity, rest) = tail.split_once(';')?;
        out.push(match entity {
            "amp" => '&', "lt" => '<', "gt" => '>', "quot" => '"', "apos" => '\'',
            _ => {
                let n = entity.strip_prefix('#')?;
                char::from_u32(if let Some(hex) = n.strip_prefix('x') {
                    u32::from_str_radix(hex, 16).ok()?
                } else { n.parse().ok()? })?
            }
        });
        src = rest;
    }
    out.push_str(src);
    Some(())
}

// Borrow tags and accumulate decoded text directly into the two line buffers.
fn parse_ttml(mut xml: &str) -> Option<Lines> {
    #[derive(Clone, Copy)]
    enum Role { Main, Translation, Skip }
    let mut stack = Vec::new();
    let mut lines = Vec::new();
    let (mut text, mut translation, mut words) = (String::new(), String::new(), Vec::new());
    let mut period = None;
    let mut role = Role::Main;
    let mut root = false;
    xml = xml.trim_start_matches('\u{feff}');
    while let Some((content, tail)) = xml.split_once('<') {
        if period.is_some() {
            match role {
                Role::Main => xml_text(content, &mut text)?,
                Role::Translation => xml_text(content, &mut translation)?,
                Role::Skip => {}
            }
        } else if stack.is_empty() && !content.trim().is_empty() { return None; }
        if let Some(comment) = tail.strip_prefix("!--") {
            xml = comment.split_once("-->")?.1;
            continue;
        }
        let (tag, rest) = tail.split_once('>')?;
        xml = rest;
        if tag.starts_with("?xml ") { continue; }
        if let Some(close) = tag.strip_prefix('/') {
            let (name, parent, word): (&str, Role, Option<Word>) = stack.pop()?;
            if name != close.trim() { return None; }
            role = parent;
            if let Some(mut word) = word {
                word.byte_end = text.len();
                // In nested timed spans the inner timings are more precise.
                if word.byte_end > word.byte_start
                    && words.last().is_none_or(|prev: &Word| prev.byte_end <= word.byte_start) {
                    words.push(word);
                }
            }
            if name == "p" {
                let (at_ms, end_ms) = period.take()?;
                if !text.trim().is_empty() {
                    if words.windows(2).any(|w| w[0].end_ms > w[1].end_ms) { words.clear(); }
                    lines.push(LyricLine {
                        at_ms, end_ms: Some(end_ms), text: text.as_str().into(),
                        translation: (!translation.is_empty()).then(|| translation.as_str().into()),
                        words: std::mem::take(&mut words).into(),
                    });
                }
                text.clear();
                translation.clear();
                words.clear();
            }
            continue;
        }
        let tag = tag.trim_end();
        let empty = tag.ends_with('/');
        let tag = tag.trim_end_matches('/');
        let (name, mut attrs) = tag.split_once(char::is_whitespace).unwrap_or((tag, ""));
        if stack.is_empty() {
            if root || name != "tt" { return None; }
            root = true;
        }
        if empty { continue; }
        let parent = role;
        let mut word = None;
        if name == "p" || name == "span" && period.is_some() {
            let (mut begin, mut end) = (None, None);
            while !attrs.trim().is_empty() {
                let (key, value) = attrs.split_once('=')?;
                let value = value.trim_start();
                let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
                let (v, rest) = value[1..].split_once(quote)?;
                attrs = rest;
                match key.trim() {
                    "begin" => begin = Some(clock(v)?),
                    "end" => end = Some(clock(v)?),
                    "ttm:role" if matches!(role, Role::Main) =>
                        role = if v == "x-translation" && translation.is_empty() { Role::Translation } else { Role::Skip },
                    _ => {}
                }
            }
            if name == "p" {
                if period.is_some() || begin? >= end? { return None; }
                period = Some((begin?, end?));
            } else if matches!(role, Role::Main) && (begin.is_some() || end.is_some()) {
                let (start_ms, end_ms) = (begin?, end?);
                if end_ms < start_ms { return None; }
                if start_ms < end_ms {
                    word = Some(Word { start_ms, end_ms, byte_start: text.len(), byte_end: 0 });
                }
            }
        }
        stack.push((name, parent, word));
    }
    if !stack.is_empty() || !xml.trim().is_empty() || lines.is_empty() { return None; }
    lines.sort_by_key(|l| l.at_ms);
    Some(lines.into())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Track {
    ncm_id: Option<u64>,
    title: String,
    artist: String,
    seconds: i64,
}

impl Track {
    fn from_media(m: &MediaSnapshot) -> Option<Self> {
        let t = m.timeline?;
        let duration = t.end_ms.checked_sub(t.start_ms)?;
        if t.track_id != m.track_id || !(500..=3_600_499).contains(&duration) { return None; }
        let title = m.title.trim();
        let artist = m.artist.trim();
        // Never forward a player URL or a filesystem path as track metadata.
        if [title, artist].iter().any(|s| s.is_empty() || s.len() > 512
            || s.contains("://") || s.contains('\\') || s.starts_with("//")
            || s.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:"))
            || s.as_bytes().get(..3).is_some_and(|p| p[0].is_ascii_alphabetic() && p[1] == b':' && p[2] == b'/')
            || s.chars().any(char::is_control))
        {
            return None;
        }
        Some(Self { ncm_id: m.ncm_id, title: title.into(), artist: artist.into(), seconds: (duration + 500) / 1000 })
    }

    fn same_song(&self, other: &Self) -> bool {
        match self.ncm_id {
            Some(id) => other.ncm_id == Some(id),
            None => self == other,
        }
    }

    fn cache_path(&self) -> Option<std::path::PathBuf> {
        // The previous LRCLIB matcher could persist a different recording.
        // Its files have no provenance; do not read them or delete them here.
        let bytes = self.title.bytes().chain([0]).chain(self.artist.bytes())
            .chain([0]).chain(self.seconds.to_le_bytes());
        let hash = bytes.fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
        Some(config::app_data_dir().ok()?.join("lyrics").join(format!("lrclib-v2-{hash:016x}.lrc")))
    }
}

struct Entry {
    track: Track,
    result: Lookup,
    retry_at: Option<Instant>,
}

#[derive(Default)]
pub(crate) struct Lyrics {
    selected: Option<Track>,
    track_id: Option<u64>,
    result: Option<Lookup>,
    loading: bool, // a refresh may still be running while old text is visible
    cache: VecDeque<Entry>,
    worker: Option<Arc<Mailbox>>,
}

impl Lyrics {
    // Called on media notifications or an enable transition, never from paint.
    pub(crate) fn sync(&mut self, hwnd: HWND, media: Option<&MediaSnapshot>) {
        self.sync_inner(hwnd, media, false);
    }

    pub(crate) fn replay(&mut self, hwnd: HWND, media: Option<&MediaSnapshot>) {
        self.sync_inner(hwnd, media, true);
    }

    fn sync_inner(&mut self, hwnd: HWND, media: Option<&MediaSnapshot>, replay: bool) {
        if media.is_none_or(|m| matches!(m.status, "Stopped" | "Closed")) {
            self.clear_and_shrink();
            return;
        }
        let media = media.filter(|m| m.advancing());
        let selected = media.and_then(Track::from_media);
        let track_id = media.map(|m| m.track_id);
        if self.selected.as_ref().zip(selected.as_ref()).is_some_and(|(old, new)| old.same_song(new))
            && (self.loading || (!replay && self.track_id == track_id)) {
            self.track_id = track_id;
            return;
        }
        self.track_id = track_id;
        if self.selected.is_none() && selected.is_none() { return; }
        self.selected = selected;
        self.result = None;
        self.loading = false;
        if let Some(worker) = &self.worker {
            worker.cancel();
        }
        let Some(track) = &self.selected else { return };
        if let Some(i) = self.cache.iter().position(|entry| entry.track.same_song(track)) {
            if let Some(entry) = self.cache.remove(i) {
                if entry.retry_at.is_none_or(|at| Instant::now() < at) {
                    self.result = Some(entry.result.clone());
                    self.cache.push_front(entry);
                    return;
                }
                // Keep the old text visible while the worker tries a better source.
                if entry.result.is_ok() {
                    self.result = Some(entry.result.clone());
                    self.cache.push_front(entry);
                }
            }
        }
        if self.worker.is_none() {
            let worker = Arc::new(Mailbox::default());
            let thread = worker.clone();
            let target = hwnd.0 as isize;
            if std::thread::Builder::new().name("lyrics".into()).spawn(move || {
                thread.run(target);
            }).is_err() {
                self.result.get_or_insert(Err(Miss::Temporary));
                crate::log(format_args!("lyrics: worker_unavailable"));
                return;
            }
            self.worker = Some(worker);
        }
        if let Some(worker) = &self.worker {
            self.loading = true;
            worker.submit(track.clone());
        }
    }

    pub(crate) fn take_ready(&mut self) -> bool {
        let Some(mut entry) = self.worker.as_ref().and_then(|worker| worker.lock().ready.take()) else {
            return false;
        };
        if Some(&entry.track) != self.selected.as_ref() { return false; }
        if matches!(entry.result, Err(Miss::RateLimited(_))) {
            // A waiting request is still live. Do not poison the cache or hide good text.
            if self.lines().is_some() { return false; }
            self.result = Some(entry.result);
            return true;
        }
        self.loading = false;
        if let Some(Ok(old)) = &self.result {
            if entry.result.is_err() || (has_words(old) && !entry.result.as_deref().is_ok_and(has_words)) {
                entry.result = Ok(old.clone());
            }
        }
        self.cache.retain(|e| !e.track.same_song(&entry.track));
        self.result = Some(entry.result.clone());
        if self.cache.len() == CACHE_LIMIT { self.cache.pop_back(); }
        self.cache.push_front(entry);
        // A miss also replaces the loading label, even when the UI is idle.
        true
    }

    fn lines(&self) -> Option<&[LyricLine]> {
        self.result.as_ref()?.as_deref().ok()
    }

    pub(crate) fn timed(&self) -> Option<bool> {
        self.lines().map(has_words)
    }

    pub(crate) fn current_line(&self, pos_ms: i64) -> Option<LyricLine> {
        let lines = self.lines()?;
        let i = lines.partition_point(|l| l.at_ms <= pos_ms);
        lines.get(i.checked_sub(1)?).filter(|l| !l.text.is_empty() && l.end_ms.is_none_or(|end| pos_ms < end)).cloned()
    }

    pub(crate) fn next_line(&self, pos_ms: i64) -> Option<LyricLine> {
        let lines = self.lines()?;
        let i = lines.partition_point(|l| l.at_ms <= pos_ms);
        lines[i..].iter().find(|l| !l.text.is_empty()).cloned()
    }

    pub(crate) fn next_change_ms(&self, pos_ms: i64) -> Option<i64> {
        let lines = self.lines()?;
        let i = lines.partition_point(|l| l.at_ms <= pos_ms);
        let end = i.checked_sub(1).and_then(|j| lines[j].end_ms).filter(|&end| end > pos_ms);
        end.into_iter().chain(lines.get(i).map(|l| l.at_ms)).min()
    }

    // A new SMTC publication can precede its UI message. Never combine a
    // caption from the old track with that newer clock, even for one frame.
    pub(crate) fn sample(&self, media: &MediaSnapshot, now: Instant, deep: bool,
        preview: Option<f32>) -> (Option<Caption>, Option<Instant>) {
        // Only L3 has a status row. The island always falls back to the title.
        let hint = |text: &'static str| deep.then_some(Caption::Notice(text));
        if media.status != "Playing" || media.timeline.is_some_and(|t| t.frozen) { return (None, None); }
        let Some(t) = media.timeline.filter(|t| t.end_ms > t.start_ms && t.track_id == media.track_id)
        else { return (hint("暂无可用播放进度"), None) };
        if self.track_id != Some(media.track_id) { return (None, None); }
        match &self.result {
            None if self.selected.is_none() => return (hint("当前曲目信息不可用"), None),
            None => return (hint("正在查找同步歌词…"), None),
            Some(Err(Miss::NoMatch)) => return (hint("未找到匹配的同步歌词"), None),
            Some(Err(Miss::Temporary)) => return (hint("歌词查询暂时失败"), None),
            Some(Err(Miss::RateLimited(_))) => return (hint("歌词服务限流，稍后自动重试"), None),
            Some(Ok(_)) => {}
        }
        let duration = t.end_ms.saturating_sub(t.start_ms);
        let base = t.position_ms.saturating_sub(t.start_ms);
        let elapsed = now.saturating_duration_since(t.captured_at).as_millis() as i64;
        let pos = preview.map_or_else(|| base.saturating_add(elapsed).clamp(0, duration),
            |p| (f64::from(p.clamp(0.0, 1.0)) * duration as f64).round() as i64);
        let change = self.next_change_ms(pos);
        let caption = self.current_line(pos).map(|mut line| {
            line.end_ms = change;
            Caption::Line { line, next: if deep { self.next_line(pos).map(|l| l.text) } else { None } }
        }).or_else(|| hint(if self.lines().and_then(|l| l.first()).is_some_and(|line| line.at_ms > pos) {
            "等待首句歌词"
        } else {
            "当前时段暂无歌词"
        }));
        let deadline = change
            .filter(|&at| preview.is_none() && at <= duration)
            .and_then(|at| t.captured_at.checked_add(Duration::from_millis(at.saturating_sub(base) as u64)));
        (caption, deadline)
    }

    pub(crate) fn clear_and_shrink(&mut self) {
        self.track_id = None;
        if let Some(worker) = self.worker.take() {
            let mut state = worker.lock();
            state.stopped = true;
            state.pending = None;
            state.ready = None;
            state.notify_at = None;
            worker.wake.notify_one();
        }
        self.selected = None;
        self.result = None;
        self.loading = false;
        self.cache.clear();
        self.cache.shrink_to_fit();
    }
}

impl Drop for Lyrics {
    fn drop(&mut self) { self.clear_and_shrink(); }
}

struct Request {
    at: Instant,
    track: Track,
    lrclib_only: bool,
}

#[derive(Default)]
struct State {
    generation: u64,
    pending: Option<Request>,
    ready: Option<Entry>,
    notify_at: Option<Instant>,
    stopped: bool,
}

impl State {
    fn finish(&mut self, generation: u64, entry: Entry, now: Instant) {
        if self.stopped || generation != self.generation { return; }
        // The UI may take the notice immediately. Its lifetime must not own the retry.
        if let Err(Miss::RateLimited(at)) = &entry.result {
            self.pending = Some(Request { at: *at, track: entry.track.clone(), lrclib_only: true });
        }
        self.ready = Some(entry);
        self.notify_at = Some(now);
    }

    fn next_wake(&mut self, now: Instant, post: impl FnOnce() -> bool) -> Option<Instant> {
        if self.stopped { return None; }
        if self.ready.is_none() {
            self.notify_at = None;
        } else if self.notify_at.is_some_and(|at| at <= now) {
            // Only retry the wake. A full Win32 queue must never restart HTTP.
            self.notify_at = (!post()).then(|| now + Duration::from_millis(100));
        }
        self.notify_at.into_iter().chain(self.pending.as_ref().map(|r| r.at)).min()
    }
}

// A single replaceable slot coalesces bursts; idle workers sleep without a timer.
// The UI never waits on a join, HTTP, or file I/O. A discarded generation cannot
// repopulate the cache, post a result or start another request after shutdown.
#[derive(Default)]
struct Mailbox {
    state: Mutex<State>,
    wake: Condvar,
}

impl Mailbox {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn cancel(&self) {
        let mut state = self.lock();
        state.generation = state.generation.wrapping_add(1);
        state.pending = None;
        state.ready = None;
        state.notify_at = None;
        self.wake.notify_one();
    }

    fn submit(&self, track: Track) {
        let mut state = self.lock();
        state.pending = Some(Request { at: Instant::now() + DEBOUNCE, track, lrclib_only: false });
        self.wake.notify_one();
    }

    fn current(&self, generation: u64) -> bool {
        let state = self.lock();
        !state.stopped && state.generation == generation
    }

    fn run(&self, target: isize) {
        loop {
            let mut state = self.lock();
            if state.stopped { return; }
            let now = Instant::now();
            let deadline = state.next_wake(now, || unsafe {
                PostMessageW(HWND(target as *mut c_void), WM_LYRICS_READY, WPARAM(0), LPARAM(0)).is_ok()
            });
            let Some(at) = deadline else {
                drop(self.wake.wait(state).unwrap_or_else(|e| e.into_inner()));
                continue;
            };
            if at > now {
                drop(self.wake.wait_timeout(state, at - now).unwrap_or_else(|e| e.into_inner()));
                continue;
            }
            let Some(request) = state.pending.take() else { continue };
            let generation = state.generation;
            drop(state);
            let (result, retry_at) = lookup(&request, || self.current(generation));
            let category = match &result {
                Ok(lines) if has_words(lines) => "ready_words",
                Ok(_) => "ready_lines",
                Err(Miss::NoMatch) => "no_synced_match",
                Err(Miss::Temporary) => "temporary_failure",
                Err(Miss::RateLimited(_)) => "rate_limited",
            };
            self.lock().finish(generation, Entry { track: request.track, result, retry_at }, Instant::now());
            crate::log(format_args!("lyrics: {category}"));
        }
    }
}

// NCM YRC stores absolute milliseconds and durations, including a third
// per-word field. Parentheses in the lyrics are not necessarily time tags.
fn yrc_line(row: &str) -> Option<LyricLine> {
    let (timing, mut rest) = row.strip_prefix('[')?.split_once(']')?;
    let (start, duration) = timing.split_once(',')?;
    let at_ms = i64::from(start.parse::<u32>().ok()?);
    let duration = duration.parse::<u32>().ok()?;
    if duration == 0 { return None; }
    let mut words = Vec::new();
    let mut text = String::new();
    while !rest.is_empty() {
        let (tag, tail) = rest.strip_prefix('(')?.split_once(')')?;
        let mut parts = tag.split(',');
        let start_ms = i64::from(parts.next()?.parse::<u32>().ok()?);
        let length = parts.next()?.parse::<u32>().ok()?;
        let end_ms = start_ms + i64::from(length);
        let next = tail.match_indices('(').find(|(i, _)| {
            tail[*i + 1..].split_once(',').is_some_and(|(s, _)| s.parse::<u32>().is_ok())
        }).map_or(tail.len(), |(i, _)| i);
        let byte_start = text.len();
        text.push_str(&tail[..next]);
        if next > 0 && length > 0 {
            words.push(Word { start_ms, end_ms, byte_start, byte_end: text.len() });
        }
        rest = &tail[next..];
    }
    if text.is_empty() { return None; }
    if words.len() < 2 || words.windows(2).any(|w| w[0].end_ms > w[1].end_ms) { words.clear(); }
    Some(LyricLine { at_ms, end_ms: Some(at_ms + i64::from(duration)),
        text: text.into(), words: words.into(), translation: None })
}

fn has_words(lines: &[LyricLine]) -> bool {
    lines.iter().any(|l| !l.words.is_empty())
}

fn netease_lyrics(body: &str) -> Option<Lines> {
    let root = crate::netease_cdp::Json::parse(body.trim_start_matches('\u{feff}'))?;
    let field = |key: &str| {
        // Json borrows escaped string contents without the surrounding quotes.
        let raw = root.field(key)?.field("lyric")?.string()?;
        let quoted = format!("\"{raw}\"");
        string(&mut quoted.as_str())
    };
    let timed = field("yrc").and_then(|raw| {
        let mut lines: Vec<_> = raw.lines().filter_map(yrc_line).collect();
        if !has_words(&lines) { return None; }
        lines.sort_by_key(|l| l.at_ms);
        Some(Lines::from(lines))
    });
    let mut lines = timed.or_else(|| parse_lrc(&field("lrc")?))?;
    // A translation has its own offset. Never let it advance the original clock
    // or replace a deliberate blank line during an instrumental break.
    for key in ["ytlrc", "tlyric"] {
        if key == "ytlrc" && !has_words(&lines) { continue; }
        let Some(translations) = field(key).and_then(|raw| parse_lrc(&raw)) else { continue };
        for line in Arc::make_mut(&mut lines) {
            if line.text.is_empty() || line.translation.is_some() { continue; }
            if let Ok(i) = translations.binary_search_by_key(&line.at_ms, |l| l.at_ms) {
                let text = &translations[i].text;
                if !text.is_empty() && text != &line.text { line.translation = Some(text.clone()); }
            }
        }
    }
    Some(lines)
}

fn by_id(id: u64, mut get: impl FnMut(&str, &str) -> Option<String>) -> Option<(String, Lines, bool)> {
    let mut plain = None;
    for (host, prefix) in [
        ("amll-ttml-db.gbclstudio.cn", ""),
        ("raw.githubusercontent.com", "/amll-dev/amll-ttml-db/main"),
    ] {
        if let Some(xml) = get(host, &format!("{prefix}/ncm-lyrics/{id}.ttml")) {
            if let Some(lines) = parse_ttml(&xml) {
                if has_words(&lines) { return Some((xml, lines, true)); }
                plain = Some((xml, lines, false));
            } else {
                crate::log(format_args!("lyrics: {host} invalid TTML"));
            }
        }
    }
    let url = format!("/api/song/lyric?id={id}&lv=-1&tv=-1&yv=-1&ytv=-1");
    if let Some(body) = get("music.163.com", &url) {
        if let Some(lines) = netease_lyrics(&body) {
            if has_words(&lines) || plain.is_none() { return Some((body, lines, false)); }
        }
    }
    plain
}

// Only timed AMLL is a permanent hit. A transient miss must not pin a track
// to the old LRC cache forever. Keep stale lyrics available while offline.
fn cached_id(path: &std::path::Path) -> Option<(Lines, Option<Duration>)> {
    let file = std::fs::File::open(path).ok()?;
    let age = file.metadata().ok()?.modified().ok()?.elapsed().ok()?;
    let mut data = String::new();
    file.take(MAX_RESPONSE as u64 + 1).read_to_string(&mut data).ok()?;
    if data.len() > MAX_RESPONSE { return None; }
    decode_cached(&data, age)
}

fn decode_cached(data: &str, age: Duration) -> Option<(Lines, Option<Duration>)> {
    let remaining = NEGATIVE_TTL.saturating_sub(age);
    if let Some(lines) = parse_ttml(data) {
        let ttl = (!has_words(&lines)).then_some(remaining);
        Some((lines, ttl))
    } else {
        Some((netease_lyrics(data)?, Some(remaining)))
    }
}

fn lookup(request: &Request, current: impl Fn() -> bool) -> (Lookup, Option<Instant>) {
    let track = &request.track;
    let retry = || Instant::now() + NEGATIVE_TTL;
    if let Some(id) = track.ncm_id.filter(|_| !request.lrclib_only) {
        let path = config::app_data_dir().ok().map(|dir| dir.join("lyrics").join(format!("ncm-{id}.txt")));
        let cached = path.as_deref().and_then(cached_id);
        if let Some((lines, ttl)) = &cached {
            if ttl.is_none_or(|d| !d.is_zero()) {
                return (Ok(lines.clone()), ttl.map(|d| Instant::now() + d));
            }
        }
        if let Some((data, lines, permanent)) = by_id(id, |host, url| {
            if !current() { return None; }
            download(host, url, &current)
        }) {
            if let Some((old, _)) = &cached {
                if has_words(old) && !has_words(&lines) { return (Ok(old.clone()), Some(retry())); }
            }
            if let Some(path) = path.filter(|_| current()) { let _ = config::write_atomic(&path, &data, true); }
            return (Ok(lines), (!permanent).then(retry));
        }
        if let Some((lines, _)) = cached { return (Ok(lines), Some(retry())); }
    }
    let result = lrclib(track, current);
    let retry_at = cache_deadline(track, &result, Instant::now());
    (result, retry_at)
}

fn cache_deadline(track: &Track, result: &Lookup, now: Instant) -> Option<Instant> {
    match result {
        Err(Miss::RateLimited(_)) => None, // scheduled by the worker, never cached
        Err(Miss::Temporary) => Some(now + TEMPORARY_TTL),
        Err(Miss::NoMatch) => Some(now + NEGATIVE_TTL),
        Ok(_) => track.ncm_id.map(|_| now + NEGATIVE_TTL),
    }
}

fn lrclib(track: &Track, current: impl Fn() -> bool) -> Lookup {
    let path = track.cache_path();
    if let Some(file) = path.as_ref().and_then(|p| std::fs::File::open(p).ok()) {
        let mut text = String::new();
        if file.take(MAX_LRC as u64 + 1).read_to_string(&mut text).is_ok() {
            if let Some(lines) = parse_lrc(&text) { return Ok(lines); }
        }
    }
    let query = format!("track_name={}&artist_name={}", encode(&track.title), encode(&track.artist));
    let paths = [
        format!("/api/get?{query}&duration={}", track.seconds),
        format!("/api/search?{query}"),
    ];
    for path_and_query in paths {
        if !current() { return Err(Miss::Temporary); }
        let body = LRCLIB_COOLDOWN.fetch(Instant::now, || download("lrclib.net", &path_and_query, &current))?;
        if !current() { return Err(Miss::Temporary); }
        if let Some(found) = response(&body, track)? {
            if let Some(path) = path.as_ref().filter(|_| found.exact && current()) {
                let _ = config::write_atomic(path, &found.raw, true);
            }
            return Ok(found.lines);
        }
        if path_and_query.starts_with("/api/get?") {
            std::thread::sleep(Duration::from_millis(230));
        }
    }
    Err(Miss::NoMatch)
}

fn encode(s: &str) -> String {
    const HEX: &[u8] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 15) as usize] as char);
        }
    }
    out
}

#[derive(Debug, PartialEq)]
struct LrcMatch { raw: String, lines: Lines, exact: bool }

// LRCLIB v1 returns a flat record (/get) or an array of those records (/search).
// Parse quoted fields, not substring matches inside plainLyrics or YAML.
fn response(body: &str, track: &Track) -> Result<Option<LrcMatch>, Miss> {
    use Miss::Temporary;
    let mut src = body.trim();
    let array = src.starts_with('[');
    if array {
        src = src[1..].trim_start();
        if src == "]" { return Ok(None); }
    }
    let mut best = None;
    let mut closest = f64::INFINITY;
    let expected_title = track.title.to_lowercase();
    let expected_artist = track.artist.to_lowercase();
    let normalized_title = normalize_title(&expected_title);
    let normalized_artist = normalize_artist(&expected_artist);
    loop {
        src = src.strip_prefix('{').ok_or(Temporary)?.trim_start();
        let (mut name, mut artist, mut duration, mut lrc) = (None, None, None, None);
        loop {
            let field = string(&mut src).ok_or(Temporary)?;
            src = src.trim_start().strip_prefix(':').ok_or(Temporary)?.trim_start();
            if src.starts_with('"') {
                let value = string(&mut src).ok_or(Temporary)?;
                match field.as_str() {
                    "trackName" => name = Some(value),
                    "artistName" => artist = Some(value),
                    "syncedLyrics" => lrc = Some(value),
                    _ => {}
                }
            } else {
                let n = src.find([',', '}']).ok_or(Temporary)?;
                let atom = src[..n].trim();
                if field == "duration" { duration = atom.parse::<f64>().ok(); }
                if !matches!(atom, "true" | "false" | "null") && !atom.parse::<f64>().is_ok_and(f64::is_finite) {
                    return Err(Temporary);
                }
                src = &src[n..];
            }
            src = src.trim_start();
            if let Some(rest) = src.strip_prefix('}') {
                src = rest.trim_start();
                break;
            }
            src = src.strip_prefix(',').ok_or(Temporary)?.trim_start();
        }
        if let (Some(title), Some(artist), Some(duration), Some(lrc)) = (name, artist, duration, lrc) {
            let delta = (duration - track.seconds as f64).abs();
            if delta <= 4.0 {
                let title = title.trim().to_lowercase();
                let artist = artist.trim().to_lowercase();
                let exact = title == expected_title && artist == expected_artist;
                let equivalent = !exact && normalize_title(&title) == normalized_title
                    && normalize_artist(&artist) == normalized_artist;
                let score = delta + if exact { 0.0 } else { 10.0 };
                if (exact || equivalent) && score < closest {
                    if let Some(lines) = parse_lrc(&lrc) {
                        best = Some(LrcMatch { raw: lrc, lines, exact });
                        closest = score;
                    }
                }
            }
        }
        if (!array && src.is_empty()) || (array && src == "]") { return Ok(best); }
        if !array { return Err(Temporary); }
        src = src.strip_prefix(',').ok_or(Temporary)?.trim_start();
    }
}

fn normalize_title(s: &str) -> String {
    s.replace('（', "(").replace('）', ")").split_whitespace().collect::<Vec<_>>().join(" ")
}

fn normalize_artist(s: &str) -> String {
    // Only normalize explicit list separators, preserving every artist and
    // literal slashes in names such as AC/DC.
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.replace('、', " / ").split(" / ").map(str::trim).collect::<Vec<_>>().join(" / ")
}

fn string<'a>(src: &mut &'a str) -> Option<String> {
    let mut chars = (*src).strip_prefix('"')?.chars();
    let mut result = String::new();
    while let Some(ch) = chars.next() {
        result.push(match ch {
            '"' => {
                *src = chars.as_str();
                return Some(result);
            }
            '\\' => match chars.next()? {
                c @ ('"' | '\\' | '/') => c,
                'r' => '\r', 'n' => '\n', 't' => '\t', 'b' => '\x08', 'f' => '\x0c',
                'u' => {
                    let hex = |it: &mut std::str::Chars<'_>| (0..4).try_fold(0u32, |v, _| {
                        Some(v * 16 + it.next()?.to_digit(16)?)
                    });
                    let first = hex(&mut chars)?;
                    if (0xd800..=0xdbff).contains(&first) {
                        if chars.next()? != '\\' || chars.next()? != 'u' { return None; }
                        let next = hex(&mut chars)?;
                        if !(0xdc00..=0xdfff).contains(&next) { return None; }
                        char::from_u32(0x10000 + (first - 0xd800) * 1024 + next - 0xdc00)?
                    } else {
                        char::from_u32(first)?
                    }
                }
                _ => return None,
            },
            '\0'..='\x1f' => return None,
            value => value,
        });
    }
    None
}

use crate::winhttp::{
    wide, Handle as Http, WinHttpConnect, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
    WinHttpSetTimeouts,
};

fn response_header(req: &Http, name: &str) -> Option<String> {
    let mut data = [0u16; 128];
    let mut size = std::mem::size_of_val(&data) as u32;
    unsafe {
        if WinHttpQueryHeaders(req.0, 65535, wide(name).as_ptr(), data.as_mut_ptr().cast(),
            &mut size, null_mut()) == 0 { return None; }
    }
    String::from_utf16(data.get(..size as usize / 2)?).ok()
}

fn retry_seconds(value: &str, now: u64) -> Option<u64> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    #[link(name = "winhttp")]
    extern "system" {
        fn WinHttpTimeToSystemTime(value: *const u16, time: *mut SYSTEMTIME) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn SystemTimeToFileTime(time: *const SYSTEMTIME, file: *mut FILETIME) -> i32;
    }
    let value = value.trim();
    if let Ok(seconds) = value.parse::<u32>() { return Some(seconds.into()); }
    if !value.contains(':') { return None; }
    let mut date = SYSTEMTIME::default();
    let mut file = FILETIME::default();
    unsafe {
        if WinHttpTimeToSystemTime(wide(value).as_ptr(), &mut date) == 0
            || SystemTimeToFileTime(&date, &mut file) == 0 { return None; }
    }
    let ticks = (u64::from(file.dwHighDateTime) << 32) | u64::from(file.dwLowDateTime);
    let unix = (ticks / 10_000_000).saturating_sub(11_644_473_600);
    Some(unix.saturating_sub(now))
}

// Synchronous WinHTTP calls are confined to the dedicated worker. Bound each
// phase and stop on cancellation between reads, even for a slow stream.
fn download(host: &str, path: &str, current: &dyn Fn() -> bool) -> Option<String> {
    const AGENT: &str = concat!("Cattleya v", env!("CARGO_PKG_VERSION"), " (", env!("CARGO_PKG_REPOSITORY"), ")");
    let library = host == "lrclib.net";
    let until = Instant::now() + Duration::from_secs(if library { 12 } else { 8 });
    unsafe {
        let session = Http::open_auto(AGENT)?;
        let (dns, connect, send, receive) = if library { (2500, 3000, 2000, 5000) } else { (2000, 2500, 1500, 4000) };
        if WinHttpSetTimeouts(session.0, dns, connect, send, receive) == 0 { return None; }
        let conn = Http::new(WinHttpConnect(session.0, wide(host).as_ptr(), 443, 0))?;
        let req = Http::new(WinHttpOpenRequest(conn.0, null(), wide(path).as_ptr(),
            null(), null(), null(), 0x00800000))?; // WINHTTP_FLAG_SECURE
        // Disable cookies, redirects and automatic authentication. TLS verification stays on.
        let mut disable = 7u32;
        if WinHttpSetOption(req.0, 63, (&mut disable as *mut u32).cast(), 4) == 0 || !current()
            || (library && LRCLIB_COOLDOWN.check(Instant::now()).is_err())
            || WinHttpSendRequest(req.0, null(), 0, null_mut(), 0, 0, 0) == 0 || !current()
            || WinHttpReceiveResponse(req.0, null_mut()) == 0 { return None; }
        let code = req.status_code()?;
        if !library { crate::log(format_args!("lyrics: {host} HTTP {code}")); }
        match code {
            200 => {}
            404 if library => return Some("[]".to_owned()), // a normal miss, still try search
            429 | 503 if library => {
                let now = std::time::SystemTime::UNIX_EPOCH.elapsed().ok()?.as_secs();
                let seconds = response_header(&req, "Retry-After").and_then(|s| retry_seconds(&s, now)).unwrap_or(60);
                LRCLIB_COOLDOWN.extend(Instant::now() + Duration::from_secs(seconds + 1));
                return None;
            }
            _ => return None,
        }
        if library {
            let mime = response_header(&req, "Content-Type")?;
            if !mime.split(';').next()?.trim().eq_ignore_ascii_case("application/json") { return None; }
        }
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 8192];
        while current() && Instant::now() < until {
            let remaining = until.saturating_duration_since(Instant::now()).as_millis() as i32;
            if remaining == 0 || WinHttpSetTimeouts(req.0, dns, connect, send, remaining.min(receive)) == 0 {
                return None;
            }
            let mut n = 0;
            if WinHttpReadData(req.0, chunk.as_mut_ptr().cast(), chunk.len() as u32, &mut n) == 0 {
                return None;
            }
            if n == 0 { return String::from_utf8(bytes).ok(); }
            if bytes.len() + n as usize > MAX_RESPONSE { return None; }
            bytes.extend_from_slice(chunk.get(..n as usize)?);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_track() -> Track {
        Track { ncm_id: None, title: "A 星".into(), artist: "B".into(), seconds: 118 }
    }

    fn test_media() -> MediaSnapshot {
        MediaSnapshot {
            track_id: 42, ncm_id: None, liked: None, order: Default::default(),
            timeline: Some(crate::smtc::TimelineSnapshot {
                track_id: 42, start_ms: 5000, end_ms: 123000, position_ms: 5123,
                frozen: false, captured_at: Instant::now(),
            }),
            app: "player".into(), status: "Playing", title: "A 星".into(), artist: "B".into(),
            album: String::new(), thumbnail: Default::default(), cover_hash: 0,
        }
    }

    // Short excerpts from amll-dev/amll-ttml-db/ncm-lyrics/{186016,1859245776}.ttml.
    const SUNNY: &str = r#"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:ttm="http://www.w3.org/ns/ttml#metadata" xmlns:itunes="http://music.apple.com/lyric-ttml-internal">
        <head><metadata xmlns=""><ttm:agent type="person" xml:id="v1"/></metadata></head>
        <body dur="04:25.541"><div xmlns="" begin="00:29.231" end="04:25.541">
        <p begin="00:29.231" end="00:32.723" ttm:agent="v1" itunes:key="L1"><span begin="00:29.231" end="00:29.692">故</span><span begin="00:29.692" end="00:30.057">事</span><span begin="00:30.057" end="00:30.472">的</span><span begin="00:30.472" end="00:31.329">小</span><span begin="00:31.329" end="00:31.799">黄</span><span begin="00:31.799" end="00:32.723">花</span></p>
        </div></body></tt>"#;

    #[test]
    fn amll_nested_background_does_not_replace_foreground_words() {
        let xml = r#"<tt xmlns:ttm="http://www.w3.org/ns/ttml#metadata" xmlns:itunes="http://music.apple.com/lyric-ttml-internal"><body><div>
        <p begin="34.084" end="36.930" itunes:key="L9" ttm:agent="v1"><span begin="34.084" end="35.166">Oh,</span> <span begin="35.166" end="36.033">whoa</span><span ttm:role="x-bg" begin="35.166" end="36.930"><span begin="35.166" end="36.042">(Ooh-</span><span begin="36.042" end="36.930">woah)</span></span></p>
        </div></body></tt>"#;
        let Some((_, lines, true)) = by_id(1859245776, |host, path| {
            assert_eq!(host, "amll-ttml-db.gbclstudio.cn");
            assert_eq!(path, "/ncm-lyrics/1859245776.ttml");
            Some(xml.into())
        }) else { panic!("AMLL sample rejected") };
        assert_eq!(lines[0].text.as_ref(), "Oh, whoa");
        assert_eq!(lines[0].words.len(), 2);
        assert_eq!(lines[0].words[1].end_ms, 36033);
    }

    #[test]
    fn amll_cache_and_real_playback_clock_drive_island_deadlines() -> windows::core::Result<()> {
        use crate::render::{ActiveModule, ModuleView, Renderer};
        use windows::Win32::UI::WindowsAndMessaging::*;
        use windows::Win32::Foundation::{E_FAIL, HINSTANCE};
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        let stale = r#"{"lrc":{"lyric":"[00:29.23]old"}}"#;
        assert!(matches!(decode_cached(stale, NEGATIVE_TTL), Some((_, Some(d))) if d.is_zero()));
        let (_, lines, permanent) = by_id(186016, |host, path| {
            if host == "amll-ttml-db.gbclstudio.cn" { return Some(stale.into()); }
            assert_eq!(path, "/amll-dev/amll-ttml-db/main/ncm-lyrics/186016.ttml");
            Some(SUNNY.into())
        }).ok_or(E_FAIL)?;
        assert_eq!(lines[0].words.len(), 6);
        assert!(permanent && matches!(decode_cached(SUNNY, NEGATIVE_TTL), Some((_, None))));
        let mut song = test_media();
        song.ncm_id = Some(186016);
        let mut engine = Lyrics::default();
        engine.cache.push_front(Entry {
            track: Track::from_media(&song).ok_or(E_FAIL)?, result: Ok(lines), retry_at: None,
        });
        engine.sync(HWND::default(), Some(&song));
        let mut c = config::Config { enable_lyrics: true, dock_mode: config::DockMode::IslandTop,
            spectrum_enabled: false, ..Default::default() };
        unsafe {
            let mut renderer = Renderer::new(0.0)?;
            let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_LAYERED, windows::core::w!("STATIC"),
                None, WS_POPUP, -30000, -30000, 400, 400, None, None,
                HINSTANCE::from(GetModuleHandleW(None)?), None)?;
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            for (enabled, visible) in [(false, true), (true, true), (true, false)] {
                if !visible { let _ = ShowWindow(hwnd, SW_HIDE); }
                c.karaoke_lyrics = enabled;
                let now = Instant::now();
                let t = song.timeline.as_mut().ok_or(E_FAIL)?;
                t.captured_at = now;
                t.position_ms = t.start_ms + 29500;
                let (caption, next) = engine.sample(&song, now, false, None);
                assert_eq!(next, Some(now + Duration::from_millis(3223)));
                renderer.paint(hwnd, &c, 96, Some(&song), caption, false, false,
                    ActiveModule::Music, ModuleView::default(), None, None)?;
                assert_eq!(renderer.lyric_deadline().is_some(), enabled && visible);
                if let Some(pixel) = renderer.lyric_deadline() {
                    assert!(pixel >= now + crate::frame::KARAOKE_PERIOD && Some(pixel) < next);
                }
            }
            DestroyWindow(hwnd)?;
        }
        Ok(())
    }

    #[test]
    fn lrclib_retry_after_accepts_seconds_and_absolute_gmt_dates() {
        let date = "Sun, 06 Nov 1994 08:49:37 GMT";
        assert_eq!(retry_seconds(" 120 ", 0), Some(120));
        assert_eq!(retry_seconds(date, 784_111_657), Some(120));
        assert_eq!(retry_seconds(date, 784_111_778), Some(0));
        assert_eq!(retry_seconds("invalid", 0), None);
    }

    #[test]
    fn lrclib_blocks_requests_until_the_latest_service_deadline() {
        let cooldown = Cooldown::default();
        let now = Instant::now();
        let until = now + Duration::from_secs(31);
        assert_eq!(cooldown.fetch(|| now, || {
            cooldown.extend(until);
            None
        }), Err(Miss::RateLimited(until)));
        let mut sent = 0;
        for sec in [1, 29, 30] {
            let blocked = cooldown.fetch(|| now + Duration::from_secs(sec), || { sent += 1; None });
            assert_eq!(blocked, Err(Miss::RateLimited(until)));
        }
        assert_eq!(sent, 0);
        let response = cooldown.fetch(|| until, || { sent += 1; Some("[]".to_owned()) });
        assert_eq!(response, Ok("[]".to_owned()));
        assert_eq!(sent, 1);
        assert_eq!(cooldown.fetch(|| until, || None), Err(Miss::Temporary));
    }

    #[test]
    fn lrclib_deadline_survives_worker_replacement_and_consuming_the_notice() {
        let cooldown = Cooldown::default(); // isolate this test from concurrent runs
        let now = Instant::now();
        let at = |sec| now + Duration::from_secs(sec);
        let mut engine = Lyrics::default();
        let first = engine.worker.get_or_insert_default().clone();
        let mut song = test_media();
        engine.sync(HWND::default(), Some(&song));
        cooldown.extend(at(31));
        engine.clear_and_shrink();
        assert!(first.lock().stopped);
        cooldown.extend(at(20)); // a late, shorter response cannot lift the limit
        let worker = engine.worker.get_or_insert_default().clone();
        song.title = "Second".into();
        engine.sync(HWND::default(), Some(&song));
        let generation = worker.lock().generation;
        let track = worker.lock().pending.take().expect("second track").track;
        let miss = cooldown.check(at(29)).expect_err("still cooling down");
        assert_eq!(miss, Miss::RateLimited(at(31)));
        assert_eq!(cache_deadline(&track, &Err(miss), at(29)), None);
        assert_eq!(cache_deadline(&track, &Err(Miss::Temporary), at(29)), Some(at(34)));
        assert_eq!(cache_deadline(&track, &Err(Miss::NoMatch), at(29)), Some(at(329)));
        worker.lock().finish(generation, Entry { track: track.clone(), result: Err(miss), retry_at: None }, at(29));
        assert_eq!(worker.lock().next_wake(at(29), || true), Some(at(31)));
        assert!(engine.take_ready());
        assert!(engine.cache.is_empty() && engine.loading);
        assert_eq!(engine.sample(&song, at(29), true, None).0, Some(Caption::Notice("歌词服务限流，稍后自动重试")));
        engine.replay(HWND::default(), Some(&song));
        assert_eq!(worker.lock().next_wake(at(30), || panic!("already consumed")), Some(at(31)));
        assert_eq!(cooldown.check(at(31)), Ok(()));
        let retry = worker.lock().pending.take().expect("autonomous retry");
        assert!(retry.lrclib_only && retry.at == at(31) && retry.track == track);
        let result = parse_lrc("[00:01]available").ok_or(Miss::Temporary);
        worker.lock().finish(generation, Entry { track, result, retry_at: None }, at(31));
        assert!(engine.take_ready());
        assert!(!engine.loading && engine.cache.len() == 1);
        assert_eq!(engine.current_line(1000).map(|l| l.text), Some("available".into()));
    }

    #[test]
    fn full_queue_retries_until_accepted_and_cancels_stale_wakes() {
        let worker = Mailbox::default();
        let now = Instant::now();
        let at = |ms| now + Duration::from_millis(ms);
        let entry = || Entry { track: test_track(), result: Err(Miss::NoMatch), retry_at: Some(now + NEGATIVE_TTL) };
        worker.lock().finish(0, entry(), now);
        let mut attempts = 0;
        for ms in [0, 100, 200, 300] {
            assert_eq!(worker.lock().next_wake(at(ms), || { attempts += 1; false }), Some(at(ms + 100)));
            assert_eq!(worker.lock().next_wake(at(ms + 50), || panic!("busy retry")), Some(at(ms + 100)));
        }
        assert_eq!(worker.lock().next_wake(at(400), || { attempts += 1; true }), None);
        assert_eq!(attempts, 5);
        assert!(worker.lock().ready.is_some());
        assert!(worker.current(0));
        assert_eq!(worker.lock().next_wake(at(500), || panic!("duplicate wake")), None);
        worker.lock().finish(0, entry(), at(600));
        assert_eq!(worker.lock().next_wake(at(600), || false), Some(at(700)));
        assert!(worker.lock().ready.take().is_some());
        assert_eq!(worker.lock().next_wake(at(700), || panic!("consumed")), None);
        let limited = || Entry { track: test_track(), result: Err(Miss::RateLimited(at(1500))), retry_at: None };
        worker.lock().finish(0, limited(), at(800));
        assert_eq!(worker.lock().next_wake(at(800), || false), Some(at(900)));
        worker.cancel();
        worker.lock().finish(0, limited(), at(850));
        assert_eq!(worker.lock().next_wake(at(900), || panic!("cancelled")), None);
        worker.lock().stopped = true;
        worker.lock().finish(1, entry(), at(1000));
        assert_eq!(worker.lock().next_wake(at(1000), || panic!("stopped")), None);
    }

    #[test]
    fn ncm_uses_only_the_requested_object_and_keeps_the_original_clock() {
        let raw = r#"{
            "other":{"lrc":{"lyric":"[00:00]wrong"}},"label":"yrc",
            "lrc":{"lyric":"[00:01]A\u661f\n[00:02]\n[00:03]B"},
            "tlyric":{"lyric":"[offset:100]\n[00:01.10]first\n[00:01.60]extra\n[00:02.10]break"}
        }"#;
        let lines = netease_lyrics(raw).expect("synthetic NCM response");
        assert_eq!(lines.len(), 3);
        assert_eq!((lines[0].at_ms, lines[0].text.as_ref()), (1000, "A星"));
        assert_eq!(lines[0].translation.as_deref(), Some("first"));
        assert!(lines[1].text.is_empty() && lines[1].translation.is_none());
        assert_eq!(lines[2].at_ms, 3000);
        assert!(netease_lyrics(r#"{"lrc":{},"tlyric":{"lyric":"[00:01]only translation"}}"#).is_none());
    }

    #[test]
    fn ncm_yrc_fills_missing_translations_per_line() {
        let raw = r#"{"yrc":{"lyric":"[1000,500](1000,200,0)A(1200,300,0)B\n[2000,500](2000,250,0)C(2250,250,0)D"},
            "ytlrc":{"lyric":"[00:01]primary"},"tlyric":{"lyric":"[00:01]other\n[00:02]fallback"}}"#;
        let lines = netease_lyrics(raw).expect("synthetic YRC response");
        assert_eq!(lines[0].translation.as_deref(), Some("primary"));
        assert_eq!(lines[1].translation.as_deref(), Some("fallback"));
        assert_eq!(lines[1].words.len(), 2);
    }

    #[test]
    fn ncm_yrc_preserves_absolute_word_times_and_translation_when_amll_is_missing() {
        let Some((_, lines, false)) = by_id(186003, |host, url| {
            if host != "music.163.com" { return None; }
            assert!(url.contains("&yv=-1&ytv=-1"));
            Some(r#"{"lrc":{"lyric":"[00:23.33]plain"},"yrc":{"lyric":"[0,0](0,0,0)credit\n[23330,460](23330,250,0)今(23580,210,0)天"},"ytlrc":{"lyric":"[00:23.330]Today"}}"#.into())
        }) else { panic!("YRC fallback") };
        assert_eq!(lines[0].text.as_ref(), "今天");
        assert_eq!(lines[0].translation.as_deref(), Some("Today"));
        assert_eq!(lines[0].words[1].start_ms, 23580);
        assert_eq!(lines[0].words[1].end_ms, 23790);
        assert_eq!(lines[0].words[1].byte_start, 3);
    }

    #[test]
    fn ttml_uses_decoded_byte_ranges_and_respects_line_ends() {
        let xml = r#"<tt><body><div><p begin="1.025" end="00:00:03.500"><span begin="1.025" end="2.0">星&amp;</span> <span begin="2" end="3.50">😀</span><span ttm:role="x-roman">xing</span><span ttm:role="x-translation">Star &lt;3</span></p><p begin="00:04" end="00:05">整句</p></div></body></tt>"#;
        let Some(lines) = parse_ttml(xml) else { panic!("valid TTML") };
        let first = &lines[0];
        assert_eq!((first.at_ms, first.end_ms, first.translation.as_deref()), (1025, Some(3500), Some("Star <3")));
        assert_eq!(first.text.as_ref(), "星& 😀");
        let slices: Vec<_> = first.words.iter().map(|w|
            (w.start_ms, w.end_ms, &first.text[w.byte_start..w.byte_end])).collect();
        assert_eq!(slices, [(1025, 2000, "星&"), (2000, 3500, "😀")]);
        assert!(lines[1].words.is_empty());
        let mut engine = Lyrics::default();
        engine.result = Some(Ok(lines));
        assert_eq!(engine.next_change_ms(2000), Some(3500));
        assert!(engine.current_line(3500).is_none());
        assert_eq!(engine.current_line(4000).map(|l| l.text), Some("整句".into()));
    }

    #[test]
    fn missing_or_malformed_ttml_falls_through_to_netease() {
        for response in [None, Some("<tt><p begin='1' end='3'>truncated"), Some("<tt><p begin='bad' end='3'>x</p></tt>")] {
            let mut hosts = Vec::new();
            let result = by_id(45, |host, path| {
                hosts.push(host.to_owned());
                if host == "music.163.com" {
                    assert!(path.contains("id=45&"));
                    Some(r#"{"lrc":{"lyric":"[00:01]Hi"},"tlyric":{"lyric":"[00:01]你好"}}"#.into())
                } else {
                    assert!(path.ends_with("/ncm-lyrics/45.ttml"));
                    response.map(str::to_owned)
                }
            });
            assert_eq!(hosts, ["amll-ttml-db.gbclstudio.cn", "raw.githubusercontent.com", "music.163.com"]);
            let Some((_, lines, false)) = result else { panic!("NCM fallback") };
            assert_eq!(lines[0].translation.as_deref(), Some("你好"));
        }
    }

    #[test]
    fn only_playing_lines_can_schedule_pixels() {
        use crate::frame::{hold_pixel, karaoke_time, KARAOKE_PERIOD};
        let mut media = test_media();
        let now = Instant::now();
        let mut line = LyricLine { text: "A".into(), ..Default::default() };
        let caption = |line| Some(Caption::Line { line, next: None });
        assert!(karaoke_time(&caption(line.clone()), Some(&media), now).is_some());
        line.words = vec![Word { start_ms: 0, end_ms: 500, byte_start: 0, byte_end: 1 }].into();
        let timed = caption(line);
        assert!(karaoke_time(&timed, Some(&media), now).is_some());
        media.status = "Paused";
        assert!(karaoke_time(&timed, Some(&media), now).is_none());
        media.status = "Playing";
        assert!(karaoke_time(&Some(Caption::Notice("…")), Some(&media), now).is_none());
        assert!(hold_pixel(Duration::from_millis(33), 10.0));
        assert!(hold_pixel(KARAOKE_PERIOD, 0.999));
        assert!(!hold_pixel(KARAOKE_PERIOD, -1.0));
    }

    #[test]
    fn expands_sorts_merges_and_skips_non_timestamps() {
        let lines = parse_lrc("\u{feff}[ar:Artist]\r\n[00:09.01][00:01.125]Hello\n\
            [00:01.125]你好\n[00:01.125]Hello\n[00:60.0]bad\n[01:00.15]End");
        let Some(lines) = lines else { panic!("expected timed lines") };
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].at_ms, 1125);
        assert_eq!(lines[0].text.as_ref(), "Hello");
        assert_eq!(lines[0].translation.as_deref(), Some("你好"));
        assert_eq!(lines[1].at_ms, 9010);
        assert!(lines[1].translation.is_none());
        assert_eq!(lines[2].at_ms, 60150);
        assert!(parse_lrc("not timed\n[01:xx.02]A\n[99:30.9999]B\n[00:01.000]").is_none());
    }

    #[test]
    fn binary_search_and_wakes_cover_intro_breaks_seeks_and_end() {
        let mut engine = Lyrics::default();
        engine.result = parse_lrc("[offset:100]\n[00:01.20]first\n[00:03.100]\n[00:04.100]last").map(Ok);
        for (pos, expected, change) in [
            (-1, None, Some(1100)), (1099, None, Some(1100)),
            (1100, Some("first"), Some(3000)), (3000, None, Some(4000)),
            (4000, Some("last"), None), (i64::MAX, Some("last"), None),
            (2999, Some("first"), Some(3000)),
        ] {
            assert_eq!(engine.current_line(pos).as_ref().map(|l| l.text.as_ref()), expected);
            assert_eq!(engine.next_change_ms(pos), change);
        }
        assert_eq!(engine.next_line(1100).map(|l| l.at_ms), Some(4000));
        assert!(engine.next_line(4000).is_none());
    }

    #[test]
    fn lrclib_matches_exact_metadata_closest_duration_and_synced_text() {
        let track = test_track();
        let data = r#"[
            {"artistName":"B","trackName":"a 星","duration":119,"syncedLyrics":"[00:02.00]alternate"},
            {"artistName":"other","trackName":"A 星","duration":118,"syncedLyrics":"[00:02.00]x"},
            {"artistName":"B","trackName":"A 星","duration":118,"syncedLyrics":null},
            {"artistName":"B","trackName":"A \u661f","duration":118.1,"lyricsfile":"\"syncedLyrics\": }",
              "syncedLyrics":"[00:01.12]A\uD83D\uDE00\n[00:01.12]\u4e2d"}
        ]"#;
        let Ok(Some(found)) = response(data, &track) else { panic!("expected matching record") };
        assert!(found.exact);
        assert_eq!(found.lines[0].text.as_ref(), "A😀");
        assert_eq!(found.lines[0].translation.as_deref(), Some("中"));
        assert_eq!(response(&data.replace("118.1", "140").replace("119", "112"), &track), Ok(None));
        assert_eq!(response(r#"{"syncedLyrics":"\ud800"}"#, &track), Err(Miss::Temporary));
        assert_eq!(encode("A +&星"), "A%20%2B%26%E6%98%9F");
    }

    #[test]
    fn lrclib_preserves_versions_and_all_artist_names() {
        let track = Track { title: "Suite (I) Dawn".into(), artist: "A / B".into(), ..test_track() };
        let record = |title, artist| format!(
            r#"{{"artistName":"{artist}","trackName":"{title}","duration":118,"syncedLyrics":"[00:01.00]example"}}"#
        );
        for candidate in [
            record("Suite (II) Night", "A / B"),
            record("Suite (I) Dawn", "A / C"),
            record("Suite (I) Dawn", "A"),
            record("Suite", "A / B"),
        ] {
            assert_eq!(response(&candidate, &track), Ok(None));
        }
        let normalized = record("Suite （I）  Dawn", "A、B");
        assert!(matches!(response(&normalized, &track), Ok(Some(m)) if !m.exact));
        let exact = record("Suite (I) Dawn", "A / B").replace("118", "121");
        assert!(matches!(response(&format!("[{normalized},{exact}]"), &track), Ok(Some(m)) if m.exact));
        assert_ne!(normalize_artist("ac/dc"), normalize_artist("ac / dc"));
    }

    #[test]
    fn media_filters_invalid_or_foreign_timeline_and_private_paths() {
        let mut m = test_media();
        assert_eq!(Track::from_media(&m), Some(test_track()));
        m.track_id += 1;
        assert!(Track::from_media(&m).is_none());
        m.track_id -= 1;
        for path in ["https://localhost/example", "C:/Music/track.mp3", "//media/music/track.mp3", "FILE:/track.mp3"] {
            m.title = path.into();
            assert!(Track::from_media(&m).is_none());
        }
        m.title = "Song".into();
        m.artist = "AC/DC".into();
        assert!(Track::from_media(&m).is_some());
        m.timeline = None;
        assert!(Track::from_media(&m).is_none());
    }

    #[test]
    fn latest_only_stale_results_and_disabled_memory() {
        // No worker thread or network is started by this test.
        let worker = Arc::new(Mailbox::default());
        let first = test_track();
        worker.submit(first.clone());
        let old = worker.lock().generation;
        worker.cancel();
        let mut last = first.clone();
        last.seconds += 10;
        worker.submit(last.clone());
        assert!(!worker.current(old));
        assert_eq!(worker.lock().pending.as_ref().map(|p| &p.track), Some(&last));
        let mut engine = Lyrics::default();
        engine.worker = Some(worker.clone());
        engine.selected = Some(last);
        worker.lock().ready = Some(Entry {
            track: first, result: parse_lrc("[00:00.00]old").ok_or(Miss::NoMatch), retry_at: Some(Instant::now() + NEGATIVE_TTL),
        });
        assert!(!engine.take_ready());
        assert!(engine.result.is_none());
        for seconds in 1..=35 {
            let track = Track { seconds, ..test_track() };
            engine.selected = Some(track.clone());
            worker.lock().ready = Some(Entry {
                track, result: parse_lrc("[00:00.00]new").ok_or(Miss::NoMatch), retry_at: Some(Instant::now() + NEGATIVE_TTL),
            });
            assert!(engine.take_ready());
        }
        assert_eq!(engine.cache.len(), CACHE_LIMIT);
        assert_eq!(engine.cache.back().map(|e| e.track.seconds), Some(6));
        engine.clear_and_shrink();
        assert!(engine.worker.is_none() && engine.result.is_none() && engine.selected.is_none());
        assert_eq!(engine.cache.capacity(), 0);
        let state = worker.lock();
        assert!(state.pending.is_none() && state.ready.is_none() && state.stopped);
    }

    #[test]
    fn expired_memory_fallback_retries_on_replay_without_losing_offline_lyrics() {
        let raw = r#"{"lrc":{"lyric":"[00:01]old"}}"#;
        let Some((lines, ttl)) = decode_cached(raw, Duration::from_secs(299)) else { panic!("valid LRC") };
        assert_eq!(ttl, Some(Duration::from_secs(1)));
        let mut engine = Lyrics::default();
        let worker = engine.worker.get_or_insert_default().clone(); // no HTTP or thread
        let mut m = test_media();
        m.ncm_id = Some(45);
        let track = Track { ncm_id: m.ncm_id, ..test_track() };
        engine.cache.push_front(Entry { track: track.clone(), result: Ok(lines), retry_at: Some(Instant::now()) });
        engine.sync(HWND::default(), Some(&m));
        assert!(worker.lock().pending.take().is_some());
        assert_eq!(engine.current_line(1000).map(|l| l.text), Some("old".into()));
        let failed = || Entry { track: track.clone(), result: Err(Miss::Temporary), retry_at: Some(Instant::now()) };
        worker.lock().ready = Some(failed());
        assert!(engine.take_ready());
        assert_eq!(engine.current_line(1000).map(|l| l.text), Some("old".into()));
        engine.sync(HWND::default(), Some(&m));
        assert!(worker.lock().pending.is_none()); // same playback, no polling
        engine.replay(HWND::default(), Some(&m)); // real repeat keeps the same track ID
        assert!(worker.lock().pending.take().is_some());
        let generation = worker.lock().generation;
        engine.replay(HWND::default(), Some(&m)); // repeated wraps cannot starve a slow refresh
        assert!(worker.current(generation));
        assert!(worker.lock().pending.is_none());
        worker.lock().ready = Some(failed());
        assert!(engine.take_ready());
        assert_eq!(engine.current_line(1000).map(|l| l.text), Some("old".into()));
        m.track_id += 1;
        if let Some(t) = &mut m.timeline { t.track_id = m.track_id; }
        engine.sync(HWND::default(), Some(&m));
        assert!(worker.lock().pending.take().is_some());
        worker.lock().ready = Some(Entry { track, result: parse_ttml(SUNNY).ok_or(Miss::Temporary), retry_at: None });
        assert!(engine.take_ready());
        assert_eq!(engine.timed(), Some(true));
        assert_eq!(engine.cache.len(), 1);
    }

    #[test]
    fn switching_tracks_reuses_worker_and_recent_cache() {
        let worker = Arc::new(Mailbox::default());
        let mut engine = Lyrics::default();
        engine.worker = Some(worker.clone());
        let mut song = test_media();
        let first = song.clone();
        engine.sync(HWND::default(), Some(&song));
        let entry = Entry { track: test_track(), result: Err(Miss::NoMatch), retry_at: Some(Instant::now() + NEGATIVE_TTL) };
        {
            let mut st = worker.lock();
            st.pending = None;
            st.ready = Some(entry);
        }
        assert!(engine.take_ready());
        let generation = worker.lock().generation;
        song.title = "Other song".into();
        engine.sync(HWND::default(), Some(&song));
        assert!(engine.worker.as_ref().is_some_and(|w| Arc::ptr_eq(w, &worker)));
        assert!(!worker.current(generation));
        assert_eq!(worker.lock().pending.as_ref().map(|p| p.track.title.as_str()), Some("Other song"));
        engine.sync(HWND::default(), Some(&first));
        assert_eq!(engine.result, Some(Err(Miss::NoMatch)));
        assert!(worker.lock().pending.is_none());
    }

    #[test]
    fn playback_clock_uses_absolute_deadlines_and_rejects_stale_or_paused_tracks() {
        let mut engine = Lyrics::default();
        let mut song = test_media();
        let start = song.timeline.map(|t| t.captured_at).unwrap_or_else(Instant::now);
        let at = |ms| start + Duration::from_millis(ms);
        song.status = "Paused";
        engine.sync(HWND::default(), Some(&song));
        assert!(engine.worker.is_none());
        let timed = parse_lrc("[00:00.500]A\n[00:01.000]\n[00:01.50]B");
        engine.cache.push_front(Entry { track: test_track(), result: timed.ok_or(Miss::NoMatch), retry_at: None });
        song.status = "Playing";
        engine.sync(HWND::default(), Some(&song));
        assert_eq!(engine.sample(&song, at(0), true, None),
            (Some(Caption::Notice("等待首句歌词")), Some(at(377))));
        assert_eq!(engine.sample(&song, at(0), false, None), (None, Some(at(377))));
        let (line, wake) = engine.sample(&song, at(377), true, None);
        assert!(matches!(line, Some(Caption::Line { next: Some(text), .. }) if text.as_ref() == "B"));
        assert_eq!(wake, Some(at(877)));
        assert_eq!(engine.sample(&song, at(877), true, None),
            (Some(Caption::Notice("当前时段暂无歌词")), Some(at(1377))));
        let (line, wake) = engine.sample(&song, at(410), false, Some(0.5));
        assert!(matches!(line, Some(Caption::Line { line, .. }) if line.at_ms == 1500));
        assert!(wake.is_none());
        song.track_id += 1;
        if let Some(t) = &mut song.timeline { t.track_id = song.track_id; }
        assert_eq!(engine.sample(&song, at(377), true, None), (None, None));
        engine.sync(HWND::default(), Some(&song));
        if let Some(t) = &mut song.timeline { t.frozen = true; }
        assert_eq!(engine.sample(&song, at(377), true, None), (None, None));
        if let Some(t) = &mut song.timeline { t.frozen = false; }
        song.status = "Paused";
        assert_eq!(engine.sample(&song, at(377), true, None), (None, None));
        song.timeline = None;
        assert_eq!(engine.sample(&song, at(377), true, None), (None, None));
    }

    #[test]
    fn no_synced_version_is_not_a_network_or_format_failure() {
        let track = test_track();
        for data in ["[]", "[  ]", r#"[{"syncedLyrics":null,"duration":118}]"#] {
            assert_eq!(response(data, &track), Ok(None));
        }
        for data in ["", "<html>", "[", "{", r#"{"syncedLyrics":"truncated"#] {
            assert_eq!(response(data, &track), Err(Miss::Temporary));
        }
    }

    #[test]
    fn deep_only_diagnostics_settle_without_polling_or_repeating_requests() {
        let mut engine = Lyrics::default();
        let mut song = test_media();
        let now = Instant::now();
        let saved = song.timeline.take();
        engine.sync(HWND::default(), Some(&song));
        assert_eq!(engine.sample(&song, now, true, None), (Some(Caption::Notice("暂无可用播放进度")), None));
        assert_eq!(engine.sample(&song, now, false, None), (None, None));
        assert!(engine.worker.is_none());
        song.timeline = saved;
        let worker = Arc::new(Mailbox::default()); // No network or worker thread in this test.
        engine.worker = Some(worker.clone());
        engine.sync(HWND::default(), Some(&song));
        assert_eq!(engine.sample(&song, now, true, None), (Some(Caption::Notice("正在查找同步歌词…")), None));
        assert!(worker.lock().pending.take().is_some());
        for (error, text) in [(Miss::NoMatch, "未找到匹配的同步歌词"), (Miss::Temporary, "歌词查询暂时失败")] {
            worker.lock().ready = Some(Entry { track: test_track(), result: Err(error), retry_at: Some(now + NEGATIVE_TTL) });
            assert!(engine.take_ready());
            engine.sync(HWND::default(), Some(&song));
            assert!(worker.lock().pending.is_none());
            assert_eq!(engine.sample(&song, now, true, None), (Some(Caption::Notice(text)), None));
            assert_eq!(engine.sample(&song, now, false, None), (None, None));
        }
    }

    #[test]
    fn replay_uses_the_ncm_id_across_clock_and_title_updates_then_releases_on_stop() {
        let mut engine = Lyrics::default();
        let mut m = test_media();
        m.ncm_id = Some(45);
        let mut track = test_track();
        track.ncm_id = m.ncm_id;
        engine.cache.push_front(Entry {
            track, result: parse_lrc("[00:01]Hi").ok_or(Miss::NoMatch), retry_at: Some(Instant::now() + NEGATIVE_TTL),
        });
        m.title.push_str(" (Live)");
        engine.sync(HWND::default(), Some(&m));
        m.track_id += 1;
        if let Some(t) = &mut m.timeline { t.track_id = m.track_id; }
        engine.sync(HWND::default(), Some(&m));
        assert!(engine.worker.is_none() && engine.current_line(1000).is_some());
        assert_eq!(engine.track_id, Some(m.track_id));
        m.status = "Stopped";
        engine.sync(HWND::default(), Some(&m));
        assert!(engine.lines().is_none() && engine.cache.capacity() == 0);
    }

    #[test]
    fn memory_and_negative_hits_never_start_a_request() {
        let mut engine = Lyrics::default();
        for lines in [parse_lrc("[00:01.00]X"), None] {
            engine.cache.push_front(Entry {
                track: test_track(), result: lines.clone().ok_or(Miss::NoMatch), retry_at: Some(Instant::now() + NEGATIVE_TTL),
            });
            engine.sync(HWND::default(), Some(&test_media()));
            engine.replay(HWND::default(), Some(&test_media()));
            assert!(engine.worker.is_none());
            assert_eq!(engine.lines(), lines.as_deref());
            engine.clear_and_shrink();
        }
    }
}
