//! Personal mail account validation, DPAPI-bound credential storage, and atomic profile persistence.
use super::{Account, Checked, Profile, Provider};
use crate::config::{app_data_dir, write_atomic};
use crate::quota::Sensitive;
use std::fmt::Write as _;
use std::fs::File;
#[cfg(test)]
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    BCryptGenRandom, CryptProtectData, CryptUnprotectData, BCRYPT_ALG_HANDLE,
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

const DEFAULT_IMAP_PORT: u16 = 993;
const MAX_ACCOUNTS: usize = 8;
const MAX_SECRET_BYTES: usize = 8192;
const MAX_SEALED_BYTES: usize = 16384;
const MAX_FILE_BYTES: usize = 512 * 1024;
const PROFILE_HEADER: &str = "cattleya-mail-v1";
pub(super) const PROFILE_FILE: &str = "mail-v1.dat";

const INVALID_ID: &str = "邮箱账号标识无效";
const INVALID_ADDRESS: &str = "邮箱地址格式不正确";
const INVALID_HOST: &str = "IMAP 主机名无效";
const INVALID_PORT: &str = "IMAP 端口无效";
const INVALID_WEBMAIL: &str = "网页邮箱地址必须为安全的 HTTPS 域名链接";
const INVALID_CLIENT_ID: &str = "Outlook 客户端 ID 必须为有效的 GUID";
const SECRET_INVALID: &str = "凭据格式不正确";
const SECRET_MISSING: &str = "未保存邮箱凭据";
pub(super) const SECRET_ERROR: &str = "无法读取邮箱凭据，请重新配置";
const STORE_ERROR: &str = "无法保存邮箱配置";
pub(super) const PROFILE_ERROR: &str = "邮箱配置损坏";
pub(super) const MISSING_ERROR: &str = "邮箱配置不存在";
const TOO_MANY_ACCOUNTS: &str = "最多只能保存 8 个邮箱账号";
const DUPLICATE_ID: &str = "邮箱账号标识重复";
const DUPLICATE_ACCOUNT: &str = "邮箱账号重复";

const QQ_HOST: &str = "imap.qq.com";
const QQ_INBOX: &str = "https://mail.qq.com/";
const OUTLOOK_HOST: &str = "outlook.office365.com";
const OUTLOOK_INBOX: &str = "https://outlook.live.com/mail/";
const GMAIL_HOST: &str = "imap.gmail.com";
const GMAIL_INBOX: &str = "https://mail.google.com/";

impl Account {
    pub(crate) fn new(provider: Provider) -> Self {
        Self {
            id: next_account_id(),
            provider,
            port: DEFAULT_IMAP_PORT,
            ..Self::default()
        }
    }

