//! Read-only, event-driven fallback for CloudMusic 3.x. The SMTC worker owns
//! the cursor. Between polls retain only playback fields, never a line or URL.
use crate::smtc::TimelineSnapshot;
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    os::windows::fs::MetadataExt,
    path::PathBuf,
    time::{Duration, Instant},
};
use windows::{
    core::PWSTR,
    Win32::{
        Foundation::CloseHandle,
        System::Threading::{
            GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
            PROCESS_QUERY_LIMITED_INFORMATION,
        },
    },
};

#[link(name = "kernel32")]
extern "system" {
    fn GetTickCount64() -> u64;
}

// Query the process image, not its address space. Also used by the CDP port guard.
pub(crate) fn is_cloudmusic(pid: u32) -> bool {
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        let mut code = 0;
        let live = QueryFullProcessImageNameW(
            process, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut len,
        ).is_ok() && GetExitCodeProcess(process, &mut code).is_ok() && code == 259;
        let _ = CloseHandle(process);
        live && String::from_utf16_lossy(&path[..len as usize])
            .rsplit(['\\', '/']).next().is_some_and(|s| s.eq_ignore_ascii_case("cloudmusic.exe"))
    }
}


// Process32* isn't in this project's windows feature set. A name-only
// snapshot is needed only at startup (or restart), never on each frame.
#[repr(C)]
struct ProcessEntry {
    size: u32,
    usage: u32,
    pid: u32,
    heap: usize,
    module: u32,
    threads: u32,
    parent: u32,
    priority: i32,
    flags: u32,
    name: [u16; 260],
}

fn running_pid() -> Option<u32> {
    use windows::Win32::Foundation::HANDLE;
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> HANDLE;
        fn Process32FirstW(handle: HANDLE, entry: *mut ProcessEntry) -> i32;
        fn Process32NextW(handle: HANDLE, entry: *mut ProcessEntry) -> i32;
    }
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(2, 0);
        if snapshot.is_invalid() { return None; }
        let mut entry: ProcessEntry = std::mem::zeroed();
        entry.size = std::mem::size_of::<ProcessEntry>() as u32;
        let mut more = Process32FirstW(snapshot, &mut entry);
        let mut found = None;
        while more != 0 {
            if entry.name[14] == 0 && entry.name[..14].iter().zip(b"cloudmusic.exe")
                .all(|(&w, b)| w <= 127 && (w as u8).eq_ignore_ascii_case(b)) && is_cloudmusic(entry.pid) {
                found = Some(entry.pid);
                break;
            }
            more = Process32NextW(snapshot, &mut entry);
        }
        let _ = CloseHandle(snapshot);
        found
    }
}

const TAIL: u64 = 2 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct NetEaseLog {
    created: Option<u64>,
    offset: u64,
    pid: u32,
    track: Option<Track>,
}

impl NetEaseLog {
    // Playing CloudMusic only: fallback clock or lyrics ID.
    // False means wait for the next SMTC notification instead of polling.
    pub(crate) fn poll(&mut self) -> bool {
        if self.pid != 0 && !is_cloudmusic(self.pid) {
            *self = Self::default();
        }
        if self.pid == 0 {
            let Some(pid) = running_pid() else { return false };
            self.pid = pid;
        }
        let Some(root) = std::env::var_os("LOCALAPPDATA") else { return false };
        let path = PathBuf::from(root).join(r"NetEase\CloudMusic\cloudmusic.elog");
        let Ok(bytes) = self.read_tail(path) else { return false };
        self.consume(bytes, unsafe { GetTickCount64() } as u32, Instant::now(), is_cloudmusic);
        true
    }

    fn read_tail(&mut self, path: PathBuf) -> io::Result<Vec<u8>> {
        // std File shares read, write and delete on Windows. Drop it before parsing.
        let mut file = File::open(path)?;
        let meta = file.metadata()?;
        let len = meta.len();
        if self.created != Some(meta.creation_time()) || self.offset > len {
            self.created = Some(meta.creation_time());
            self.offset = 0;
        }
        let start = self.offset.max(len.saturating_sub(TAIL));
        if start == len { return Ok(Vec::new()); }
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::with_capacity((len - start) as usize);
        file.take(len - start).read_to_end(&mut bytes)?;
        self.offset = start;
        Ok(bytes)
    }

