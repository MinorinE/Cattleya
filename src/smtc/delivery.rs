//! One UI wake covers all changes since the last drain. The producer never
//! holds the snapshot lock while posting to Win32 (or writing diagnostics).
use super::{Arc, MediaSnapshot, Mutex, Result, TimelineSnapshot};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum Change {
    #[default]
    None,
    Progress,
    Seek,
    Replay, // refresh expired lyrics, but never mask clock, playback or track changes
    Clock, // duration/availability or frozen state changed
    Playback,
    Track,
}

#[derive(Default)]
pub(super) struct Inbox {
    generation: u64,
    latest: Option<Arc<MediaSnapshot>>,
    reference: Option<TimelineSnapshot>,
    pending: Change,
    queued: bool,
    pub(super) initial_delivered: bool,
}

pub(super) type Shared = Arc<Mutex<Inbox>>;

impl Inbox {
    fn classify(&self, next: Option<&MediaSnapshot>, seek: bool) -> Change {
        let Some(a) = self.latest.as_deref() else {
            return if next.is_some() { Change::Track } else { Change::None };
        };
        let Some(b) = next else { return Change::Track };
        if a.track_id != b.track_id || a.app != b.app || a.title != b.title || a.artist != b.artist
            || a.album != b.album || a.cover_hash != b.cover_hash || a.thumbnail.len != b.thumbnail.len {
            return Change::Track;
        }
        if a.status != b.status || a.order != b.order || a.liked != b.liked { return Change::Playback; }
        // Match the lyric lookup's rounded duration. Millisecond jitter in
        // the player's end timestamp is not a new clock or a new lookup.
        let shape = |t: TimelineSnapshot| {
            let span = t.end_ms.saturating_sub(t.start_ms);
            (t.track_id, t.start_ms, span.saturating_add(500) / 1000, t.frozen)
        };
        if a.ncm_id != b.ncm_id || a.timeline.map(shape) != b.timeline.map(shape) { return Change::Clock; }
        let (Some(old), Some(new)) = (a.timeline, b.timeline) else { return Change::None; };
        if seek { return Change::Seek; }
        if old.position_ms == new.position_ms { return Change::None; }
        if !b.advancing() { return Change::Seek; }
        if b.order.mode == Some(super::Order::Track) && new.position_ms < old.position_ms
            && new.track_id == b.track_id && new.captured_at >= old.captured_at {
            // The fallback clock samples every four seconds. Check the elapsed
            // time across the boundary as well as both ends, even on short clips.
            let edge = (old.end_ms.saturating_sub(old.start_ms) / 3).min(5_000);
            let tail = old.end_ms.saturating_sub(old.position_ms).max(0);
            let head = new.position_ms.saturating_sub(new.start_ms);
            let elapsed = new.captured_at.duration_since(old.captured_at).as_millis();
            if tail <= edge && (0..=edge).contains(&head)
                && elapsed.abs_diff((tail + head) as u128) <= 500 {
                return Change::Replay;
            }
        }
        // Compare against the last signalled anchor, not the previous sample:
        // small per-sample drift must not mask a steadily diverging clock.
        let base = self.reference.unwrap_or(old);
        let elapsed = new.captured_at.saturating_duration_since(base.captured_at);
        let projected = base.position_ms.saturating_add(elapsed.as_millis() as i64).min(base.end_ms);
        match projected.abs_diff(new.position_ms) {
            0..=20 if new.position_ms < new.end_ms => Change::None,
            0..=120 => Change::Progress,
            _ => Change::Seek,
        }
    }

    pub(super) fn current(&self) -> (u64, Option<Arc<MediaSnapshot>>) {
        (self.generation, self.latest.clone())
    }

    pub(super) fn publish(&mut self, next: Option<MediaSnapshot>, seek: bool) -> u64 {
        let change = self.classify(next.as_ref(), seek);
        // Even a quiet sample updates the clock for render, pause and seek.
        self.latest = next.map(Arc::new);
        if change != Change::None {
            self.generation = self.generation.wrapping_add(1);
            self.reference = self.latest.as_ref().and_then(|m| m.timeline);
            self.pending = self.pending.max(change);
        }
        self.generation
    }

    pub(super) fn drain(&mut self) -> Change {
        // Release the wake reservation before calling any reentrant UI code.
        self.queued = false;
        self.initial_delivered = true;
        std::mem::take(&mut self.pending)
    }
}

