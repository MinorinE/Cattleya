//! Conservative local recognition on decoded message text. Ambiguous matches
//! are ignored. Only the selected token can leave the parser.
use super::{Incoming, Provider};
use crate::notifications::Target;
use std::time::{Duration, SystemTime};

const LABELS: &[&str] = &[
    "验证码", "驗證碼", "动态码", "一次性密码", "登入碼", "登录码", "安全码", "校验码",
    "verification code", "security code", "confirmation code", "sign-in code", "sign in code",
    "login code", "authentication code", "one-time code", "one time code", "passcode",
    "one-time password", "one time password", "auth code", "otp", "認証コード", "確認コード",
];

fn normalize(s: &str, limit: usize) -> String {
    let mut out = String::new();
    for ch in s.chars().take(limit) {
        match ch {
            '\u{ff01}'..='\u{ff5e}' => if let Some(c) = char::from_u32(ch as u32 - 0xfee0) { out.push(c); },
            '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => (),
            c if c.is_whitespace() => if !out.ends_with(' ') { out.push(' '); },
            c if !c.is_control() => out.push(c),
            _ => (),
        }
    }
    out
}

fn valid(s: &str) -> bool {
    (4..=8).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_alphanumeric())
        && s.bytes().any(|c| c.is_ascii_digit())
        && !(s.len() == 4 && s.parse::<u16>().is_ok_and(|v| (1900..=2099).contains(&v)))
}

fn label_range(text: &str, label: &str, at: usize) -> bool {
    !label.is_ascii() || (!text[..at].ends_with(|c: char| c.is_ascii_alphabetic())
        && !text[at + label.len()..].starts_with(|c: char| c.is_ascii_alphabetic()))
}

fn gap_ok(gap: &str) -> bool {
    if gap.len() > 55 { return false; }
    let cleaned = gap.trim_matches(|c: char| c.is_whitespace() || ":,，。!！-–—·[]()【】<>「」『』\"'".contains(c));
    matches!(cleaned, "" | "is" | "is your" | "is the" | "is your new" | "为" | "是" | "是您的" | "是你的" | "如下" | "is below" | "は")
}

fn adjacent(before: &str, after: &str) -> bool {
    // Never take the middle of an address, URL, date, serial or a longer phone number.
    if before.ends_with(['/', '=', '@', '#', '+', '_']) || after.starts_with(['/', '@', '_', '%', '年', '月', '秒', '分', '元']) { return false; }
    if before.split_whitespace().next_back().is_some_and(|s| s.contains("://") && !before.ends_with(' ')) { return false; }
    let connected = |mut chars: std::str::Chars<'_>| matches!(chars.next(), Some('-' | '.' | ':' | ' '))
        && chars.next().is_some_and(|c| c.is_ascii_digit());
    !(connected(after.chars()) || (before.ends_with(['-', '.', ':', ' '])
        && before.chars().rev().nth(1).is_some_and(|c| c.is_ascii_digit())))
}

#[derive(Default)]
struct Match {
    score: u8,
    token: Option<String>,
    tied: bool,
}

impl Match {
    fn consider(&mut self, candidate: &str, score: u8) {
        if score > self.score {
            self.score = score;
            self.token = Some(candidate.into());
            self.tied = false;
        } else if score == self.score && self.token.as_deref() != Some(candidate) {
            self.tied = true;
        }
    }

    fn scan(&mut self, text: &str, subject: bool, has_label: bool) {
        let lower = text.to_ascii_lowercase();
        let mut labels: Vec<_> = LABELS.iter().flat_map(|label| lower.match_indices(label)
            .filter(|(i, _)| label_range(&lower, label, *i)).map(|(i, s)| (i, i + s.len())))
            .take(96).collect();
        labels.sort_unstable();
        let mut end = 0;
        let bytes = text.as_bytes();
        while end < bytes.len() {
            if !bytes[end].is_ascii_alphanumeric() { end += 1; continue; }
            let start = end;
            while end < bytes.len() && bytes[end].is_ascii_alphanumeric() { end += 1; }
            let token = &text[start..end];
            if !valid(token) || !adjacent(&lower[..start], &lower[end..]) { continue; }
            let near = labels.iter().any(|&(left, right)| {
                (right <= start && gap_ok(&lower[right..start])) || (end <= left && {
                    // A number in a previous sentence or order reference is not the code.
                    let gap = &lower[end..left];
                    !gap.contains([',', '，', '。', '!', '！', '·']) && gap_ok(gap)
                })
            });
            if near {
                self.consider(token, if subject { 4 } else { 3 });
            } else if has_label && start < 180 && lower[..start].trim().is_empty()
                && token.len() >= 5 && token.bytes().all(|b| b.is_ascii_digit()) {
                self.consider(token, 1);
            }
        }
    }
}