    fn consume(&mut self, mut bytes: Vec<u8>, ticks: u32, now: Instant, active: impl Fn(u32) -> bool) {
        for b in &mut bytes {
            // Each byte encodes the two plaintext nibbles independently of stream offset.
            *b = ((*b << 4) ^ (*b & 0xf0) ^ 0x80) | ((*b >> 4) ^ 3);
        }
        // Don't keep an unfinished record. Seek to its beginning on the next read.
        let Some(last) = bytes.iter().rposition(|&b| b == b'\n') else { return };
        self.offset += last as u64 + 1;
        let mut checked: Vec<(u32, bool)> = Vec::new();
        for line in bytes[..last].split(|&b| b == b'\n') {
            let Ok(text) = std::str::from_utf8(line) else { continue };
            let Some((pid, time, payload)) = header(text) else { continue };
            if pid != self.pid {
                let live = match checked.iter().find(|&&(id, _)| id == pid) {
                    Some(&(_, live)) => live,
                    None => {
                        let live = active(pid);
                        checked.push((pid, live));
                        live
                    }
                };
                if !live { continue; }
                // A separate renderer process can also write diagnostic lines.
                // Only a fresh track may move playback ownership to another PID.
                if self.pid != 0 && !payload.contains(",\"playOneTrackInPlayingList\",")
                    && !payload.contains(",\"nativePlay\",{") && !payload.contains(",\"setPlaying\",{") {
                    continue;
                }
                if self.pid != 0 { self.track = None; }
                self.pid = pid;
            }
            // Chromium's line prefix uses the low 32 bits of uptime in ms.
            let age = ticks.wrapping_sub(time);
            if age > 86_400_000 { continue; }
            let Some(at) = now.checked_sub(Duration::from_millis(age.into())) else { continue };
            self.event(payload, at);
        }
    }

    fn event(&mut self, payload: &str, at: Instant) {
        let native = |s: &str| payload.split_once(s).filter(|(prefix, _)| prefix.len() < 64).map(|(_, rest)| rest.split(',').next().unwrap_or_default().trim());
        if let Some(id) = native("OnLoad:") {
            if let Some(t) = &mut self.track {
                if t.accept(id, true) {
                    t.running = true;
                    t.anchor = at;
                }
            }
            return;
        }
        if let Some(id) = native("OnEnd:") {
            if self.track.as_ref().is_some_and(|t| t.play_id.as_deref() == Some(id)) {
                self.track = None;
            }
            return;
        }
        // JS events are emitted as: <source>,"eventName",arguments.
        let Some((prefix, event)) = payload.split_once(",\"") else { return };
        if prefix.len() > 160 { return; }
        let Some((name, args)) = event.split_once('"') else { return };
        let args = args.trim_start_matches(',').trim();
        if matches!(name, "playOneTrackInPlayingList" | "nativePlay" | "setPlaying") {
            if let Some(track) = Track::parse(args, at) {
                if name == "playOneTrackInPlayingList" || !self.track.as_ref().is_some_and(|t| t.song == track.song) {
                    self.track = Some(track);
                }
            } else if name == "playOneTrackInPlayingList" {
                self.track = None;
            }
            return;
        }
        let Some(t) = &mut self.track else { return };
        if name.starts_with("native播放资源load完成") {
            if field(args, "songId").and_then(number_id) == Some(t.song) {
                t.update(at);
                t.running = true;
            }
            return;
        }
        if matches!(name, "setPlayingPosition" | "loadingSeek") {
            let Ok(sec) = args.split(',').next().unwrap_or_default().trim_matches('"').parse::<f64>() else { return };
            if sec.is_finite() && sec >= 0.0 {
                t.position = ((sec * 1000.0).round() as i64).min(t.duration);
                t.anchor = at;
            }
            return;
        }
        if name.starts_with("onPlayEnd") {
            // Untagged callbacks for a skipped track also arrive *after* the
            // next OnLoad. Only trust a matching ID or a corroborated natural end.
            let id = field(args, "playId").and_then(quoted);
            let finished = args.contains("\"reason\":\"end\"")
                && t.position_at(at) >= t.duration.saturating_sub(1500);
            if id.as_deref().is_some_and(|id| Some(id) == t.play_id.as_deref())
                || (id.is_none() && finished) {
                self.track = None;
            }
            return;
        }
        let (action, id) = match name {
            "native播放state" => match args.split_once(',') {
                Some(("1", rest)) => ("resume", rest),
                Some(("2", rest)) => ("pause", rest),
                _ => return,
            },
            "pause" | "resume" | "PlayerBuffering" | "PlayerBufferingEnd" | "stop playId=" => (name, args),
            _ => return,
        };
        let id = id.split(',').next().unwrap_or_default().trim().trim_matches('"');
        if !t.accept(id, action == "resume" || action == "PlayerBuffering") { return; }
        t.update(at);
        match action {
            "resume" => t.running = true,
            "pause" => t.running = false,
            "PlayerBuffering" => t.buffering = true,
            "PlayerBufferingEnd" => t.buffering = false,
            _ => self.track = None,
        }
    }

