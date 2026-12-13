//! Subscription clients own authentication. No credential discovery, shell,
//! private listener probes or copies of client settings in our profile.
use super::*;
use std::{
    io::{Read, Write},
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::{Component, Path, Prefix},
    process::{Child, Command, Stdio},
};
use windows::Win32::{Foundation::HANDLE, System::Pipes::PeekNamedPipe};

const CLI_ERROR: &str = "客户端不可用";
const NO_LOGIN: &str = "请检查客户端登录";
const NO_DATA: &str = "无额度窗口";
const MAX_REPLY: usize = 512 * 1024;

pub(crate) fn native_path(i: usize, path: &Path) -> bool {
    let Some(Component::Prefix(prefix)) = path.components().next() else { return false };
    let expected = if i == CODEX { "codex.exe" } else { "agy.exe" };
    let Prefix::Disk(drive) = prefix.kind() else { return false };
    let root = [drive as u16, 58, 92, 0];
    let kind = unsafe { windows::Win32::Storage::FileSystem::GetDriveTypeW(PCWSTR(root.as_ptr())) };
    matches!(kind, 2 | 3) && path.is_absolute()
        && path.file_name().is_some_and(|name| name.eq_ignore_ascii_case(expected))
}

pub(super) fn read_local(i: usize, sealed: &[u8], current: &dyn Fn() -> bool) -> Checked<QuotaRow> {
    if i == CLAUDE {
        let path = app_data_dir().map_err(|_| INI_ERROR)?.join("claude-usage.json");
        let file = fs::File::open(path).map_err(|_| "请接入状态栏快照")?;
        let mut s = String::new();
        file.take(2049).read_to_string(&mut s).map_err(|_| BAD_RESPONSE)?;
        if s.len() > 2048 { return Err(BAD_RESPONSE); }
        return claude(&s, unix_now());
    }
    if sealed.is_empty() { return Err("请选择客户端"); }
    let bytes = dpapi(sealed, BINDING[i], false).map_err(|_| CLI_ERROR)?;
    let path = Path::new(std::str::from_utf8(&bytes.0).map_err(|_| CLI_ERROR)?);
    if !native_path(i, path) { return Err(CLI_ERROR); }
    let mut cmd = Command::new(path);
    cmd.current_dir(path.parent().ok_or(CLI_ERROR)?).creation_flags(0x08000000)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    if i == CODEX {
        cmd.env_remove("OPENAI_BASE_URL").env_remove("OPENAI_API_KEY")
            .args(["app-server", "--listen", "stdio://", "-c", "model_provider=\"openai\"",
                "-c", "chatgpt_base_url=\"https://chatgpt.com/backend-api/\"",
                "-c", "check_for_update_on_startup=false"]);
    } else {
        cmd.env("AGY_CLI_DISABLE_AUTO_UPDATE", "1").args(["usage", "--json"]).stdin(Stdio::null());
    }
    if !current() { return Err(TIMEOUT); }
    let mut run = Run {
        child: cmd.spawn().map_err(|_| CLI_ERROR)?,
        end: Instant::now() + Duration::from_secs(12), current,
        pending: Sensitive(Vec::with_capacity(MAX_REPLY)),
    };
    if i == CODEX {
        codex(|line, id| run.exchange(line, id))
    } else {
        while run.receive()? {}
        if !run.child.wait().is_ok_and(|s| s.success()) { return Err(NO_LOGIN); }
        agy(std::str::from_utf8(&run.pending.0).map_err(|_| BAD_RESPONSE)?)
    }
}

// The worker owns one native child. Poll its pipe only during the bounded
// user request; a stale generation must not wait for an idle CLI to answer.
struct Run<'a> {
    child: Child,
    end: Instant,
    current: &'a dyn Fn() -> bool,
    pending: Sensitive<u8>,
}