    pub(crate) fn validate(&self) -> Checked<()> {
        if self.id == 0 {
            return Err(INVALID_ID);
        }
        if !valid_address(&self.address) {
            return Err(INVALID_ADDRESS);
        }
        match self.provider {
            Provider::Qq | Provider::Gmail => {}
            Provider::Outlook => {
                if !valid_guid(&self.client_id) {
                    return Err(INVALID_CLIENT_ID);
                }
            }
            Provider::Custom => {
                if !valid_public_host(&self.host) {
                    return Err(INVALID_HOST);
                }
                if self.port == 0 {
                    return Err(INVALID_PORT);
                }
                if !self.webmail.is_empty() && !valid_webmail(&self.webmail) {
                    return Err(INVALID_WEBMAIL);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn endpoint(&self) -> (&str, u16) {
        match self.provider {
            Provider::Qq => (QQ_HOST, DEFAULT_IMAP_PORT),
            Provider::Outlook => (OUTLOOK_HOST, DEFAULT_IMAP_PORT),
            Provider::Gmail => (GMAIL_HOST, DEFAULT_IMAP_PORT),
            Provider::Custom => (self.host.trim(), self.port),
        }
    }

    pub(crate) fn inbox_url(&self) -> Option<&str> {
        match self.provider {
            Provider::Qq => Some(QQ_INBOX),
            Provider::Outlook => Some(OUTLOOK_INBOX),
            Provider::Gmail => Some(GMAIL_INBOX),
            Provider::Custom => {
                (!self.webmail.is_empty() && valid_webmail(&self.webmail))
                    .then_some(self.webmail.as_str())
            }
        }
    }

    pub(crate) fn set_secret(&mut self, bytes: &[u8]) -> Checked<()> {
        if bytes.is_empty() {
            self.sealed.clear();
            return Ok(());
        }
        self.validate()?;
        validate_secret(self.provider, bytes)?;
        let binding = self.binding();
        let mut sealed = dpapi(bytes, &binding, true)?;
        if sealed.0.len() > MAX_SEALED_BYTES {
            return Err(STORE_ERROR);
        }
        self.sealed = std::mem::take(&mut sealed.0);
        Ok(())
    }

    pub(crate) fn secret(&self) -> Checked<Sensitive<u8>> {
        if self.sealed.is_empty() {
            return Err(SECRET_MISSING);
        }
        self.validate()?;
        if self.sealed.len() > MAX_SEALED_BYTES {
            return Err(SECRET_ERROR);
        }
        let binding = self.binding();
        let plain = dpapi(&self.sealed, &binding, false)?;
        validate_secret(self.provider, &plain.0).map_err(|_| SECRET_ERROR)?;
        Ok(plain)
    }

    pub(crate) fn same_login(&self, other: &Self) -> bool {
        let (host_a, port_a) = self.endpoint();
        let (host_b, port_b) = other.endpoint();
        let addr_a = self.address.trim();
        let addr_b = other.address.trim();
        if host_a.is_empty() || host_b.is_empty() || port_a == 0 || port_b == 0
            || addr_a.is_empty() || addr_b.is_empty()
        {
            return false;
        }
        port_a == port_b
            && host_a.eq_ignore_ascii_case(host_b)
            && addr_a.eq_ignore_ascii_case(addr_b)
    }

    pub(crate) fn same_credentials(&self, other: &Self) -> bool {
        self.id == other.id && self.provider == other.provider && self.same_login(other)
            && self.client_id.eq_ignore_ascii_case(&other.client_id)
    }

    fn binding(&self) -> String {
        let (host, port) = self.endpoint();
        let client_id = if self.provider == Provider::Outlook {
            self.client_id.to_ascii_lowercase()
        } else {
            String::new()
        };
        format!(
            "Cattleya/mail/v1\0{}\0{}\0{}\0{}\0{}\0{}",
            self.id,
            provider_tag(self.provider),
            host.to_ascii_lowercase(),
            port,
            self.address.to_ascii_lowercase(),
            client_id,
        )
    }
}

impl Profile {
    pub(crate) fn load() -> Checked<Self> {
        Self::load_from(&profile_path()?)
    }

    pub(super) fn load_optional() -> Checked<Option<Self>> {
        Self::load_optional_from(&profile_path()?)
    }

    pub(super) fn path() -> Checked<PathBuf> {
        profile_path()
    }

    pub(crate) fn reload() -> Checked<Self> {
        Self::reload_from(&profile_path()?)
    }

    pub(crate) fn save(&self) -> Checked<()> {
        self.save_to(&profile_path()?)
    }

    pub(super) fn load_optional_from(path: &Path) -> Checked<Option<Self>> {
        match read_bounded(path) {
            Ok(text) => Self::decode(&text).map(Some),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(PROFILE_ERROR),
        }
    }

    fn load_from(path: &Path) -> Checked<Self> {
        Self::load_optional_from(path).map(Option::unwrap_or_default)
    }

    pub(super) fn reload_from(path: &Path) -> Checked<Self> {
        match read_bounded(path) {
            Ok(text) => Self::decode(&text),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Err(MISSING_ERROR),
            Err(_) => Err(PROFILE_ERROR),
        }
    }

    pub(super) fn save_to(&self, path: &Path) -> Checked<()> {
        self.validate_all()?;
        match read_bounded(path) {
            Ok(existing) => {
                // Refuse to overwrite an existing corrupt or unreadable profile.
                let _ = Self::decode(&existing)?;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(PROFILE_ERROR),
        }
        let encoded = self.encode();
        if encoded.len() > MAX_FILE_BYTES {
            return Err(STORE_ERROR);
        }
        write_atomic(path, &encoded, true).map_err(|_| STORE_ERROR)
    }

    fn validate_all(&self) -> Checked<()> {
        if self.accounts.len() > MAX_ACCOUNTS {
            return Err(TOO_MANY_ACCOUNTS);
        }
        for (i, account) in self.accounts.iter().enumerate() {
            account.validate()?;
            if account.sealed.len() > MAX_SEALED_BYTES {
                return Err(STORE_ERROR);
            }
            for prev in &self.accounts[..i] {
                if prev.id == account.id {
                    return Err(DUPLICATE_ID);
                }
                if prev.same_login(account) {
                    return Err(DUPLICATE_ACCOUNT);
                }
            }
        }
        for account in &self.accounts {
            if !account.sealed.is_empty() {
                let _ = account.secret()?;
            }
        }
        Ok(())
    }

    fn encode(&self) -> String {
        let mut out = String::new();
        out.push_str(PROFILE_HEADER);
        out.push('\n');
        for account in &self.accounts {
            let (host, port, webmail, client_id) = match account.provider {
                Provider::Custom => (account.host.as_str(), account.port, account.webmail.as_str(), ""),
                Provider::Outlook => ("", DEFAULT_IMAP_PORT, "", account.client_id.as_str()),
                Provider::Qq | Provider::Gmail => ("", DEFAULT_IMAP_PORT, "", ""),
            };
            let _ = write!(
                out,
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t",
                account.id,
                provider_tag(account.provider),
                account.address,
                host,
                port,
                webmail,
                client_id,
                if account.live { "1" } else { "0" },
            );
            for byte in &account.sealed {
                let _ = write!(out, "{byte:02x}");
            }
            out.push('\n');
        }
        out
    }

    fn decode(text: &str) -> Checked<Self> {
        if text.trim().is_empty() {
            return Err(PROFILE_ERROR);
        }
        let mut lines = text.lines();
        if lines.next() != Some(PROFILE_HEADER) {
            return Err(PROFILE_ERROR);
        }
        let mut accounts = Vec::new();
        for line in lines {
            if line.is_empty() || accounts.len() >= MAX_ACCOUNTS {
                return Err(PROFILE_ERROR);
            }
            accounts.push(decode_account(line)?);
        }
        let profile = Self { accounts };
        profile.validate_all()?;
        Ok(profile)
    }
}

fn decode_account(line: &str) -> Checked<Account> {
    let mut fields = line.split('\t');
    let id = parse_canonical_u64(fields.next().ok_or(PROFILE_ERROR)?)
        .filter(|&v| v != 0)
        .ok_or(PROFILE_ERROR)?;
    let provider = parse_provider(fields.next().ok_or(PROFILE_ERROR)?).ok_or(PROFILE_ERROR)?;
    let address = fields.next().ok_or(PROFILE_ERROR)?;
    let host = fields.next().ok_or(PROFILE_ERROR)?;
    let port = parse_canonical_u16(fields.next().ok_or(PROFILE_ERROR)?)
        .filter(|&v| v != 0)
        .ok_or(PROFILE_ERROR)?;
    let webmail = fields.next().ok_or(PROFILE_ERROR)?;
    let client_id = fields.next().ok_or(PROFILE_ERROR)?;
    let live = match fields.next().ok_or(PROFILE_ERROR)? {
        "0" => false,
        "1" => true,
        _ => return Err(PROFILE_ERROR),
    };
    let sealed_hex = fields.next().ok_or(PROFILE_ERROR)?;
    if fields.next().is_some() {
        return Err(PROFILE_ERROR);
    }
    match provider {
        Provider::Custom => {
            if !client_id.is_empty() {
                return Err(PROFILE_ERROR);
            }
        }
        Provider::Outlook => {
            if !host.is_empty() || port != DEFAULT_IMAP_PORT || !webmail.is_empty() {
                return Err(PROFILE_ERROR);
            }
        }
        Provider::Qq | Provider::Gmail => {
            if !host.is_empty() || port != DEFAULT_IMAP_PORT || !webmail.is_empty() || !client_id.is_empty() {
                return Err(PROFILE_ERROR);
            }
        }
    }
    let sealed = decode_lower_hex(sealed_hex)?;
    Ok(Account {
        id,
        provider,
        address: address.to_owned(),
        host: host.to_owned(),
        port,
        webmail: webmail.to_owned(),
        client_id: client_id.to_owned(),
        live,
        sealed,
    })
}

fn profile_path() -> Checked<PathBuf> {
    Ok(app_data_dir().map_err(|_| STORE_ERROR)?.join(PROFILE_FILE))
}

fn read_bounded(path: &Path) -> io::Result<String> {
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take((MAX_FILE_BYTES + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "profile too large"));
    }
    String::from_utf8(bytes).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid utf8"))
}

fn provider_tag(provider: Provider) -> &'static str {
    match provider {
        Provider::Qq => "qq",
        Provider::Outlook => "outlook",
        Provider::Gmail => "gmail",
        Provider::Custom => "custom",
    }
}

fn parse_provider(tag: &str) -> Option<Provider> {
    match tag {
        "qq" => Some(Provider::Qq),
        "outlook" => Some(Provider::Outlook),
        "gmail" => Some(Provider::Gmail),
        "custom" => Some(Provider::Custom),
        _ => None,
    }
}

fn next_account_id() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    static FALLBACK: AtomicU64 = AtomicU64::new(1);
    let mut bytes = [0u8; 8];
    let seeded = unsafe {
        BCryptGenRandom(BCRYPT_ALG_HANDLE::default(), &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG)
            .ok()
            .is_ok()
    };
    let mut candidate = if seeded {
        u64::from_le_bytes(bytes)
    } else {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() as u64;
        let step = FALLBACK.fetch_add(1, Ordering::Relaxed).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        nanos ^ (u64::from(std::process::id()) << 32) ^ step
    };
    if candidate == 0 {
        candidate = 1;
    }
    loop {
        let prev = LAST.load(Ordering::Acquire);
        if candidate == prev {
            candidate = candidate.wrapping_add(1);
            if candidate == 0 {
                candidate = 1;
            }
        }
        if LAST.compare_exchange_weak(prev, candidate, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            return candidate;
        }
    }
}

fn valid_address(address: &str) -> bool {
    if address.is_empty() || address.len() > 254 || !address.bytes().all(|b| b.is_ascii_graphic()) {
        return false;
    }
    let Some((local, domain)) = address.split_once('@') else {
        return false;
    };
    if domain.contains('@')
        || local.is_empty()
        || local.len() > 64
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
    {
        return false;
    }
    let local_ok = local.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'.' | b'_' | b'-' | b'+' | b'%' | b'!' | b'$' | b'\'' | b'*' | b'^' | b'`' | b'~'
            )
    });
    local_ok && valid_public_host(domain)
}