    pub(crate) fn advancing(&self) -> bool {
        self.track.as_ref().is_some_and(Track::advancing)
    }

    pub(crate) fn match_timeline(&mut self, title: &str, artist: &str, smtc_playing: bool,
                                 native_ms: Option<i64>) -> Option<TimelineSnapshot> {
        // Title and artist alone can't distinguish two recordings. SMTC may round to seconds.
        if let Some(ms) = native_ms {
            if self.track.as_ref()?.duration.abs_diff(ms) > 1000 { return None; }
        }
        self.snapshot(title, artist, smtc_playing, Instant::now())
    }

    fn snapshot(&mut self, title: &str, artist: &str, playing: bool, now: Instant) -> Option<TimelineSnapshot> {
        let t = self.track.as_mut()?;
        if !t.title.eq_ignore_ascii_case(title.trim()) || t.artist != normalized_artist(artist) {
            return None;
        }
        if t.smtc_paused == playing {
            t.update(now);
            t.smtc_paused = !playing;
        }
        Some(TimelineSnapshot {
            track_id: t.song, // the SMTC worker replaces this with its own generation on publish
            frozen: !t.advancing(),
            start_ms: 0,
            end_ms: t.duration,
            position_ms: t.position,
            captured_at: t.anchor,
        })
    }
}

fn header(line: &str) -> Option<(u32, u32, &str)> {
    let (head, body) = line.strip_prefix('[')?.split_once("] ")?;
    let mut fields = head.split(':');
    let pid = fields.next()?.parse::<u32>().ok()?;
    fields.next()?.parse::<u32>().ok()?;
    let date = fields.next()?;
    if pid == 0 || date.len() != 11 || date.as_bytes()[4] != b'/' { return None; }
    let stamp = fields.next()?.parse::<u64>().ok()? as u32;
    Some((pid, stamp, body.trim_end()))
}

struct Track {
    song: u64,
    play_id: Option<String>,
    title: String,
    artist: String,
    duration: i64,
    position: i64,
    anchor: Instant,
    running: bool,
    buffering: bool,
    smtc_paused: bool,
}

impl Track {
    fn parse(args: &str, at: Instant) -> Option<Self> {
        let track = field(args, "track").unwrap_or(args);
        let song = number_id(field(track, "id")?)?;
        let duration = field(track, "duration")?.trim_matches('"').parse::<i64>().ok()?;
        if song == 0 || duration <= 0 { return None; }
        let title = quoted(field(track, "name")?)?.trim().to_owned();
        if title.is_empty() { return None; }
        let mut artist = String::new();
        let mut items = field(track, "artists")?.strip_prefix('[')?;
        while let Some((item, rest)) = value(items) {
            let name = quoted(field(item, "name")?)?;
            if !artist.is_empty() { artist.push('/'); }
            artist.push_str(&name);
            items = rest.trim_start().trim_start_matches(',');
        }
        Some(Self {
            song, play_id: None, title, artist: normalized_artist(&artist), duration,
            position: 0, anchor: at, running: false, buffering: false, smtc_paused: false,
        })
    }

