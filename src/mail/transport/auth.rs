use std::cell::Cell;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{compiler_fence, Ordering};
use std::time::{Duration, Instant};

use imap::extensions::idle::SetReadTimeout;
use imap::Authenticator;
use native_tls::{Protocol, TlsConnector, TlsStream};

use super::super::{Checked, Provider};

const MAX_HOST_LEN: usize = 253;
const MAX_ADDRESS_LEN: usize = 320;
const MAX_CREDENTIAL_LEN: usize = 16 * 1024;
const CONNECT_DEADLINE: Duration = Duration::from_secs(15);
const PER_ADDR_TIMEOUT: Duration = Duration::from_secs(6);
const IO_TIMEOUT: Duration = Duration::from_secs(15);
const ONESHOT_DEADLINE: Duration = Duration::from_secs(30);
const CANCEL_SLICE: Duration = Duration::from_millis(500);
const MAX_RESOLVED_ADDRS: usize = 4;

pub(super) struct ValidatedInputs<'a> {
    pub(super) host: &'a str,
    pub(super) port: u16,
    pub(super) address: &'a str,
    pub(super) secret: &'a str,
    pub(super) provider: Provider,
}

impl<'a> ValidatedInputs<'a> {
    pub(super) fn parse(
        host: &'a str,
        port: u16,
        address: &'a str,
        provider: Provider,
        credential: &'a [u8],
    ) -> Checked<Self> {
        if !is_valid_host(host) {
            return Err("邮箱服务器地址无效");
        }
        if port == 0 {
            return Err("邮箱服务器端口无效");
        }
        if !is_valid_address(address) {
            return Err("邮箱账号格式无效");
        }
        let secret = validate_credential(provider, credential)?;
        Ok(Self {
            host,
            port,
            address,
            secret,
            provider,
        })
    }
}

fn is_valid_host(host: &str) -> bool {
    if host.is_empty() || host.len() > MAX_HOST_LEN {
        return false;
    }
    if host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let bytes = label.as_bytes();
        if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
            return false;
        }
        if !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        {
            return false;
        }
    }
    true
}

fn is_valid_address(address: &str) -> bool {
    if address.is_empty() || address.len() > MAX_ADDRESS_LEN {
        return false;
    }
    !address
        .bytes()
        .any(|b| b < 0x20 || b == 0x7f || b.is_ascii_whitespace())
}

fn validate_credential(provider: Provider, credential: &[u8]) -> Checked<&str> {
    if credential.is_empty() {
        return Err(match provider {
            Provider::Outlook => "缺少 Outlook 授权凭据",
            Provider::Qq | Provider::Gmail | Provider::Custom => "缺少邮箱凭据",
        });
    }
    if credential.len() > MAX_CREDENTIAL_LEN {
        return Err("邮箱凭据格式无效");
    }
    let secret = std::str::from_utf8(credential).map_err(|_| "邮箱凭据格式无效")?;
    if secret.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("邮箱凭据格式无效");
    }
    if provider == Provider::Outlook && secret.bytes().any(|b| b.is_ascii_whitespace()) {
        return Err("邮箱凭据格式无效");
    }
    Ok(secret)
}

pub(super) struct SecretBytes(Vec<u8>);

impl SecretBytes {
    fn from_vec(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    fn clone_bytes(&self) -> Self {
        Self(self.0.clone())
    }
}

impl AsRef<[u8]> for SecretBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for SecretBytes {
    fn drop(&mut self) {
        for byte in &mut self.0 {
            // SAFETY: `byte` is a valid, aligned, uniquely borrowed mutable reference.
            unsafe {
                std::ptr::write_volatile(byte, 0);
            }
        }
        compiler_fence(Ordering::SeqCst);
    }
}

pub(super) struct XOAuth2 {
    payload: SecretBytes,
    sent: Cell<bool>,
}

impl XOAuth2 {
    pub(super) fn new(address: &str, token: &str) -> Self {
        let cap = 5 + address.len() + 13 + token.len() + 2;
        let mut buf = Vec::with_capacity(cap);
        buf.extend_from_slice(b"user=");
        buf.extend_from_slice(address.as_bytes());
        buf.extend_from_slice(b"\x01auth=Bearer ");
        buf.extend_from_slice(token.as_bytes());
        buf.extend_from_slice(b"\x01\x01");
        Self {
            payload: SecretBytes::from_vec(buf),
            sent: Cell::new(false),
        }
    }
}

impl Authenticator for XOAuth2 {
    type Response = SecretBytes;