pub(super) fn wake(shared: &Shared, post: impl FnOnce() -> Result<bool>) -> Result<bool> {
    {
        let mut slot = shared.lock().unwrap_or_else(|e| e.into_inner());
        // An empty initial scan completes startup too. Subsequent empty
        // scans must stay quiet and never manufacture a track change.
        if slot.queued || (slot.initial_delivered && slot.pending == Change::None) { return Ok(true); }
        slot.queued = true;
    }
    let sent = post();
    if !matches!(sent, Ok(true)) {
        // Preserve pending on a full message queue. The worker retries even
        // if there is no subsequent media event.
        shared.lock().unwrap_or_else(|e| e.into_inner()).queued = false;
    }
    sent
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn song(now: Instant, pos: i64) -> MediaSnapshot {
        MediaSnapshot {
            track_id: 8, ncm_id: None, app: "player".into(), title: "synthetic".into(), artist: String::new(),
            album: String::new(), status: "Playing", cover_hash: 0, thumbnail: Default::default(),
            order: Default::default(), liked: None,
            timeline: Some(TimelineSnapshot { track_id: 8, start_ms: 0, end_ms: 200_000,
                position_ms: pos, captured_at: now, frozen: false }),
        }
    }

    #[test]
    fn clock_samples_reanchor_quietly_without_losing_drift_pause_or_seek() {
        let now = Instant::now();
        let mut inbox = Inbox::default();
        let mut send = |ms, pos, seek| {
            let sample = song(now + Duration::from_millis(ms), pos);
            let time = sample.timeline;
            inbox.publish(Some(sample), seek);
            assert!(inbox.current().1.is_some_and(|m| m.timeline == time));
            inbox.drain()
        };
        assert_eq!(send(0, 100, false), Change::Track);
        assert_eq!(send(1, 100, false), Change::None);
        assert_eq!(send(401, 500, false), Change::None);
        assert_eq!(send(800, 915, false), Change::None);
        assert_eq!(send(1200, 1330, false), Change::Progress);
        assert_eq!(send(1300, 1430, true), Change::Seek);
        assert_eq!(send(1400, 90500, false), Change::Seek);
        let mut sample = song(now + Duration::from_millis(1500), 90600);
        sample.status = "Paused";
        inbox.publish(Some(sample.clone()), false);
        assert_eq!(inbox.drain(), Change::Playback);
        sample.timeline = None;
        inbox.publish(Some(sample.clone()), false);
        assert_eq!(inbox.drain(), Change::Clock);
        sample.title = "next".into();
        inbox.publish(Some(sample), false);
        assert_eq!(inbox.drain(), Change::Track);
        inbox.publish(None, false);
        assert_eq!(inbox.drain(), Change::Track);
    }

    #[test]
    fn repeat_requires_a_playing_wrap_and_never_overrides_a_seek_command() {
        use crate::smtc::Order;
        let now = Instant::now();
        let classify = |end, from, to, elapsed, mode, frozen, seek| {
            let sample = |at, pos| {
                let mut m = song(at, pos);
                m.order.mode = Some(mode);
                if let Some(t) = &mut m.timeline { t.end_ms = end; t.frozen = frozen; }
                m
            };
            let mut inbox = Inbox::default();
            inbox.publish(Some(sample(now, from)), false);
            inbox.drain();
            inbox.publish(Some(sample(now + Duration::from_millis(elapsed), to)), seek);
            inbox.drain()
        };
        assert_eq!(classify(200_000, 199_000, 600, 1600, Order::Track, false, false), Change::Replay);
        assert_eq!(classify(200_000, 196_500, 500, 4000, Order::Track, false, false), Change::Replay);
        assert_eq!(classify(200_000, 199_000, 600, 1600, Order::Track, false, true), Change::Seek);
        assert_eq!(classify(200_000, 199_000, 600, 50, Order::Track, false, false), Change::Seek);
        assert_eq!(classify(200_000, 199_000, 600, 1600, Order::List, false, false), Change::Seek);
        assert_eq!(classify(200_000, 199_000, 600, 1600, Order::Track, true, false), Change::Seek);
        assert_eq!(classify(900, 800, 100, 200, Order::Track, false, false), Change::Replay);
        assert_eq!(classify(900, 100, 200, 100, Order::Track, false, false), Change::None);
    }

    #[test]
    fn queued_repeat_survives_progress_but_yields_to_playback_and_track_changes() {
        let now = Instant::now();
        let sample = |ms, pos| {
            let mut m = song(now + Duration::from_millis(ms), pos);
            m.order.mode = Some(crate::smtc::Order::Track);
            m
        };
        let mut inbox = Inbox::default();
        for change in [Change::Track, Change::Playback, Change::Clock, Change::Replay] {
            inbox.publish(Some(sample(0, 199_900)), false);
            inbox.drain();
            inbox.publish(Some(sample(200, 100)), false);
            let mut next = sample(300, 250);
            if change == Change::Track { next.title.push('2'); }
            if change == Change::Playback { next.status = "Paused"; }
            if change == Change::Clock { next.ncm_id = Some(42); }
            inbox.publish(Some(next), false);
            assert_eq!(inbox.drain(), change);
        }
    }

    #[test]
    fn initial_empty_scan_wakes_once_without_changing_the_track() -> Result<()> {
        let shared = Shared::default();
        assert!(wake(&shared, || Ok(true))?);
        assert!(wake(&shared, || panic!("already queued"))?);
        {
            let mut inbox = shared.lock().unwrap();
            assert!(inbox.queued && !inbox.initial_delivered);
            assert_eq!(inbox.drain(), Change::None);
            assert!(inbox.initial_delivered);
            assert_eq!(inbox.generation, 0);
        }
        assert!(wake(&shared, || panic!("idle scan posted again"))?);
        Ok(())
    }

    #[test]
    fn merged_wake_can_drain_reentrantly_and_post_again_after_a_failure() -> Result<()> {
        let shared = Shared::default();
        let now = Instant::now();
        let publish = |pos| shared.lock().unwrap_or_else(|e| e.into_inner()).publish(Some(song(now, pos)), false);
        let take = || shared.lock().unwrap_or_else(|e| e.into_inner()).drain();
        publish(1);
        assert!(wake(&shared, || {
            assert!(shared.try_lock().is_ok());
            publish(501);
            assert!(wake(&shared, || panic!("duplicate post"))?);
            assert_eq!(take(), Change::Track);
            publish(2001); // during the previous UI callback
            wake(&shared, || Ok(true))
        })?);
        assert_eq!(take(), Change::Seek);
        assert_eq!(take(), Change::None);
        publish(2050);
        assert!(wake(&shared, || Err(windows::Win32::Foundation::E_FAIL.into())).is_err());
        assert!(wake(&shared, || Ok(true))?);
        assert_eq!(take(), Change::Progress);
        assert!(wake(&shared, || panic!("empty inbox posted"))?);
        Ok(())
    }
}