impl Drop for Run<'_> {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Run<'_> {
    fn receive(&mut self) -> Checked<bool> {
        while (self.current)() && Instant::now() < self.end {
            let out = self.child.stdout.as_mut().ok_or(CLI_ERROR)?;
            let mut ready = 0;
            let pipe = HANDLE(out.as_raw_handle());
            let peek = unsafe { PeekNamedPipe(pipe, None, 0, None, Some(&mut ready), None) };
            if ready > 0 {
                let data = &mut self.pending.0;
                let start = data.len();
                let size = start + ready as usize;
                if size > MAX_REPLY { return Err(BAD_RESPONSE); }
                data.resize(size, 0);
                out.read_exact(&mut data[start..]).map_err(|_| CLI_ERROR)?;
                return Ok(true);
            }
            if self.child.try_wait().map_err(|_| CLI_ERROR)?.is_some() {
                if peek.is_err() { return Ok(false); }
                // Drain final bytes written between PeekNamedPipe and process exit.
                if unsafe { PeekNamedPipe(pipe, None, 0, None, Some(&mut ready), None) }.is_err()
                    || ready == 0 { return Ok(false); }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Err(TIMEOUT)
    }

    fn exchange(&mut self, line: &str, id: u8) -> Checked<Sensitive<u8>> {
        if !(self.current)() { return Err(TIMEOUT); }
        let input = self.child.stdin.as_mut().ok_or(CLI_ERROR)?;
        writeln!(input, "{line}").map_err(|_| CLI_ERROR)?;
        loop {
            while let Some(end) = self.pending.0.iter().position(|b| *b == b'\n') {
                let buf = &mut self.pending.0;
                let line = Sensitive(buf[..=end].to_vec());
                let tail = buf.len() - end - 1;
                buf.copy_within(end + 1.., 0);
                wipe(&mut buf[tail..]);
                buf.truncate(tail);
                let json = parse(&line)?;
                if json.get("method").is_some() || json.number("id") != Some(id as f64) { continue; }
                if json.get("error").is_some() { return Err(CLI_ERROR); }
                return Ok(line);
            }
            if !self.receive()? { return Err(CLI_ERROR); }
        }
    }
}

fn parse(bytes: &Sensitive<u8>) -> Checked<Json<'_>> {
    Json::parse(std::str::from_utf8(&bytes.0).map_err(|_| BAD_RESPONSE)?).ok_or(BAD_RESPONSE)
}

fn codex(mut rpc: impl FnMut(&str, u8) -> Checked<Sensitive<u8>>) -> Checked<QuotaRow> {
    rpc(r#"{"id":1,"method":"initialize","params":{"clientInfo":{"name":"cattleya","version":"0.4"}}}"#, 1)?;
    let config = rpc(concat!(r#"{"method":"initialized"}"#, "\n",
        r#"{"id":2,"method":"config/read","params":{"includeLayers":false}}"#), 2)?;
    let cfg = parse(&config)?;
    if cfg.text("result.config.model_provider") != Some("openai")
        || !matches!(cfg.text("result.config.chatgpt_base_url"),
            Some("https://chatgpt.com/backend-api/" | "https://chatgpt.com/backend-api"))
        || cfg.get("result.config.model_providers.openai").is_some()
        || !matches!(cfg.get("result.config.config_server"), None | Some(Json::Null))
    {
        return Err("请使用官方配置");
    }
    drop(config);
    let account = rpc(r#"{"id":3,"method":"account/read","params":{"refreshToken":false}}"#, 3)?;
    if parse(&account)?.text("result.account.type") != Some("chatgpt") { return Err(NO_LOGIN); }
    drop(account);
    let response = rpc(r#"{"id":4,"method":"account/rateLimits/read"}"#, 4)?;
    let limits = parse(&response)?;
    let data = limits.get("result.rateLimitsByLimitId.codex")
        .or_else(|| limits.get("result.rateLimits")).ok_or(NO_DATA)?;
    let mut windows = Vec::new();
    for key in ["primary", "secondary"] {
        let Some(w) = data.get(key) else { continue };
        if matches!(w, Json::Null) { continue; }
        let label = match w.text("windowDurationMins") {
            Some("300") => "5h".to_owned(),
            Some("10080") => "周".to_owned(),
            Some(v) => format!("{}m", v.parse::<u32>().map_err(|_| BAD_RESPONSE)?),
            None => if key == "primary" { "主" } else { "次" }.to_owned(),
        };
        windows.push(window(w, label, "usedPercent", "resetsAt")?);
    }
    subscription(windows)
}

fn subscription(windows: Vec<Window>) -> Checked<QuotaRow> {
    if windows.is_empty() { return Err(NO_DATA); }
    Ok(QuotaRow { windows, ..Default::default() })
}

fn window(w: &Json<'_>, label: String, used: &str, reset: &str) -> Checked<Window> {
    let n = w.number(used).filter(|v| (0.0..=100.0).contains(v)).ok_or(BAD_RESPONSE)?;
    let reset_at = w.text(reset).map(str::parse).transpose().map_err(|_| BAD_RESPONSE)?;
    Ok(Window { label, remaining: 100.0 - n, reset_at })
}

fn claude(body: &str, now: u64) -> Checked<QuotaRow> {
    let json = Json::parse(body).ok_or(BAD_RESPONSE)?;
    let captured: u64 = json.text("captured_at").ok_or(BAD_RESPONSE)?.parse().map_err(|_| BAD_RESPONSE)?;
    if captured > now || now - captured > 86400 { return Err("快照已过期"); }
    let mut windows = Vec::new();
    for (key, name) in [("five_hour", "5h"), ("seven_day", "周")] {
        let Some(value) = json.get(key) else { continue };
        let w = window(value, name.to_owned(), "used_percentage", "resets_at")?;
        if w.reset_at.is_some_and(|t| t > now) { windows.push(w); }
    }
    let mut row = subscription(windows)?;
    row.cached = true;
    Ok(row)
}

fn reset_time(s: &str) -> Option<u64> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    #[link(name = "kernel32")]
    extern "system" { fn SystemTimeToFileTime(time: *const SYSTEMTIME, file: *mut FILETIME) -> i32; }
    let (date, clock) = s.strip_suffix('Z')?.split_once('T')?;
    let mut parts = date.split('-').chain(clock.split('.').next()?.split(':'));
    let mut next = || parts.next()?.parse::<u16>().ok();
    let time = SYSTEMTIME { wYear: next()?, wMonth: next()?, wDay: next()?, wHour: next()?,
        wMinute: next()?, wSecond: next()?, ..Default::default() };
    let mut file = FILETIME::default();
    if unsafe { SystemTimeToFileTime(&time, &mut file) } == 0 { return None; }
    (((file.dwHighDateTime as u64) << 32 | file.dwLowDateTime as u64) / 10_000_000).checked_sub(11644473600)
}

fn agy(body: &str) -> Checked<QuotaRow> {
    let json = Json::parse(body).ok_or(BAD_RESPONSE)?;
    if json.text("status") != Some("SUCCESS") { return Err(NO_LOGIN); }
    let Some(Json::Array(groups)) = json.get("command.data.groups") else { return Err(BAD_RESPONSE) };
    let mut windows = Vec::new();
    for (prefix, label) in [("gemini-", "Gemini"), ("3p-", "Claude/GPT")] {
        let mut pool: Option<Window> = None;
        for group in groups {
            let Some(Json::Array(buckets)) = group.get("buckets") else { continue };
            for bucket in buckets {
                if !bucket.text("id").is_some_and(|id| id.starts_with(prefix))
                    || matches!(bucket.get("disabled"), Some(Json::Flag(true))) { continue; }
                // A pool can run only while *both* rolling windows have quota.
                let Some(f) = bucket.number("remaining_fraction") else { continue };
                if !(0.0..=1.0).contains(&f) { return Err(BAD_RESPONSE); }
                let remaining = f * 100.0;
                if pool.as_ref().is_none_or(|v| remaining < v.remaining) {
                    pool = Some(Window { label: label.to_owned(), remaining,
                        reset_at: bucket.text("reset_time").and_then(reset_time) });
                }
            }
        }
        windows.extend(pool);
    }
    subscription(windows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_checks_provider_and_account_before_asking_for_windows() -> Checked<()> {
        let run = |provider: &str, account: &str| codex(|_, id| {
            let json = match id {
                1 => "{}".to_string(),
                2 => format!(r#"{{"result":{{"config":{{"model_provider":"{provider}","chatgpt_base_url":"https://chatgpt.com/backend-api/"}}}}}}"#),
                3 => format!(r#"{{"result":{{"account":{{"type":"{account}"}}}}}}"#),
                _ => {
                    assert_eq!((provider, account), ("openai", "chatgpt"));
                    r#"{"result":{"rateLimits":{"primary":{"usedPercent":25,"windowDurationMins":300,"resetsAt":99},"secondary":{"usedPercent":73,"windowDurationMins":10080}}}}"#.into()
                }
            };
            Ok(Sensitive(json.into_bytes()))
        });
        assert!(run("relay", "chatgpt").is_err());
        assert_eq!(run("openai", "apiKey"), Err(NO_LOGIN));
        let rows = run("openai", "chatgpt")?.windows;
        assert_eq!((rows[0].remaining, rows[1].remaining), (75., 27.));
        assert!(read_local(CODEX, &[], &|| true).is_err());
        assert!(!native_path(CODEX, Path::new("codex.exe")));
        assert!(!native_path(AGY, Path::new(r"C:\apps\agy.cmd")));
        Ok(())
    }

    #[test]
    fn statusline_and_model_pools_do_not_guess_missing_windows() -> Checked<()> {
        let export = r#"{"captured_at":900,"five_hour":{"used_percentage":23.5,"resets_at":1200}}"#;
        assert_eq!(claude(export, 1000)?.windows[0].remaining, 76.5);
        assert_eq!(claude(export, 1200), Err(NO_DATA));
        let agy = agy(r#"{"status":"SUCCESS","command":{"data":{"groups":[{"buckets":[
            {"id":"gemini-5h","remaining_fraction":0.8},
            {"id":"gemini-weekly","remaining_fraction":0.4,"reset_time":"2027-01-01T00:00:00Z"},
            {"id":"3p-5h","remaining_fraction":0.3}]}]}}}"#)?;
        assert_eq!(agy.windows[0].reset_at, Some(1798761600));
        assert_eq!((agy.windows[0].remaining, agy.windows[1].remaining), (40., 30.));
        Ok(())
    }
}