    fn process(&self, _challenge: &[u8]) -> Self::Response {
        // Send the XOAUTH2 payload once. If the server sends a follow-up error
        // continuation (`+ <base64-json>`), reply with an empty line so the
        // server terminates the exchange with a tagged NO instead of looping.
        if self.sent.replace(true) {
            SecretBytes::from_vec(Vec::new())
        } else {
            self.payload.clone_bytes()
        }
    }
}

pub(super) struct TlsTransport<'a> {
    stream: TlsStream<TcpStream>,
    current: &'a dyn Fn() -> bool,
    read_timeout: Duration,
    default_read_timeout: Duration,
    overall_deadline: Option<Instant>,
    last_socket_timeout: Option<Duration>,
}

pub(super) fn connect_tls<'a>(
    host: &str,
    port: u16,
    live: bool,
    current: &'a dyn Fn() -> bool,
) -> Checked<Option<TlsTransport<'a>>> {
    if !current() {
        return Ok(None);
    }

    let connector = TlsConnector::builder()
        .min_protocol_version(Some(Protocol::Tlsv12))
        .use_sni(true)
        .danger_accept_invalid_certs(false)
        .danger_accept_invalid_hostnames(false)
        .disable_built_in_roots(false)
        .build()
        .map_err(|_| "初始化安全连接失败")?;

    let addrs = (host, port)
        .to_socket_addrs()
        .map_err(|_| "无法解析邮箱服务器地址")?;

    let connect_deadline = Instant::now() + CONNECT_DEADLINE;
    let mut connected: Option<TcpStream> = None;
    let mut saw_timeout = false;

    for addr in addrs.take(MAX_RESOLVED_ADDRS) {
        if !current() {
            return Ok(None);
        }
        let remaining = connect_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            saw_timeout = true;
            break;
        }
        match TcpStream::connect_timeout(&addr, remaining.min(PER_ADDR_TIMEOUT)) {
            Ok(stream) => {
                connected = Some(stream);
                break;
            }
            Err(err) => {
                saw_timeout = err.kind() == io::ErrorKind::TimedOut;
            }
        }
    }

    let Some(tcp) = connected else {
        if !current() {
            return Ok(None);
        }
        return Err(if saw_timeout {
            "连接邮箱服务器超时"
        } else {
            "无法连接邮箱服务器"
        });
    };

    let _ = tcp.set_nodelay(true);
    tcp.set_read_timeout(Some(IO_TIMEOUT))
        .map_err(|_| "配置邮箱连接超时失败")?;
    tcp.set_write_timeout(Some(IO_TIMEOUT))
        .map_err(|_| "配置邮箱连接超时失败")?;

    if !current() {
        return Ok(None);
    }

    let stream = connector
        .connect(host, tcp)
        .map_err(|_| "邮箱安全证书校验失败")?;

    if !current() {
        return Ok(None);
    }

    let overall_deadline = (!live).then(|| Instant::now() + ONESHOT_DEADLINE);

    Ok(Some(TlsTransport {
        stream,
        current,
        read_timeout: IO_TIMEOUT,
        default_read_timeout: IO_TIMEOUT,
        overall_deadline,
        last_socket_timeout: Some(IO_TIMEOUT),
    }))
}

impl TlsTransport<'_> {
    fn check_active_and_deadline(&self) -> io::Result<Option<Instant>> {
        if !(self.current)() {
            // Must NOT use ErrorKind::Interrupted: BufRead::read_until retries on Interrupted.
            return Err(io::Error::new(io::ErrorKind::ConnectionAborted, "stopped"));
        }
        if let Some(deadline) = self.overall_deadline {
            if Instant::now() >= deadline {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "timeout"));
            }
            return Ok(Some(deadline));
        }
        Ok(None)
    }

    fn sync_read_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        let target = Some(timeout);
        if self.last_socket_timeout != target {
            self.stream.get_ref().set_read_timeout(target)?;
            self.last_socket_timeout = target;
        }
        Ok(())
    }
}

impl Read for TlsTransport<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let op_deadline = Instant::now() + self.read_timeout;
        loop {
            let overall = self.check_active_and_deadline()?;
            let effective = match overall {
                Some(deadline) => op_deadline.min(deadline),
                None => op_deadline,
            };
            let remaining = effective.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "timeout"));
            }

            let slice = remaining.min(CANCEL_SLICE);
            self.sync_read_timeout(slice)?;

            match self.stream.read(buf) {
                Ok(n) => return Ok(n),
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::TimedOut
                            | io::ErrorKind::WouldBlock
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(err) => return Err(err),
            }
        }
    }
}

impl Write for TlsTransport<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let _ = self.check_active_and_deadline()?;
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        let _ = self.check_active_and_deadline()?;
        self.stream.flush()
    }
}

impl SetReadTimeout for TlsTransport<'_> {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> imap::Result<()> {
        // Restore default_read_timeout when imap's Handle::timed_wait resets with None.
        self.read_timeout = timeout.unwrap_or(self.default_read_timeout);
        Ok(())
    }
}
