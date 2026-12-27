//! The UI keeps only a bounded set of short-lived matches. Neither an IMAP
//! sequence number nor a Windows toast ID is a globally unique message key.
use super::{Account, Incoming, Row, Snapshot};
use crate::notifications::Target;
use std::{collections::HashMap, rc::Rc, time::{Duration, Instant, SystemTime}};
use windows::Win32::{Foundation::FILETIME, Storage::FileSystem::FileTimeToLocalFileTime};

const TTL: Duration = Duration::from_secs(300);
const MERGE: Duration = Duration::from_secs(60);
const MAX_ROWS: usize = 30;

struct Origin {
    account: Option<u64>,
    identity: String,
    target: Option<Target>,
    received: SystemTime,
    until: Instant,
}

impl Origin {
    fn remaining(&self, wall: SystemTime, now: Instant) -> Duration {
        wall.duration_since(self.received).map_or(Duration::ZERO, |age|
            TTL.saturating_sub(age).min(self.until.saturating_duration_since(now)))
    }
}

#[derive(Default)]
pub(super) struct History {
    pub(super) view: Rc<Snapshot>,
    origins: HashMap<u64, Origin>,
    copied_until: Option<Instant>,
}

fn local_time(wall: SystemTime) -> String {
    let ticks = (wall.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos() / 100)
        .saturating_add(116_444_736_000_000_000) as u64;
    let utc = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let mut local = FILETIME::default();
    if unsafe { FileTimeToLocalFileTime(&utc, &mut local) }.is_err() { return String::new(); }
    let minutes = ((u64::from(local.dwHighDateTime) << 32) | u64::from(local.dwLowDateTime)) / 600_000_000;
    format!("{:02}:{:02}", (minutes / 60) % 24, minutes % 60)
}

impl History {
    pub(super) fn change(&mut self) -> &mut Snapshot {
        let view = Rc::make_mut(&mut self.view);
        view.revision = crate::next_row_id();
        view
    }

    pub(super) fn add(&mut self, incoming: Incoming, account: Option<&Account>, target: Option<Target>,
        wall: SystemTime, now: Instant) -> Option<u64> {
        let age = wall.duration_since(incoming.received).ok()?;
        if age >= TTL || incoming.code.is_empty() || incoming.service.contains(&incoming.code) { return None; }
        self.prune(wall, now);
        let account_id = account.map(|a| a.id);
        let direct = target.is_none();
        let mut upgrade = None;
        for row in &self.view.rows {
            let old = self.origins.get(&row.id)?;
            if old.account == account_id && old.identity == incoming.identity { return None; }
            if incoming.code != row.code { continue; }
            if old.account.zip(account_id).is_some_and(|(a, b)| a != b) { continue; }
            let gap = incoming.received.duration_since(old.received).unwrap_or_else(|e| e.duration());
            if gap > MERGE { continue; }
            let same_service = row.service.eq_ignore_ascii_case(&incoming.service);
            if direct == old.target.is_none() {
                // A resend may get a new UID. Don't merge unidentified recipients
                // or extend the first message's five-minute expiry.
                if same_service && account_id.is_some() && old.account == account_id { return None; }
                continue;
            }
            let client_label = old.target.as_ref().or(target.as_ref()).and_then(super::client)
                .is_some_and(|(app, _)| app == incoming.service || app == row.service);
            if !same_service && !(client_label && account_id.is_some() && old.account == account_id) { continue; }
            if !direct { return None; }
            upgrade = Some(row.id);
            break;
        }
        // Upgrade an earlier, abbreviated toast in place. Its deadline can only
        // move earlier, and its arrival must not produce a second badge.
        let id = upgrade.unwrap_or_else(crate::next_row_id);
        let mut origin = Origin { account: account_id, identity: incoming.identity, target,
            received: incoming.received, until: now + (TTL - age) };
        if let Some(old) = self.origins.get(&id) {
            origin.received = origin.received.min(old.received);
            origin.until = origin.until.min(old.until);
        }
        let row = Row { id, service: incoming.service, code: incoming.code,
            account: account.map_or_else(|| "Windows 通知".to_owned(), |a| a.address.clone()),
            time: local_time(origin.received), can_open: account.and_then(Account::inbox_url).is_some() || origin.target.is_some() };
        let index = self.view.rows.iter().filter(|r| r.id != id)
            .take_while(|r| self.origins.get(&r.id).is_some_and(|o| o.received > origin.received)).count();
        if index >= MAX_ROWS { return None; }
        self.origins.insert(id, origin);
        let view = self.change();
        view.rows.retain(|r| r.id != id);
        view.rows.insert(index, row);
        if view.rows.len() > MAX_ROWS {
            if let Some(last) = view.rows.pop() {
                if view.copied == Some(last.id) { view.copied = None; }
                self.origins.remove(&last.id);
            }
        }
        (upgrade.is_none() && index == 0).then_some(id)
    }