fn valid_public_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || !host.is_ascii() {
        return false;
    }
    let mut count = 0usize;
    let mut tld = "";
    for label in host.split('.') {
        count += 1;
        tld = label;
        let bytes = label.as_bytes();
        if bytes.is_empty() || bytes.len() > 63 {
            return false;
        }
        let (Some(&first), Some(&last)) = (bytes.first(), bytes.last()) else {
            return false;
        };
        if !first.is_ascii_alphanumeric() || !last.is_ascii_alphanumeric() {
            return false;
        }
        if !bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-') {
            return false;
        }
    }
    if count < 2 {
        return false;
    }
    if tld.eq_ignore_ascii_case("localhost")
        || tld.eq_ignore_ascii_case("local")
        || tld.eq_ignore_ascii_case("internal")
    {
        return false;
    }
    let alpha_tld = tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic());
    let punycode_tld = tld.len() >= 4
        && tld[..4].eq_ignore_ascii_case("xn--")
        && tld.bytes().skip(4).any(|b| b.is_ascii_alphanumeric());
    alpha_tld || punycode_tld
}

fn valid_guid(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    let mut has_nonzero = false;
    for (i, &b) in bytes.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        } else if b != b'0' {
            has_nonzero = true;
        }
    }
    has_nonzero
}