pub(super) fn detect(subject: &str, body: &str) -> Option<String> {
    let title = normalize(subject, 512);
    let lower = title.to_ascii_lowercase();
    let labelled = LABELS.iter().any(|label| lower.match_indices(label).any(|(i, _)| label_range(&lower, label, i)));
    let mut found = Match::default();
    found.scan(&title, true, labelled);
    if found.token.is_none() { found.scan(&normalize(body, 48 * 1024), false, labelled); }
    if found.tied { None } else { found.token }
}

pub(crate) fn client(target: &Target) -> Option<(&'static str, Option<Provider>)> {
    let name = match target {
        Target::App(id) => id.as_str(),
        Target::Image(path) => path.rsplit('\\').next()?,
        Target::Flash(_) => return None,
    };
    match name.to_ascii_lowercase().as_str() {
        "microsoft.outlookforwindows_8wekyb3d8bbwe!microsoft.outlookforwindows" | "microsoft.office.outlook.exe.15"
        | "microsoft.office.outlook.exe.16" | "outlook.exe" | "olk.exe" | "outlook" => Some(("Outlook", Some(Provider::Outlook))),
        "microsoft.windowscommunicationsapps_8wekyb3d8bbwe!microsoft.windowslive.mail" | "hxoutlook.exe" => Some(("Windows 邮件", None)),
        "qqmail.exe" | "qqmail" | "com.tencent.qqmail" => Some(("QQ 邮箱", Some(Provider::Qq))),
        "foxmail.exe" | "foxmail" | "tencent.foxmail" => Some(("Foxmail", None)),
        "thunderbird.exe" | "thunderbird" | "mozilla.thunderbird" => Some(("Thunderbird", None)),
        "mailmaster.exe" | "mailmaster" => Some(("邮箱大师", None)),
        _ => None,
    }
}

pub(crate) struct ToastCode {
    pub(super) incoming: Incoming,
    pub(super) target: Target,
    pub(super) recipient: Option<String>,
}

pub(crate) fn toast(target: &Target, text: &str, stamp: i64, id: i64, handler: i64) -> Option<ToastCode> {
    let (client, _) = client(target)?;
    let code = detect("", text)?;
    // WPN ArrivalTime is a UTC FILETIME in 100 ns units.
    let ticks = u64::try_from(stamp).ok()?.checked_sub(116_444_736_000_000_000)?;
    let received = SystemTime::UNIX_EPOCH.checked_add(Duration::from_micros(ticks / 10))?;
    let first = text.split(" · ").next().unwrap_or_default();
    let domain = first.split_whitespace().find_map(|word| word.split_once('@').map(|(_, d)| d.trim_end_matches('>')));
    let service = domain.filter(|d| d.contains('.') && d.len() <= 48 && !d.contains(&code)
        && d.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.'))).unwrap_or(client);
    let recipient = text.rsplit(" · ").next().filter(|s| *s != first && s.contains('@') && !s.contains(&code)
        && !s.contains(char::is_whitespace) && s.len() < 128).map(str::to_ascii_lowercase);
    Some(ToastCode { incoming: Incoming { identity: format!("wpn/{stamp}/{handler}/{id}"),
        service: service.to_string(), code, received }, target: target.clone(), recipient })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_context_and_preserves_case_and_leading_zeroes() {
        for (title, body, expected) in [
            ("登录验证码：００３４２６", "", "003426"),
            ("", "Your verification code is 007184. It expires in 10 minutes.", "007184"),
            ("", "AcMe · 4bT003 is your security code", "4bT003"),
            ("Your sign-in code", " 104801\nThis expires soon.", "104801"),
            ("", "認証コードは 8743", "8743"),
            ("", "验证码【458901】，订单号 123456", "458901"),
        ] { assert_eq!(detect(title, body).as_deref(), Some(expected)); }
    }

    #[test]
    fn rejects_ambiguous_guesses_links_orders_and_dates() {
        for text in ["invoice 104948", "订单号 123456，验证码已发送", "OTP expires in 9999 seconds",
            "验证码: 2026-01-02", "https://example.invalid/otp/587014", "验证码 345672，验证码 765432",
            "security code 123456789", "code 100101", "hotpot 612384", "验证码将在 1234 秒后过期"] {
            assert!(detect("", text).is_none(), "unexpected match in {text}");
        }
    }

    #[test]
    fn only_known_mail_apps_qualify() {
        for source in ["outlook.exe.other", "Outlook.fake!App", "browser.exe", "chat.foxmail"] {
            assert!(client(&Target::App(source.into())).is_none());
        }
        let source = Target::Image(r"C:\Apps\Foxmail.exe".into());
        let notice = toast(&source, "example · 验证码 647891", 116_444_736_010_000_000, 2, 3).unwrap();
        assert_eq!(notice.incoming.received, SystemTime::UNIX_EPOCH + Duration::from_secs(1));
        assert_eq!(notice.incoming.service, "Foxmail");
    }
}
