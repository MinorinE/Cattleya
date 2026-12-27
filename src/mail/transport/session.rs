use std::collections::{HashSet, VecDeque};
use std::io::{self, Read, Write};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use imap::error::ParseError;
use imap::extensions::idle::{SetReadTimeout, WaitOutcome};
use imap::{Client, Error, Session};

use super::super::{Account, Checked, Incoming, Provider};
use super::auth::{ValidatedInputs, XOAuth2};
use super::mime;

pub(super) const MAX_AGE: Duration = Duration::from_secs(5 * 60);
pub(super) const MAX_FUTURE_SKEW: Duration = Duration::from_secs(30);
const MAX_SCAN_MESSAGES: u32 = 16;
const IDLE_KEEPALIVE: Duration = Duration::from_secs(5 * 60);
const POLL_INTERVAL: Duration = Duration::from_secs(30);
const SLEEP_SLICE: Duration = Duration::from_millis(250);
const RAPID_IDLE_THRESHOLD: Duration = Duration::from_secs(1);
const MAX_RAPID_EMPTY_IDLES: u8 = 4;
const MAX_SEEN_IDS: usize = 256;

const HEADER_FIELDS_QUERY: &str = "(UID BODY.PEEK[HEADER.FIELDS (FROM SENDER SUBJECT CONTENT-TYPE CONTENT-TRANSFER-ENCODING CONTENT-DISPOSITION)])";
const BODY_TEXT_QUERY: &str = "(UID BODY.PEEK[TEXT]<0.49152>)";

#[derive(Clone, Copy)]
pub(super) struct Config {
    pub(super) idle_keepalive: Duration,
    pub(super) poll_interval: Duration,
    pub(super) sleep_slice: Duration,
    pub(super) rapid_idle_threshold: Duration,
}

impl Config {
    pub(super) const fn production() -> Self {
        Self {
            idle_keepalive: IDLE_KEEPALIVE,
            poll_interval: POLL_INTERVAL,
            sleep_slice: SLEEP_SLICE,
            rapid_idle_threshold: RAPID_IDLE_THRESHOLD,
        }
    }
}

struct SeenSet {
    set: HashSet<(u32, u32)>,
    order: VecDeque<(u32, u32)>,
    cap: usize,
}

impl SeenSet {
    fn new(cap: usize) -> Self {
        Self {
            set: HashSet::new(),
            order: VecDeque::new(),
            cap,
        }
    }

    fn contains(&self, key: (u32, u32)) -> bool {
        self.set.contains(&key)
    }

