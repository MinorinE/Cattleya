//! Read only the selected client's login, borrowing fields until WinHTTP has the headers.
use super::*;
use std::io::Read;
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};

const NO_CODEX: &str = "未检测到 Codex 登录";
const NO_CLAUDE: &str = "未检测到 Claude 登录";
const NO_DATA: &str = "无额度窗口";

#[link(name = "kernel32")]
extern "system" {
    fn GetEnvironmentVariableW(name: *const u16, data: *mut u16, len: u32) -> u32;
    fn SystemTimeToFileTime(time: *const SYSTEMTIME, file: *mut FILETIME) -> i32;
}

fn claude_env(buf: &mut [u16]) -> usize {
    let name = windows::core::w!("CLAUDE_CODE_OAUTH_TOKEN");
    unsafe { GetEnvironmentVariableW(name.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) as usize }
}

fn login_path(i: usize) -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE").filter(|p| !p.is_empty())?;
    Some(PathBuf::from(home).join(if i == CODEX { r".codex\auth.json" } else { r".claude\.credentials.json" }))
}

// Settings checks presence only. The file and environment contents are read on demand.
pub(crate) fn local_status(i: usize) -> &'static str {
    match i {
        AGY => if probe::running() { "运行中" } else { "未运行" },
        CLAUDE if claude_env(&mut []) > 1 => "已检测到环境变量",
        _ if login_path(i).is_some_and(|p| p.is_file()) => "已检测到登录文件",
        CODEX => NO_CODEX,
        _ => NO_CLAUDE,
    }
}

fn credentials(i: usize, data: &[u8]) -> Checked<(&str, Option<&str>)> {
    let missing = if i == CODEX { NO_CODEX } else { NO_CLAUDE };
    let json = std::str::from_utf8(data).ok().and_then(Json::parse).ok_or(missing)?;
    let field = |path: &str| match json.get(path) {
        Some(Json::Value(s)) if !s.is_empty() && s.bytes().all(|c| c.is_ascii_graphic() && c != b'\\') => Some(*s),
        _ => None,
    };
    if i == CODEX {
        Ok((field("tokens.access_token").ok_or(missing)?, Some(field("tokens.account_id").ok_or(missing)?)))
    } else {
        Ok((field("claudeAiOauth.accessToken").or_else(|| field("accessToken")).ok_or(missing)?, None))
    }
}

pub(super) fn authenticate(i: usize, req: &http::Http) -> Checked<()> {
    const AUTH: &str = "Authorization: Bearer ";
    if i == CLAUDE {
        let size = claude_env(&mut []);
        if size > 1 {
            let mut token = Sensitive(vec![0; size]);
            let n = claude_env(&mut token.0);
            if n == 0 || n >= size { return Err(NO_CLAUDE); }
            return req.header(AUTH, token.0[..n].iter().copied());
        }
    }
    let missing = if i == CODEX { NO_CODEX } else { NO_CLAUDE };
    let file = fs::File::open(login_path(i).ok_or(missing)?).map_err(|_| missing)?;
    const MAX: usize = 256 * 1024;
    let mut bytes = Sensitive(Vec::with_capacity(MAX + 1));
    file.take((MAX + 1) as u64).read_to_end(&mut bytes.0).map_err(|_| missing)?;
    if bytes.0.len() > MAX { return Err(missing); }
    let (token, account) = credentials(i, &bytes.0)?;
    if let Some(id) = account {
        req.header("ChatGPT-Account-Id: ", id.bytes().map(u16::from))?;
    }
    req.header(AUTH, token.bytes().map(u16::from))
}

pub(super) fn unix_time(time: &SYSTEMTIME) -> Option<u64> {
    let mut file = FILETIME::default();
    if unsafe { SystemTimeToFileTime(time, &mut file) } == 0 { return None; }
    (((file.dwHighDateTime as u64) << 32 | file.dwLowDateTime as u64) / 10_000_000).checked_sub(11644473600)
}

fn reset_time(s: &str) -> Option<u64> {
    if let Ok(seconds) = s.parse() { return Some(seconds); }
    let (date, clock) = s.split_once('T')?;
    let (clock, offset) = if let Some(utc) = clock.strip_suffix('Z') {
        (utc, 0)
    } else {
        let (clock, zone) = clock.split_at(clock.find(['+', '-'])?);
        let (h, m) = zone[1..].split_once(':')?;
        let (h, m) = (h.parse::<u32>().ok()?, m.parse::<u32>().ok()?);
        if h > 23 || m > 59 { return None; }
        (clock, i64::from(h * 3600 + m * 60) * if zone.starts_with('-') { -1 } else { 1 })
    };
    let mut parts = date.split('-').chain(clock.split('.').next()?.split(':'));
    let mut next = || parts.next()?.parse::<u16>().ok();
    let time = SYSTEMTIME { wYear: next()?, wMonth: next()?, wDay: next()?, wHour: next()?,
        wMinute: next()?, wSecond: next()?, ..Default::default() };
    unix_time(&time)?.checked_add_signed(-offset)
}

fn subscription(windows: Vec<Window>) -> Checked<QuotaRow> {
    if windows.is_empty() { return Err(NO_DATA); }
    Ok(QuotaRow { windows, ..Default::default() })
}