fn valid_webmail(url: &str) -> bool {
    if url.len() > 512 {
        return false;
    }
    let blocked = |b: u8| {
        matches!(
            b,
            b'\\' | b'#' | b'?' | b'@' | b'"' | b'\'' | b'<' | b'>' | b'`' | b'^' | b'{' | b'}' | b'|'
        )
    };
    if !url.bytes().all(|b| b.is_ascii_graphic() && !blocked(b)) {
        return false;
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let authority_ok = match authority.split_once(':') {
        Some((host, port_str)) => {
            !port_str.contains(':')
                && valid_public_host(host)
                && parse_canonical_u16(port_str).is_some()
        }
        None => valid_public_host(authority),
    };
    if !authority_ok {
        return false;
    }
    if path.is_empty() {
        return true;
    }
    if path.contains("//") {
        return false;
    }
    let path_ok = path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~'));
    path_ok && path.split('/').all(|seg| seg != "." && seg != "..")
}

fn parse_canonical_u64(s: &str) -> Option<u64> {
    if s.is_empty() || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u64>().ok()
}

fn parse_canonical_u16(s: &str) -> Option<u16> {
    if s.is_empty() || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u16>().ok()
}

fn decode_lower_hex(hex: &str) -> Checked<Vec<u8>> {
    if hex.len() > MAX_SEALED_BYTES * 2 || !hex.len().is_multiple_of(2) {
        return Err(PROFILE_ERROR);
    }
    if !hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return Err(PROFILE_ERROR);
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for i in (0..hex.len()).step_by(2) {
        let byte = u8::from_str_radix(&hex[i..i + 2], 16).map_err(|_| PROFILE_ERROR)?;
        out.push(byte);
    }
    Ok(out)
}

fn validate_secret(provider: Provider, bytes: &[u8]) -> Checked<()> {
    if bytes.is_empty() || bytes.len() > MAX_SECRET_BYTES {
        return Err(SECRET_INVALID);
    }
    if provider == Provider::Outlook {
        if !bytes.iter().all(u8::is_ascii_graphic) {
            return Err(SECRET_INVALID);
        }
        return Ok(());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| SECRET_INVALID)?;
    if text.trim().is_empty() || text.chars().any(char::is_control) {
        return Err(SECRET_INVALID);
    }
    Ok(())
}

fn wipe(data: &mut [u8]) {
    for p in data {
        unsafe { std::ptr::write_volatile(p, 0); }
    }
}

fn dpapi(bytes: &[u8], binding: &str, protect: bool) -> Checked<Sensitive<u8>> {
    let limit = if protect { MAX_SECRET_BYTES } else { MAX_SEALED_BYTES };
    if bytes.is_empty() || bytes.len() > limit {
        return Err(if protect { STORE_ERROR } else { SECRET_ERROR });
    }
    let blob = |data: &[u8]| CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr().cast_mut(),
    };
    let (input, entropy) = (blob(bytes), blob(binding.as_bytes()));
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        let status = if protect {
            CryptProtectData(
                &input,
                PCWSTR::null(),
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &input,
                None,
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        status.map_err(|_| if protect { STORE_ERROR } else { SECRET_ERROR })?;
        if out.pbData.is_null() {
            return Err(if protect { STORE_ERROR } else { SECRET_ERROR });
        }
        let raw = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        let copy = Sensitive(raw.to_vec());
        wipe(raw);
        let _ = LocalFree(HLOCAL(out.pbData.cast()));
        Ok(copy)
    }
}

#[cfg(test)]
mod tests;