    // Before the first OnLoad, a late stop from the preceding track must
    // not claim the new track, even on a replay of the same song.
    fn accept(&mut self, id: &str, bind: bool) -> bool {
        if let Some(active) = &self.play_id { return active == id; }
        let Some((song, suffix)) = id.split_once('_') else { return false; };
        if !bind || song.parse::<u64>().ok() != Some(self.song) || suffix.is_empty()
            || suffix.len() > 64 || !suffix.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return false;
        }
        self.play_id = Some(id.to_owned());
        true
    }

    fn advancing(&self) -> bool {
        self.running && !self.buffering && !self.smtc_paused
    }

    fn position_at(&self, now: Instant) -> i64 {
        if !self.advancing() { return self.position; }
        let elapsed = now.saturating_duration_since(self.anchor).as_millis() as i64;
        self.position.saturating_add(elapsed).min(self.duration)
    }

    fn update(&mut self, at: Instant) {
        self.position = self.position_at(at);
        self.anchor = at;
    }
}

fn normalized_artist(s: &str) -> String {
    s.split(['/', ',', ';', '、', '，', '；'])
        .map(str::trim).filter(|v| !v.is_empty()).collect::<Vec<_>>().join("/").to_lowercase()
}

// Walk only the immediate members of a JSON object. In particular, don't
// confuse album.name, artist.name or a nested URL with the track title.
fn field<'a>(object: &'a str, key: &str) -> Option<&'a str> {
    let mut rest = object.trim_start().strip_prefix('{')?;
    while let Some((name, tail)) = value(rest) {
        let (item, tail) = value(tail.trim_start().strip_prefix(':')?)?;
        if name.trim_matches('"') == key { return Some(item); }
        rest = tail.trim_start().strip_prefix(',')?;
    }
    None
}

fn value(s: &str) -> Option<(&str, &str)> {
    let s = s.trim_start();
    let mut depth = 0;
    let mut string = false;
    let mut escape = false;
    for (i, b) in s.bytes().enumerate() {
        if string {
            if escape { escape = false; }
            else if b == b'\\' { escape = true; }
            else if b == b'"' {
                string = false;
                if depth == 0 { return Some(s.split_at(i + 1)); }
            }
        } else {
            match b {
                b'"' => string = true,
                b'{' | b'[' => depth += 1,
                b',' | b']' | b'}' if depth == 0 => return (i != 0).then(|| s.split_at(i)),
                b']' | b'}' => {
                    depth -= 1;
                    if depth == 0 { return Some(s.split_at(i + 1)); }
                }
                _ => {}
            }
        }
    }
    None
}

fn number_id(value: &str) -> Option<u64> {
    value.trim().trim_matches('"').parse().ok()
}