    fn insert(&mut self, key: (u32, u32)) {
        if self.set.insert(key) {
            self.order.push_back(key);
            while self.order.len() > self.cap {
                if let Some(evicted) = self.order.pop_front() {
                    self.set.remove(&evicted);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run<T: Read + Write + SetReadTimeout>(
    stream: T,
    account: &Account,
    inputs: &ValidatedInputs<'_>,
    live: bool,
    current: &dyn Fn() -> bool,
    deliver: &mut dyn FnMut(Vec<Incoming>),
    detect: &dyn Fn(&str, &str) -> Option<String>,
    now: &dyn Fn() -> SystemTime,
    config: Config,
) -> Checked<()> {
    if !current() {
        return Ok(());
    }

    let mut client = Client::new(stream);
    let greeting = client.read_greeting().map_err(|err| {
        if !current() {
            ""
        } else {
            map_imap_error(err)
        }
    });
    let greeting = match greeting {
        Ok(g) => g,
        Err("") => return Ok(()),
        Err(msg) => return Err(msg),
    };
    validate_greeting(&greeting)?;

    if !current() {
        return Ok(());
    }

    let mut session = match inputs.provider {
        Provider::Outlook => {
            let auth = XOAuth2::new(inputs.address, inputs.secret);
            match client.authenticate("XOAUTH2", &auth) {
                Ok(s) => s,
                Err((err, _)) => {
                    if !current() {
                        return Ok(());
                    }
                    return Err(match err {
                        Error::No(_) | Error::Bad(_) => "Outlook 授权已失效，请重新授权",
                        Error::Parse(ParseError::Authentication(..)) => "Outlook 授权验证失败",
                        other => map_imap_error(other),
                    });
                }
            }
        }
        Provider::Qq | Provider::Gmail | Provider::Custom => {
            match client.login(inputs.address, inputs.secret) {
                Ok(s) => s,
                Err((err, _)) => {
                    if !current() {
                        return Ok(());
                    }
                    return Err(match err {
                        Error::No(_) | Error::Bad(_) => "邮箱登录失败，请检查账号或授权码",
                        Error::Validate(_) => "邮箱账号或凭据格式无效",
                        other => map_imap_error(other),
                    });
                }
            }
        }
    };

    if !current() {
        let _ = session.logout();
        return Ok(());
    }

    // Always open INBOX read-only with EXAMINE, never SELECT.
    let mailbox = match session.examine("INBOX") {
        Ok(mb) => mb,
        Err(err) => {
            if !current() {
                return Ok(());
            }
            return Err(map_imap_error(err));
        }
    };
    let Some(mut uid_validity) = mailbox.uid_validity else {
        let _ = session.logout();
        return Err("邮箱服务器未提供有效消息标识");
    };

    let mut seen = SeenSet::new(MAX_SEEN_IDS);

    if !live {
        let res = scan_recent_once(
            &mut session,
            account.id,
            uid_validity,
            mailbox.exists,
            current,
            deliver,
            detect,
            now,
            &mut seen,
        );
        let _ = session.logout();
        return res;
    }

    // Live mode: establish baseline without emitting historical emails, then signal ready.
    let mut last_uid = match establish_baseline(&mut session, mailbox.exists, mailbox.uid_next) {
        Ok(uid) => uid,
        Err(err) => {
            if !current() {
                return Ok(());
            }
            let _ = session.logout();
            return Err(map_imap_error(err));
        }
    };

    if !current() {
        let _ = session.logout();
        return Ok(());
    }

    deliver(Vec::new());

    let mut supports_idle = match session.capabilities() {
        Ok(caps) => caps.has_str("IDLE"),
        Err(Error::No(_) | Error::Bad(_) | Error::Parse(_)) => false,
        Err(err) => {
            if !current() {
                return Ok(());
            }
            let _ = session.logout();
            return Err(map_imap_error(err));
        }
    };

    let mut rapid_empty_idles: u8 = 0;

    while current() {
        if supports_idle {
            let idle_start = Instant::now();
            let result = session.idle().and_then(|handle| handle.wait_with_timeout(config.idle_keepalive));
            match result {
                    Ok(WaitOutcome::MailboxChanged) => {
                        if !current() {
                            break;
                        }
                        let found = match fetch_new_uids(
                            &mut session,
                            account.id,
                            &mut uid_validity,
                            &mut last_uid,
                            current,
                            deliver,
                            detect,
                            now,
                            &mut seen,
                        ) {
                            Ok(count) => count,
                            Err(msg) => {
                                if !current() {
                                    break;
                                }
                                let _ = session.logout();
                                return Err(msg);
                            }
                        };
                        if found == 0 && idle_start.elapsed() < config.rapid_idle_threshold {
                            rapid_empty_idles = rapid_empty_idles.saturating_add(1);
                            if rapid_empty_idles >= MAX_RAPID_EMPTY_IDLES {
                                supports_idle = false;
                            }
                        } else {
                            rapid_empty_idles = 0;
                        }
                    }
                    Ok(WaitOutcome::TimedOut) => {
                        rapid_empty_idles = 0;
                        if !current() {
                            break;
                        }
                        if let Err(err) = session.noop() {
                            if !current() {
                                break;
                            }
                            let _ = session.logout();
                            return Err(map_imap_error(err));
                        }
                        if let Err(msg) = fetch_new_uids(
                            &mut session,
                            account.id,
                            &mut uid_validity,
                            &mut last_uid,
                            current,
                            deliver,
                            detect,
                            now,
                            &mut seen,
                        ) {
                            if !current() {
                                break;
                            }
                            let _ = session.logout();
                            return Err(msg);
                        }
                    }
                    Err(Error::No(_) | Error::Bad(_)) => {
                        supports_idle = false;
                    }
                    Err(err) => {
                        if !current() {
                            break;
                        }
                        let _ = session.logout();
                        return Err(map_imap_error(err));
                    }
            }
        } else {
            if !sleep_cancellable(config.poll_interval, config.sleep_slice, current) {
                break;
            }
            if let Err(err) = session.noop() {
                if !current() {
                    break;
                }
                let _ = session.logout();
                return Err(map_imap_error(err));
            }
            if let Err(msg) = fetch_new_uids(
                &mut session,
                account.id,
                &mut uid_validity,
                &mut last_uid,
                current,
                deliver,
                detect,
                now,
                &mut seen,
            ) {
                if !current() {
                    break;
                }
                let _ = session.logout();
                return Err(msg);
            }
        }
    }

    let _ = session.logout();
    Ok(())
}

fn validate_greeting(greeting: &[u8]) -> Checked<()> {
    if greeting.len() >= 4 && greeting[..4].eq_ignore_ascii_case(b"* OK") {
        return Ok(());
    }
    if greeting.len() >= 5 && greeting[..5].eq_ignore_ascii_case(b"* BYE") {
        return Err("邮箱服务器拒绝连接");
    }
    Err("邮箱服务器响应异常")
}

fn establish_baseline<T: Read + Write>(
    session: &mut Session<T>,
    exists: u32,
    uid_next: Option<u32>,
) -> imap::Result<u32> {
    if exists == 0 {
        return Ok(uid_next.and_then(|n| n.checked_sub(1)).unwrap_or(0));
    }
    let fetches = session.fetch(exists.to_string(), "UID")?;
    let max_uid = fetches.iter().filter_map(|f| f.uid).max();
    Ok(max_uid.unwrap_or_else(|| uid_next.and_then(|n| n.checked_sub(1)).unwrap_or(0)))
}

#[allow(clippy::too_many_arguments)]
fn scan_recent_once<T: Read + Write>(
    session: &mut Session<T>,
    account_id: u64,
    uid_validity: u32,
    exists: u32,
    current: &dyn Fn() -> bool,
    deliver: &mut dyn FnMut(Vec<Incoming>),
    detect: &dyn Fn(&str, &str) -> Option<String>,
    now: &dyn Fn() -> SystemTime,
    seen: &mut SeenSet,
) -> Checked<()> {
    if exists == 0 {
        return Ok(());
    }
    let start = exists.saturating_sub(MAX_SCAN_MESSAGES - 1).max(1);
    let range = format!("{start}:{exists}");
    let fetches = match session.fetch(&range, "(UID INTERNALDATE)") {
        Ok(list) => list,
        Err(err) => {
            if !current() {
                return Ok(());
            }
            return Err(map_imap_error(err));
        }
    };

    let current_time = now();
    let mut candidates: Vec<(u32, SystemTime)> = fetches
        .iter()
        .filter_map(|f| {
            let uid = f.uid?;
            let secs = f.internal_date().map(|dt| dt.timestamp())?;
            let received = validate_received(secs, current_time)?;
            Some((uid, received))
        })
        .collect();
    candidates.sort_by_key(|(uid, _)| *uid);

    let mut batch = Vec::new();
    for (uid, received) in candidates {
        if !current() {
            return Ok(());
        }
        let key = (uid_validity, uid);
        if seen.contains(key) {
            continue;
        }
        match process_uid(session, account_id, uid_validity, uid, received, current, detect) {
            Ok(Some(item)) => {
                seen.insert(key);
                batch.push(item);
            }
            Ok(None) => {
                seen.insert(key);
            }
            Err(msg) => {
                if !current() {
                    return Ok(());
                }
                return Err(msg);
            }
        }
    }

    if !batch.is_empty() && current() {
        deliver(batch);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn fetch_new_uids<T: Read + Write>(
    session: &mut Session<T>,
    account_id: u64,
    uid_validity: &mut u32,
    last_uid: &mut u32,
    current: &dyn Fn() -> bool,
    deliver: &mut dyn FnMut(Vec<Incoming>),
    detect: &dyn Fn(&str, &str) -> Option<String>,
    now: &dyn Fn() -> SystemTime,
    seen: &mut SeenSet,
) -> Checked<usize> {
    while session.unsolicited_responses.try_recv().is_ok() {}

    let next_uid = last_uid.checked_add(1).ok_or("邮箱消息编号溢出")?;
    let query = format!("UID {next_uid}:*");

    let mut candidates: Vec<(u32, SystemTime)> = Vec::new();
    let mut new_uid_count = 0usize;

    match session.uid_search(&query) {
        Ok(ids) => {
            // Filter strictly > last_uid: per RFC 3501, `UID next:*` returns last_uid when empty.
            let mut new_uids: Vec<u32> = ids.into_iter().filter(|&uid| uid > *last_uid).collect();
            new_uids.sort_unstable();
            if new_uids.is_empty() {
                return Ok(0);
            }
            new_uid_count = new_uids.len();
            if let Some(&max_uid) = new_uids.last() {
                *last_uid = max_uid;
            }
            let keep_from = new_uids.len().saturating_sub(MAX_SCAN_MESSAGES as usize);
            let uid_set = new_uids[keep_from..]
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let fetches = match session.uid_fetch(&uid_set, "(UID INTERNALDATE)") {
                Ok(list) => list,
                Err(err) => {
                    if !current() {
                        return Ok(0);
                    }
                    return Err(map_imap_error(err));
                }
            };
            let current_time = now();
            for f in fetches.iter() {
                let Some(uid) = f.uid else { continue };
                if let Some(secs) = f.internal_date().map(|dt| dt.timestamp()) {
                    if let Some(received) = validate_received(secs, current_time) {
                        candidates.push((uid, received));
                    }
                }
            }
        }
        Err(Error::No(_) | Error::Bad(_)) => {
            // Fallback when server rejects UID SEARCH: re-EXAMINE INBOX read-only.
            let mailbox = match session.examine("INBOX") {
                Ok(mb) => mb,
                Err(err) => {
                    if !current() {
                        return Ok(0);
                    }
                    return Err(map_imap_error(err));
                }
            };
            let Some(fresh_validity) = mailbox.uid_validity else {
                return Err("邮箱服务器未提供有效消息标识");
            };
            if fresh_validity != *uid_validity {
                *uid_validity = fresh_validity;
                *last_uid = establish_baseline(session, mailbox.exists, mailbox.uid_next)
                    .map_err(map_imap_error)?;
                return Ok(0);
            }
            if mailbox.exists == 0 {
                return Ok(0);
            }
            let start = mailbox.exists.saturating_sub(MAX_SCAN_MESSAGES - 1).max(1);
            let range = format!("{start}:{}", mailbox.exists);
            let fetches = match session.fetch(&range, "(UID INTERNALDATE)") {
                Ok(list) => list,
                Err(err) => {
                    if !current() {
                        return Ok(0);
                    }
                    return Err(map_imap_error(err));
                }
            };
            let current_time = now();
            let mut max_seen_uid = *last_uid;
            for f in fetches.iter() {
                let Some(uid) = f.uid else { continue };
                if uid <= *last_uid {
                    continue;
                }
                new_uid_count = new_uid_count.saturating_add(1);
                if uid > max_seen_uid {
                    max_seen_uid = uid;
                }
                if let Some(secs) = f.internal_date().map(|dt| dt.timestamp()) {
                    if let Some(received) = validate_received(secs, current_time) {
                        candidates.push((uid, received));
                    }
                }
            }
            *last_uid = max_seen_uid;
        }
        Err(err) => {
            if !current() {
                return Ok(0);
            }
            return Err(map_imap_error(err));
        }
    }

    candidates.sort_by_key(|(uid, _)| *uid);
    let mut batch = Vec::new();
    for (uid, received) in candidates {
        if !current() {
            return Ok(new_uid_count);
        }
        let key = (*uid_validity, uid);
        if seen.contains(key) {
            continue;
        }
        match process_uid(session, account_id, *uid_validity, uid, received, current, detect) {
            Ok(Some(item)) => {
                seen.insert(key);
                batch.push(item);
            }
            Ok(None) => {
                seen.insert(key);
            }
            Err(msg) => {
                if !current() {
                    return Ok(new_uid_count);
                }
                return Err(msg);
            }
        }
    }

    if !batch.is_empty() && current() {
        deliver(batch);
    }
    Ok(new_uid_count)
}

fn process_uid<T: Read + Write>(
    session: &mut Session<T>,
    account_id: u64,
    uid_validity: u32,
    uid: u32,
    received: SystemTime,
    current: &dyn Fn() -> bool,
    detect: &dyn Fn(&str, &str) -> Option<String>,
) -> Checked<Option<Incoming>> {
    if !current() {
        return Ok(None);
    }

    let uid_str = uid.to_string();
    let header_fetches = match session.uid_fetch(&uid_str, HEADER_FIELDS_QUERY) {
        Ok(list) => list,
        Err(Error::No(_) | Error::Bad(_)) => return Ok(None),
        Err(err) => return Err(map_imap_error(err)),
    };
    let Some(header_bytes) = header_fetches
        .iter()
        .find(|f| f.uid.is_none() || f.uid == Some(uid))
        .and_then(|f| f.header())
    else {
        return Ok(None);
    };

    let body_bytes: Vec<u8> = if mime::should_fetch_body(header_bytes) {
        if !current() {
            return Ok(None);
        }
        match session.uid_fetch(&uid_str, BODY_TEXT_QUERY) {
            Ok(list) => list
                .iter()
                .find(|f| f.uid.is_none() || f.uid == Some(uid))
                .and_then(|f| f.text())
                .map(|b| b[..b.len().min(mime::BODY_BUDGET)].to_vec())
                .unwrap_or_default(),
            Err(Error::No(_) | Error::Bad(_)) => Vec::new(),
            Err(err) => return Err(map_imap_error(err)),
        }
    } else {
        Vec::new()
    };

    let decoded = mime::decode_message(header_bytes, &body_bytes);
    let Some(code) = mime::detect_code(&decoded, detect) else {
        return Ok(None);
    };
    let service = mime::extract_service(header_bytes, &code);
    let identity = format!("{account_id}:{uid_validity}:{uid}");
    Ok(Some(Incoming {
        identity,
        service,
        code,
        received,
    }))
}

pub(super) fn validate_received(internal_date_secs: i64, now: SystemTime) -> Option<SystemTime> {
    let secs = u64::try_from(internal_date_secs).ok()?;
    let msg_time = UNIX_EPOCH.checked_add(Duration::from_secs(secs))?;

    if msg_time > now {
        let skew = msg_time.duration_since(now).ok()?;
        if skew > MAX_FUTURE_SKEW {
            return None;
        }
        return Some(now);
    }

    let age = now.duration_since(msg_time).ok()?;
    if age > MAX_AGE {
        return None;
    }
    Some(msg_time)
}

fn sleep_cancellable(total: Duration, slice: Duration, current: &dyn Fn() -> bool) -> bool {
    let step = if slice.is_zero() {
        Duration::from_millis(50)
    } else {
        slice
    };
    let deadline = Instant::now() + total;
    loop {
        if !current() {
            return false;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return true;
        }
        std::thread::sleep(remaining.min(step));
    }
}

fn map_imap_error(err: Error) -> &'static str {
    match err {
        Error::Io(io_err) => match io_err.kind() {
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => "邮箱连接超时",
            io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::UnexpectedEof => "邮箱连接已断开",
            _ => "邮箱网络通信失败",
        },
        Error::ConnectionLost => "邮箱连接已断开",
        Error::Parse(_) => "邮箱服务器响应解析失败",
        Error::Validate(_) => "邮箱请求参数无效",
        Error::No(_) | Error::Bad(_) => "邮箱服务器拒绝请求",
        _ => "邮箱通信异常",
    }
}