pub(super) fn usage(i: usize, body: &str, now: u64) -> Checked<QuotaRow> {
    let json = Json::parse(body).ok_or(BAD_RESPONSE)?;
    let (data, keys, used, reset) = if i == CODEX {
        (json.get("rate_limit").ok_or(BAD_RESPONSE)?, ["primary_window", "secondary_window"], "used_percent", "reset_at")
    } else {
        (&json, ["five_hour", "seven_day"], "utilization", "resets_at")
    };
    let mut windows = Vec::new();
    for (key, label) in keys.into_iter().zip(["5h", "周"]) {
        let Some(w) = data.get(key) else { continue };
        if matches!(w, Json::Null) { continue; }
        let used = w.number(used).filter(|v| (0.0..=100.0).contains(v)).ok_or(BAD_RESPONSE)?;
        let reset_at = match w.text(reset) {
            Some(value) => Some(reset_time(value).ok_or(BAD_RESPONSE)?),
            None if i == CODEX => w.text("reset_after_seconds").and_then(|v| now.checked_add(v.parse().ok()?)),
            None => None,
        };
        windows.push(Window { label: label.into(), remaining: 100.0 - used, reset_at });
    }
    if i == CODEX && matches!(data.get("allowed"), Some(Json::Flag(false))) {
        return Ok(QuotaRow { windows, error: Some("暂不可用"), ..Default::default() });
    }
    subscription(windows)
}

pub(super) fn agy(body: &str) -> Checked<QuotaRow> {
    let json = Json::parse(body).ok_or(BAD_RESPONSE)?;
    let Some(Json::Array(models)) = json.get("userStatus.cascadeModelConfigData.clientModelConfigs")
        else { return Err(BAD_RESPONSE) };
    let mut pools: [Option<Window>; 2] = [None, None];
    for model in models {
        let Some(quota) = model.get("quotaInfo") else { continue };
        let Some(pool) = ["label", "modelOrAlias.model", "model", "modelId"].iter().find_map(|key| {
            let name = model.text(key)?.to_ascii_lowercase();
            if name.contains("gemini") { Some(0) }
            else if name.contains("claude") || name.contains("gpt") { Some(1) } else { None }
        }) else { continue };
        let Some(f) = quota.number("remainingFraction") else { continue };
        if !(0.0..=1.0).contains(&f) { return Err(BAD_RESPONSE); }
        let remaining = f * 100.0;
        if pools[pool].as_ref().is_none_or(|w| remaining < w.remaining) {
            pools[pool] = Some(Window { label: ["Gemini", "Claude/GPT"][pool].into(), remaining,
                reset_at: quota.text("resetTime").and_then(reset_time) });
        }
    }
    subscription(pools.into_iter().flatten().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_fields_are_scoped_and_missing_credentials_are_local_errors() -> Checked<()> {
        for invalid in [b"".as_slice(), b"{}", br#"{"tokens":{"access_token":"sample"}}"#] {
            assert_eq!(credentials(CODEX, invalid), Err(NO_CODEX));
            assert_eq!(credentials(CLAUDE, invalid), Err(NO_CLAUDE));
        }
        assert_eq!(credentials(CODEX, br#"{"tokens":{"access_token":"a","account_id":"b"}}"#)?, ("a", Some("b")));
        assert_eq!(credentials(CLAUDE, br#"{"claudeAiOauth":{"accessToken":"a"},"accessToken":"b"}"#)?.0, "a");
        assert_eq!(credentials(CLAUDE, br#"{"accessToken":"b"}"#)?.0, "b");
        assert!(credentials(CLAUDE, br#"{"accessToken":"a\r\nb"}"#).is_err());
        Ok(())
    }

    #[test]
    fn wham_windows_keep_percentages_when_access_is_blocked() -> Checked<()> {
        let row = usage(CODEX, r#"{"rate_limit":{"allowed":false,
            "primary_window":{"used_percent":100,"reset_after_seconds":45},
            "secondary_window":{"used_percent":12.5,"reset_at":999}}}"#, 100)?;
        assert_eq!(row.error, Some("暂不可用"));
        assert_eq!((row.windows[0].remaining, row.windows[0].reset_at), (0., Some(145)));
        assert_eq!((row.windows[1].remaining, row.windows[1].reset_at), (87.5, Some(999)));
        assert!(usage(CODEX, r#"{"rate_limit":{"primary_window":{"used_percent":101}}}"#, 0).is_err());
        Ok(())
    }

    #[test]
    fn oauth_windows_accept_fractional_seconds_and_time_zones() -> Checked<()> {
        let row = usage(CLAUDE, r#"{"five_hour":{"utilization":23.5,"resets_at":"2027-01-01T08:00:00.123456+08:00"},
            "seven_day":{"utilization":70,"resets_at":"2027-01-01T00:00:00Z"}}"#, 0)?;
        assert_eq!((row.windows[0].remaining, row.windows[1].remaining), (76.5, 30.));
        assert!(row.windows.iter().all(|w| w.reset_at == Some(1798761600)));
        assert_eq!(usage(CLAUDE, r#"{"five_hour":null,"seven_day":null}"#, 0), Err(NO_DATA));
        Ok(())
    }

    #[test]
    fn get_user_status_keeps_each_lowest_fraction_with_its_own_reset() -> Checked<()> {
        let row = agy(r#"{"userStatus":{"cascadeModelConfigData":{"clientModelConfigs":[
            {"label":"Gemini Pro","quotaInfo":{"remainingFraction":0.8}},
            {"modelOrAlias":{"model":"MODEL_GEMINI_FLASH"},"quotaInfo":{"remainingFraction":0.4,"resetTime":"2027-01-01T00:00:00Z"}},
            {"label":"Claude","quotaInfo":{"remainingFraction":0.3}},
            {"label":"GPT-OSS","quotaInfo":{"remainingFraction":0}},
            {"label":"Unknown","quotaInfo":{"remainingFraction":0}}]}}}"#)?;
        assert_eq!(row.windows[0].reset_at, Some(1798761600));
        assert_eq!((row.windows[0].remaining, row.windows[1].remaining), (40., 0.));
        Ok(())
    }
}