fn quoted(s: &str) -> Option<String> {
    let s = s.strip_prefix('"')?.strip_suffix('"')?;
    if s.len() > 2048 { return None; }
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' { out.push(c); continue; }
        out.push(match chars.next()? {
            c @ ('"' | '\\' | '/') => c,
            'r' | 'n' | 't' => ' ',
            'u' => {
                let mut code = 0;
                for _ in 0..4 { code = code * 16 + chars.next()?.to_digit(16)?; }
                char::from_u32(code)?
            }
            _ => return None,
        });
    }
    (!out.contains("://")).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRACK: &str = r#"js,"playOneTrackInPlayingList",{"track":{"id":"45","duration":120000,"artists":[{"name":"A"},{"name":"B"}],"album":{"name":"Wrong"},"name":"Song"}}"#;
    const LOAD: &str = "Audio:OnLoad:45_a1, error:0";

    fn encode(line: &str) -> Vec<u8> {
        line.bytes().map(|p| {
            let high = (p & 15) ^ 3;
            (high << 4) | (high ^ (p >> 4) ^ 8)
        }).collect()
    }

    #[test]
    fn decode_filter_old_pid_and_resume_at_last_complete_line() {
        let mut log = NetEaseLog::default();
        let now = Instant::now();
        let record = |pid, event| format!("[{pid}:1:0101/010101:5000:INFO:app(3)] {event}\n");
        let old = record(33, TRACK);
        log.consume(encode(&old), 5000, now, |pid| pid == 22);
        assert!(log.track.is_none());
        let fresh = record(22, TRACK);
        let next = record(22, LOAD);
        log.consume(encode(&format!("{fresh}{}", &next[..12])), 5000, now, |pid| pid == 22);
        assert_eq!(log.offset, (old.len() + fresh.len()) as u64);
        assert!(!log.advancing());
        log.consume(encode(&next), 5000, now, |pid| pid == 22);
        assert!(log.advancing());
        log.consume(encode(&record(33, "OnEnd:45_a1, code:0")), 5000, now, |pid| pid == 22);
        assert!(log.advancing());
        assert_eq!(log.snapshot("Song", "A / B", true, now).map(|s| s.end_ms), Some(120000));
        assert!(log.match_timeline("Other", "A / B", true, None).is_none());
        assert!(log.match_timeline("Song", "Another", true, None).is_none());
    }

    #[test]
    fn native_duration_disambiguates_recordings_before_using_lyrics_id() {
        let mut log = NetEaseLog::default();
        log.event(TRACK, Instant::now());
        for (native, expected) in [(None, Some(45)), (Some(119_000), Some(45)), (Some(137_000), None)] {
            let matched = log.match_timeline("Song", "A / B", true, native);
            assert_eq!(matched.map(|t| t.track_id), expected);
        }
    }

    #[test]
    fn pause_buffer_seek_end_and_smtc_freeze() {
        let mut log = NetEaseLog::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        log.event(TRACK, start);
        log.event(LOAD, start);
        log.event(r#"js,"native播放state",1,"45_a1""#, at(1));
        log.event(r#"js,"PlayerBuffering","45_a1",0"#, at(700));
        assert!(!log.advancing());
        log.event(r#"js,"PlayerBufferingEnd","45_a1",0"#, at(1200));
        log.event(r#"js,"pause","45_a1","45""#, at(1500));
        assert_eq!(log.snapshot("Song", "A,B", true, at(2100)).map(|s| s.position_ms), Some(1000));
        log.event(r#"js,"resume","45_a1","45""#, at(2300));
        log.event(r#"js,"loadingSeek",43"#, at(2320));
        log.event(r#"js,"setPlayingPosition",4.321"#, at(2600));
        assert_eq!(log.snapshot("Song", "A/B", false, at(2700)).map(|s| s.position_ms), Some(4421));
        assert!(!log.advancing());
        assert_eq!(log.snapshot("Song", "A/B", false, at(6200)).map(|s| s.position_ms), Some(4421));
        assert_eq!(log.snapshot("Song", "A/B", true, at(7200)).map(|s| s.position_ms), Some(4421));
        assert!(log.advancing());
        log.event(r#"js,"native播放state",2,"45_a1""#, at(7800));
        assert!(!log.advancing());
        log.event("Audio:OnEnd:45_a1, code:0", at(7900));
        assert!(log.track.is_none());
    }

    #[test]
    fn delayed_end_cannot_claim_or_stop_next_play_id() {
        let mut log = NetEaseLog::default();
        let now = Instant::now();
        log.event(TRACK, now);
        log.event(LOAD, now);
        log.event(TRACK, now);
        log.event(r#"js,"stop playId=","45_a1""#, now);
        log.event("Audio:OnLoad:45_b2, error:0", now);
        log.event(r#"js,"onPlayEnd result",{"reason":"skip","code":-1}"#, now);
        log.event(r#"js,"onPlayEnd",{"playId":"45_a1"}"#, now);
        log.event(r#"js,"stop playId=","45_a1""#, now);
        log.event(r#"js,"PlayerBuffering","45_a1",0"#, now);
        assert!(log.advancing());
        log.event(r#"js,"stop playId=","45_b2""#, now);
        assert!(log.track.is_none());
    }

    #[test]
    fn alternate_track_metadata_and_natural_completion() {
        for tag in ["nativePlay", "setPlaying"] {
            let now = Instant::now();
            let mut log = NetEaseLog::default();
            log.event(&TRACK.replace("playOneTrackInPlayingList", tag), now);
            log.event(r#"js,"native播放资源load完成，开始播放",{"songId":"45"}"#, now);
            assert!(log.advancing());
            log.event(r#"js,"setPlayingPosition",200"#, now);
            log.event(r#"js,"onPlayEnd result",{"reason":"end","code":0}"#, now);
            assert!(log.track.is_none());
        }
    }
}