    pub(super) fn prune(&mut self, wall: SystemTime, now: Instant) -> bool {
        self.origins.retain(|_, o| !o.remaining(wall, now).is_zero());
        let clear = self.copied_until.is_some_and(|end| end <= now)
            || self.view.copied.is_some_and(|id| !self.origins.contains_key(&id));
        if !clear && self.origins.len() == self.view.rows.len() { return false; }
        if clear { self.copied_until = None; }
        let view = Rc::make_mut(&mut self.view);
        if clear { view.copied = None; }
        view.rows.retain(|r| self.origins.contains_key(&r.id));
        view.revision = crate::next_row_id();
        true
    }

    pub(super) fn copied(&mut self, id: u64, success: bool) {
        let copied = (success && self.origins.contains_key(&id)).then_some(id);
        self.copied_until = copied.map(|_| Instant::now() + Duration::from_millis(1100));
        let view = self.change();
        view.copied = copied;
        if !success { view.status = "剪贴板正忙，请重试"; }
    }

    pub(super) fn next_expiry(&self) -> Option<Duration> {
        let now = Instant::now();
        let wall = SystemTime::now();
        self.origins.values().map(|o| o.remaining(wall, now))
            .chain(self.copied_until.map(|t| t.saturating_duration_since(now))).min()
    }

    pub(super) fn destination(&self, id: u64) -> Option<(Option<u64>, Option<Target>)> {
        let o = self.origins.get(&id)?;
        (!o.remaining(SystemTime::now(), Instant::now()).is_zero()).then(|| (o.account, o.target.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn message(id: usize, at: SystemTime) -> Incoming {
        Incoming { identity: id.to_string(), service: "example.org".into(), code: "035812".into(), received: at }
    }
    #[test]
    fn exact_deadline_and_replayed_old_mail_cannot_extend_retention() {
        let (wall, now) = (SystemTime::now(), Instant::now());
        let mut h = History::default();
        let a = Account { id: 95, ..Default::default() };
        let received = wall - Duration::from_secs(299);
        let id = h.add(message(1, received), Some(&a), None, wall, now).unwrap();
        assert!(h.add(message(1, received), Some(&a), None, wall, now).is_none());
        assert!(!h.prune(wall, now + Duration::from_millis(999)));
        assert!(h.prune(wall, now + Duration::from_secs(1)));
        assert!(h.destination(id).is_none());
        assert!(h.add(message(1, received), Some(&a), None, wall + Duration::from_secs(1), now).is_none());
        assert!(h.view.rows.is_empty());
    }
    #[test]
    fn same_account_resends_merge_for_sixty_seconds_without_hiding_other_services() {
        let (wall, now) = (SystemTime::now(), Instant::now());
        let mut history = History::default();
        let account = Account { id: 1, ..Default::default() };
        let received = wall - Duration::from_secs(61);
        let first = history.add(message(1, received), Some(&account), None, wall, now);
        assert!(first.is_some());
        let resend = message(2, received + MERGE);
        assert!(history.add(resend, Some(&account), None, wall, now).is_none());
        assert_eq!(history.view.rows.len(), 1);
        assert_eq!(history.view.rows.first().map(|r| r.id), first);
        let mut other = message(3, received + MERGE);
        other.service = "another.example".into();
        assert!(history.add(other, Some(&account), None, wall, now).is_some());
        assert!(history.add(message(4, wall), Some(&account), None, wall, now).is_some());
        assert_eq!(history.view.rows.len(), 3);
        assert!(history.prune(received + TTL, now));
        assert_eq!(history.view.rows.len(), 2);
        assert!(history.view.rows.iter().all(|r| Some(r.id) != first));
    }

    #[test]
    fn double_delivery_keeps_one_row_per_account_and_a_stable_click_target() {
        let (wall, now) = (SystemTime::now(), Instant::now());
        let (mut h, a, b) = (History::default(), Account { id: 1, ..Default::default() }, Account { id: 2, ..Default::default() });
        let toast = || Some(Target::App("Outlook".into()));
        let id = h.add(message(1, wall), Some(&a), toast(), wall, now).unwrap();
        assert!(h.add(message(2, wall), Some(&a), None, wall, now).is_none());
        assert_eq!(h.view.rows[0].id, id);
        assert!(h.add(message(3, wall), Some(&a), toast(), wall, now).is_none());
        assert!(h.add(message(2, wall), Some(&b), None, wall, now).is_some());
        assert_eq!(h.view.rows.len(), 2);
        assert!(h.prune(wall + TTL, now));
        assert!(h.next_expiry().is_none());
    }
}
