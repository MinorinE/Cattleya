use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use imap::extensions::idle::SetReadTimeout;
use imap::Authenticator;

use super::super::{Account, Incoming, Provider};
use super::auth::{ValidatedInputs, XOAuth2};
use super::mime;
use super::session;

fn base_time() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_760_000_000)
}

fn format_imap_date(secs: u64, space_pad_day: bool) -> String {
    // Simple deterministic dates used in synthetic fixtures:
    // 1_760_000_000 = 2025-10-09 08:53:20 UTC
    // 1_759_999_940 = 2025-10-09 08:52:20 UTC (60s ago)
    // 1_759_999_640 = 2025-10-09 08:47:20 UTC (360s ago, expired)
    // 1_760_000_015 = 2025-10-09 08:53:35 UTC (+15s skew)
    // 1_760_000_120 = 2025-10-09 08:55:20 UTC (+120s future)
    let prefix = if space_pad_day { " 9" } else { "09" };
    match secs {
        1_759_999_940 => format!("{prefix}-Oct-2025 08:52:20 +0000"),
        1_759_999_640 => format!("{prefix}-Oct-2025 08:47:20 +0000"),
        1_760_000_015 => format!("{prefix}-Oct-2025 08:53:35 +0000"),
        1_760_000_120 => format!("{prefix}-Oct-2025 08:55:20 +0000"),
        _ => format!("{prefix}-Oct-2025 08:53:20 +0000"),
    }
}

fn synthetic_detect(subject: &str, body: &str) -> Option<String> {
    let combined = format!("{subject}\n{body}");
    for marker in ["CODE:", "验证码：", "验证码:", "code is "] {
        if let Some(pos) = combined.find(marker) {
            let digits: String = combined[pos + marker.len()..]
                .chars()
                .skip_while(|c| c.is_whitespace())
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if digits.len() >= 4 && digits.len() <= 8 {
                return Some(digits);
            }
        }
    }
    None
}

enum ScriptStep {
    Reply(Vec<u8>),
    Error(io::ErrorKind),
}

type ScriptHandler = dyn FnMut(&str) -> Vec<ScriptStep>;

struct FakeState {
    commands: Vec<String>,
    pending_read: Vec<u8>,
    read_pos: usize,
    write_buf: Vec<u8>,
    greeting: Vec<u8>,
    greeting_queued: bool,
    steps: VecDeque<ScriptStep>,
    pending_err: Option<io::ErrorKind>,
    handler: Box<ScriptHandler>,
}

struct FakeStream {
    state: Rc<RefCell<FakeState>>,
}

impl FakeStream {
    fn new(
        greeting: impl AsRef<[u8]>,
        handler: impl FnMut(&str) -> Vec<ScriptStep> + 'static,
    ) -> (Self, Rc<RefCell<FakeState>>) {
        let state = Rc::new(RefCell::new(FakeState {
            commands: Vec::new(),
            pending_read: greeting.as_ref().to_vec(),
            read_pos: 0,
            write_buf: Vec::new(),
            greeting: greeting.as_ref().to_vec(),
            greeting_queued: true,
            steps: VecDeque::new(),
            pending_err: None,
            handler: Box::new(handler),
        }));
        (
            Self {
                state: Rc::clone(&state),
            },
            state,
        )
    }

    fn drain_steps(state: &mut FakeState) {
        while let Some(step) = state.steps.pop_front() {
            match step {
                ScriptStep::Reply(bytes) => {
                    state.pending_read.extend_from_slice(&bytes);
                }
                ScriptStep::Error(kind) => {
                    state.pending_err = Some(kind);
                    break;
                }
            }
        }
    }
}

impl Read for FakeStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut st = self.state.borrow_mut();
        if !st.greeting_queued {
            let greeting = st.greeting.clone();
            st.pending_read.extend_from_slice(&greeting);
            st.greeting_queued = true;
        }
        if st.read_pos >= st.pending_read.len() {
            Self::drain_steps(&mut st);
        }
        if st.read_pos < st.pending_read.len() {
            let avail = st.pending_read.len() - st.read_pos;
            let n = avail.min(buf.len());
            buf[..n].copy_from_slice(&st.pending_read[st.read_pos..st.read_pos + n]);
            st.read_pos += n;
            if st.read_pos == st.pending_read.len() {
                st.pending_read.clear();
                st.read_pos = 0;
            }
            return Ok(n);
        }
        if let Some(kind) = st.pending_err.take() {
            return Err(io::Error::new(kind, "fake error"));
        }
        Ok(0)
    }
}

impl Write for FakeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut st = self.state.borrow_mut();
        st.write_buf.extend_from_slice(buf);
        while let Some(pos) = st.write_buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = st.write_buf.drain(..=pos).collect();
            let text = String::from_utf8_lossy(&line)
                .trim_end_matches(&['\r', '\n'][..])
                .to_string();
            st.commands.push(text.clone());
            let mut next = (st.handler)(&text);
            st.steps.extend(next.drain(..));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl SetReadTimeout for FakeStream {
    fn set_read_timeout(&mut self, _timeout: Option<Duration>) -> imap::Result<()> {
        Ok(())
    }
}

fn tag_of(cmd: &str) -> &str {
    cmd.split_once(' ').map(|(t, _)| t).unwrap_or(cmd)
}

fn reply(bytes: impl AsRef<[u8]>) -> ScriptStep {
    ScriptStep::Reply(bytes.as_ref().to_vec())
}

fn literal_fetch(uid: u32, section: &str, data: &[u8]) -> Vec<u8> {
    let mut out = format!("* 1 FETCH (UID {uid} {section} {{{}}}\r\n", data.len()).into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(b")\r\n");
    out
}

fn test_config() -> session::Config {
    session::Config {
        idle_keepalive: Duration::from_millis(20),
        poll_interval: Duration::from_millis(5),
        sleep_slice: Duration::from_millis(2),
        rapid_idle_threshold: Duration::from_millis(500),
    }
}

fn sample_account(provider: Provider) -> Account {
    Account {
        id: 7,
        provider,
        address: "me@example.com".to_string(),
        host: "imap.example.com".to_string(),
        port: 993,
        webmail: String::new(),
        client_id: String::new(),
        live: false,
        sealed: Vec::new(),
    }
}

#[test]
fn validates_inputs_and_blocks_injection() {
    assert!(ValidatedInputs::parse("imap.example.com", 993, "me@example.com", Provider::Qq, b"secret-code").is_ok());
    assert!(ValidatedInputs::parse("imap.example.com\r\n", 993, "me@example.com", Provider::Qq, b"secret").is_err());
    assert!(ValidatedInputs::parse(".example.com", 993, "me@example.com", Provider::Qq, b"secret").is_err());
    assert!(ValidatedInputs::parse("bad..example.com", 993, "me@example.com", Provider::Qq, b"secret").is_err());
    assert!(ValidatedInputs::parse("-bad.example.com", 993, "me@example.com", Provider::Qq, b"secret").is_err());
    assert!(ValidatedInputs::parse("imap.example.com", 0, "me@example.com", Provider::Qq, b"secret").is_err());
    assert!(ValidatedInputs::parse("imap.example.com", 993, "me@example.com\r\n", Provider::Qq, b"secret").is_err());
    assert!(ValidatedInputs::parse("imap.example.com", 993, "me@example.com", Provider::Qq, b"bad\npass").is_err());
    assert!(ValidatedInputs::parse("imap.example.com", 993, "me@example.com", Provider::Outlook, b"tok\x01en").is_err());
    assert!(ValidatedInputs::parse("imap.example.com", 993, "me@example.com", Provider::Outlook, b"tok en").is_err());
    assert!(ValidatedInputs::parse("imap.example.com", 993, "me@example.com", Provider::Outlook, b"").is_err());
    assert!(ValidatedInputs::parse("imap.example.com", 993, "me@example.com", Provider::Gmail, b"").is_err());
    let huge = vec![b'a'; 16 * 1024 + 1];
    assert!(ValidatedInputs::parse("imap.example.com", 993, "me@example.com", Provider::Custom, &huge).is_err());
}

#[test]
fn xoauth2_sends_payload_once_then_empty_on_error_challenge() {
    let auth = XOAuth2::new("me@outlook.com", "short-token");
    assert_eq!(
        auth.process(b"").as_ref(),
        b"user=me@outlook.com\x01auth=Bearer short-token\x01\x01"
    );
    assert_eq!(auth.process(b"{\"status\":\"401\"}").as_ref(), b"");
}

#[test]
fn mime_decodes_multipart_strips_quotes_and_active_html() {
    let headers = concat!(
        "From: \"Acme Service\" <noreply@mail.acme.com>\r\n",
        "Subject: =?UTF-8?B?6aqM6K+B56CB6YCa55+l?=\r\n",
        "Content-Type: multipart/alternative; boundary=bnd\r\n",
    );
    let body = concat!(
        "--bnd\r\n",
        "Content-Type: text/plain; charset=utf-8\r\n",
        "Content-Transfer-Encoding: quoted-printable\r\n\r\n",
        "Hello=20world\r\n",
        "> quoted CODE: 111111\r\n",
        "-----Original Message-----\r\n",
        "CODE: 222222\r\n",
        "--bnd\r\n",
        "Content-Type: text/html; charset=utf-8\r\n\r\n",
        "<html><head><title>x</title></head><body>",
        "<script>var x='CODE: 333333';</script>",
        "<style>.a{display:none}</style>",
        "<div style=\"display:none\">CODE: 444444</div>",
        "<p>Your <a href=\"https://evil.invalid/?c=555555\">verify</a> CODE: <span>654321</span></p>",
        "<div class=\"gmail_quote\">CODE: 777777</div>",
        "<blockquote>CODE: 888888</blockquote>",
        "<div id=\"divRplyFwdMsg\">CODE: 999999</div>",
        "</body></html>\r\n",
        "--bnd--\r\n",
    );
    let decoded = mime::decode_message(headers.as_bytes(), body.as_bytes());
    assert_eq!(decoded.subject, "验证码通知");
    assert!(decoded.plain.contains("Hello world"));
    assert!(!decoded.plain.contains("111111"));
    assert!(!decoded.plain.contains("222222"));
    assert!(decoded.html.contains("654321"));
    assert!(!decoded.html.contains("evil.invalid"));
    assert!(!decoded.html.contains("333333"));
    assert!(!decoded.html.contains("444444"));
    assert!(!decoded.html.contains("555555"));
    assert!(!decoded.html.contains("777777"));
    assert!(!decoded.html.contains("888888"));
    assert!(!decoded.html.contains("999999"));
    assert_eq!(mime::detect_code(&decoded, &synthetic_detect).as_deref(), Some("654321"));
}

#[test]
fn mime_skips_binary_attachments_and_recovers_truncated_base64() {
    let binary_hdr = b"Content-Type: application/pdf; name=\"doc.pdf\"\r\n";
    assert!(!mime::should_fetch_body(binary_hdr));

    let att_hdr = b"Content-Type: text/plain\r\nContent-Disposition: attachment; filename=\"a.txt\"\r\n";
    assert!(!mime::should_fetch_body(att_hdr));

    let plain_hdr = b"Content-Type: text/plain; charset=utf-8\r\n";
    assert!(mime::should_fetch_body(plain_hdr));

    // Base64 of "CODE: 482910 ok" truncated mid-quantum at the end.
    let truncated_b64 = b"Q09ERTogNDgyOTEwIG9";
    let hdr = b"Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n";
    let decoded = mime::decode_message(hdr, truncated_b64);
    assert_eq!(mime::detect_code(&decoded, &synthetic_detect).as_deref(), Some("482910"));

    // Body budget cap enforced at 48 KiB.
    let big_body = vec![b'x'; mime::BODY_BUDGET + 4096];
    let decoded_big = mime::decode_message(plain_hdr, &big_body);
    assert!(decoded_big.plain.len() <= mime::BODY_BUDGET);

    // Chinese quote separator stripped.
    let zh = "正文内容\n--- 原始邮件 ---\nCODE: 123456";
    let stripped = mime::strip_plain_quotes(zh);
    assert!(stripped.contains("正文内容"));
    assert!(!stripped.contains("123456"));
}

#[test]
fn safe_service_label_never_leaks_code_address_or_subject() {
    let hdr_code_in_name = concat!(
        "From: \"验证码 123456\" <noreply@auth.mail.example.com.cn>\r\n",
        "Subject: Secret Subject 123456\r\n",
    );
    assert_eq!(
        mime::extract_service(hdr_code_in_name.as_bytes(), "123456"),
        "example.com.cn"
    );

    let hdr_addr_in_name = b"From: \"user@private.example\" <info@mail.service.org>\r\n";
    assert_eq!(
        mime::extract_service(hdr_addr_in_name, "654321"),
        "service.org"
    );

    let hdr_digits_in_name = b"From: \"Bank 9988\" <notify@bank.co.uk>\r\n";
    assert_eq!(
        mime::extract_service(hdr_digits_in_name, "112233"),
        "bank.co.uk"
    );

    let hdr_clean_name = b"From: \"GitHub\" <noreply@github.com>\r\n";
    assert_eq!(mime::extract_service(hdr_clean_name, "654321"), "GitHub");

    let hdr_missing = b"Subject: Only Subject 654321\r\n";
    assert_eq!(mime::extract_service(hdr_missing, "654321"), "邮件");
}

#[test]
fn internaldate_window_rejects_expired_future_and_missing() {
    let now = base_time();
    assert_eq!(
        session::validate_received(1_759_999_940, now),
        Some(UNIX_EPOCH + Duration::from_secs(1_759_999_940))
    );
    // Tiny future skew (15s) clamped to <= now.
    assert_eq!(session::validate_received(1_760_000_015, now), Some(now));
    // Expired (> 5 minutes).
    assert_eq!(session::validate_received(1_759_999_640, now), None);
    // Too far in future (> 30s).
    assert_eq!(session::validate_received(1_760_000_120, now), None);
}

#[test]
fn fake_imap_oneshot_reads_only_peek_and_skips_expired_normal_and_binary() {
    let recent_date = format_imap_date(1_759_999_940, true);
    let old_date = format_imap_date(1_759_999_640, false);

    let hdr_code = b"From: \"Acme\" <noreply@mail.acme.example>\r\nSubject: Verify\r\nContent-Type: text/plain; charset=utf-8\r\n";
    let body_code = b"Your verification code: 424242";
    let hdr_normal = b"From: \"News\" <news@acme.example>\r\nSubject: Weekly\r\nContent-Type: text/plain; charset=utf-8\r\n";
    let body_normal = b"Just a normal newsletter";
    let hdr_bin = b"From: \"Files\" <files@acme.example>\r\nSubject: PDF\r\nContent-Type: application/pdf\r\n";

    let (stream, state) = FakeStream::new("* OK Ready\r\n", move |cmd| {
        let tag = tag_of(cmd);
        if cmd.contains("LOGIN ") {
            vec![reply(format!("{tag} OK Logged in\r\n"))]
        } else if cmd.contains("EXAMINE ") {
            vec![reply(format!(
                "* 4 EXISTS\r\n* OK [UIDVALIDITY 99] ok\r\n* OK [UIDNEXT 14] ok\r\n{tag} OK [READ-ONLY] Done\r\n"
            ))]
        } else if cmd.contains(" FETCH ") && cmd.contains("INTERNALDATE") && !cmd.contains("BODY.PEEK") {
            vec![reply(format!(
                "* 1 FETCH (UID 10 INTERNALDATE \"{old_date}\")\r\n\
                 * 2 FETCH (UID 11 INTERNALDATE \"{recent_date}\")\r\n\
                 * 3 FETCH (UID 12 INTERNALDATE \"{recent_date}\")\r\n\
                 * 4 FETCH (UID 13)\r\n\
                 {tag} OK Done\r\n"
            ))]
        } else if cmd.contains("UID FETCH 11 ") && cmd.contains("HEADER.FIELDS") {
            vec![
                reply(literal_fetch(11, "BODY[HEADER.FIELDS (FROM SENDER SUBJECT CONTENT-TYPE CONTENT-TRANSFER-ENCODING CONTENT-DISPOSITION)]", hdr_normal)),
                reply(format!("{tag} OK Done\r\n")),
            ]
        } else if cmd.contains("UID FETCH 11 ") && cmd.contains("BODY.PEEK[TEXT]") {
            vec![
                reply(literal_fetch(11, "BODY[TEXT]<0>", body_normal)),
                reply(format!("{tag} OK Done\r\n")),
            ]
        } else if cmd.contains("UID FETCH 12 ") && cmd.contains("HEADER.FIELDS") {
            vec![
                reply(literal_fetch(12, "BODY[HEADER.FIELDS (FROM SENDER SUBJECT CONTENT-TYPE CONTENT-TRANSFER-ENCODING CONTENT-DISPOSITION)]", hdr_code)),
                reply(format!("{tag} OK Done\r\n")),
            ]
        } else if cmd.contains("UID FETCH 12 ") && cmd.contains("BODY.PEEK[TEXT]") {
            vec![
                reply(literal_fetch(12, "BODY[TEXT]<0>", body_code)),
                reply(format!("{tag} OK Done\r\n")),
            ]
        } else if cmd.contains("UID FETCH 13 ") && cmd.contains("HEADER.FIELDS") {
            vec![
                reply(literal_fetch(13, "BODY[HEADER.FIELDS (FROM SENDER SUBJECT CONTENT-TYPE CONTENT-TRANSFER-ENCODING CONTENT-DISPOSITION)]", hdr_bin)),
                reply(format!("{tag} OK Done\r\n")),
            ]
        } else if cmd.contains("LOGOUT") {
            vec![reply(format!("{tag} OK Bye\r\n"))]
        } else {
            vec![reply(format!("{tag} BAD unexpected\r\n"))]
        }
    });

    let account = sample_account(Provider::Qq);
    let Ok(inputs) = ValidatedInputs::parse("imap.example.com", 993, "me@example.com", Provider::Qq, b"auth-code") else {
        panic!("valid inputs rejected");
    };
    let mut delivered: Vec<Incoming> = Vec::new();
    let res = session::run(
        stream,
        &account,
        &inputs,
        false,
        &|| true,
        &mut |batch| delivered.extend(batch),
        &super::super::extract::detect,
        &base_time,
        test_config(),
    );
    assert!(res.is_ok());
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].identity, "7:99:12");
    assert_eq!(delivered[0].service, "Acme");
    assert_eq!(delivered[0].code, "424242");

    let cmds = &state.borrow().commands;
    assert!(cmds.iter().any(|c| c.contains("EXAMINE \"INBOX\"")));
    assert!(!cmds.iter().any(|c| c.contains("SELECT ")));
    assert!(!cmds.iter().any(|c| c.contains("STORE ")));
    assert!(!cmds.iter().any(|c| c.contains("BODY[")));
    assert!(!cmds.iter().any(|c| c.contains("UID FETCH 10 ")));
    assert!(!cmds.iter().any(|c| c.contains("UID FETCH 13 ")));
}

#[test]
fn fake_imap_outlook_xoauth2_rejection_returns_static_error() {
    let mut step = 0;
    let (stream, state) = FakeStream::new("* OK Outlook ready\r\n", move |cmd| {
        step += 1;
        match step {
            1 if cmd == "a1 AUTHENTICATE XOAUTH2" => vec![reply("+\r\n")],
            2 if !cmd.is_empty() => vec![reply("+ eyJzdGF0dXMiOiI0MDEifQ==\r\n")],
            3 if cmd.is_empty() => vec![reply("a1 NO AUTHENTICATE failed.\r\n")],
            _ => panic!("unexpected XOAUTH2 exchange at step {step}"),
        }
    });

    let account = sample_account(Provider::Outlook);
    let Ok(inputs) = ValidatedInputs::parse("outlook.office365.com", 993, "me@outlook.com", Provider::Outlook, b"expired-token") else {
        panic!("valid inputs rejected");
    };
    let res = session::run(
        stream,
        &account,
        &inputs,
        false,
        &|| true,
        &mut |_| {},
        &synthetic_detect,
        &base_time,
        test_config(),
    );
    assert_eq!(res, Err("Outlook 授权已失效，请重新授权"));
    assert_eq!(state.borrow().commands.len(), 3);
}

#[test]
fn fake_imap_live_baseline_then_idle_delivers_only_new_mail() {
    let active = Rc::new(Cell::new(true));
    let active_deliver = Rc::clone(&active);
    let active_check = Rc::clone(&active);
    let recent_date = format_imap_date(1_759_999_940, false);
    let hdr_new = b"From: \"NewSvc\" <noreply@newsvc.example>\r\nSubject: OTP\r\nContent-Type: text/plain; charset=utf-8\r\n";
    let body_new = b"CODE: 909192";

    let (stream, _state) = FakeStream::new("* OK Ready\r\n", move |cmd| {
        let tag = tag_of(cmd);
        if cmd.contains("LOGIN ") {
            vec![reply(format!("{tag} OK Logged in\r\n"))]
        } else if cmd.contains("EXAMINE ") {
            vec![reply(format!(
                "* 1 EXISTS\r\n* OK [UIDVALIDITY 55] ok\r\n* OK [UIDNEXT 21] ok\r\n{tag} OK [READ-ONLY] Done\r\n"
            ))]
        } else if cmd.contains(" FETCH 1 UID") {
            vec![reply(format!("* 1 FETCH (UID 20)\r\n{tag} OK Done\r\n"))]
        } else if cmd.contains("CAPABILITY") {
            vec![reply(format!("* CAPABILITY IMAP4rev1 IDLE\r\n{tag} OK Done\r\n"))]
        } else if cmd.contains(" IDLE") {
            vec![reply("+ idling\r\n* 2 EXISTS\r\n")]
        } else if cmd == "DONE" {
            vec![reply("a5 OK IDLE terminated\r\n")]
        } else if cmd.contains("UID SEARCH UID 21:*") {
            vec![reply(format!("* SEARCH 21\r\n{tag} OK Done\r\n"))]
        } else if cmd.contains("UID FETCH 21 (UID INTERNALDATE)") {
            vec![reply(format!(
                "* 2 FETCH (UID 21 INTERNALDATE \"{recent_date}\")\r\n{tag} OK Done\r\n"
            ))]
        } else if cmd.contains("UID FETCH 21 ") && cmd.contains("HEADER.FIELDS") {
            vec![
                reply(literal_fetch(21, "BODY[HEADER.FIELDS (FROM SENDER SUBJECT CONTENT-TYPE CONTENT-TRANSFER-ENCODING CONTENT-DISPOSITION)]", hdr_new)),
                reply(format!("{tag} OK Done\r\n")),
            ]
        } else if cmd.contains("UID FETCH 21 ") && cmd.contains("BODY.PEEK[TEXT]") {
            vec![
                reply(literal_fetch(21, "BODY[TEXT]<0>", body_new)),
                reply(format!("{tag} OK Done\r\n")),
            ]
        } else if cmd.contains("LOGOUT") {
            vec![reply(format!("{tag} OK Bye\r\n"))]
        } else {
            vec![reply(format!("{tag} BAD unexpected\r\n"))]
        }
    });

    let account = sample_account(Provider::Gmail);
    let Ok(inputs) = ValidatedInputs::parse("imap.gmail.com", 993, "me@example.com", Provider::Gmail, b"app-pass") else {
        panic!("valid inputs rejected");
    };
    let mut batches: Vec<Vec<Incoming>> = Vec::new();
    let res = session::run(
        stream,
        &account,
        &inputs,
        true,
        &|| active_check.get(),
        &mut |batch| {
            let done = !batch.is_empty();
            batches.push(batch);
            if done {
                active_deliver.set(false);
            }
        },
        &synthetic_detect,
        &base_time,
        test_config(),
    );
    assert!(res.is_ok());
    assert_eq!(batches.len(), 2);
    assert!(batches[0].is_empty());
    assert_eq!(batches[1].len(), 1);
    assert_eq!(batches[1][0].identity, "7:55:21");
    assert_eq!(batches[1][0].code, "909192");
}

#[test]
fn fake_imap_live_falls_back_to_polling_when_idle_unsupported() {
    let active = Rc::new(Cell::new(true));
    let active_deliver = Rc::clone(&active);
    let active_check = Rc::clone(&active);
    let noop_count = Rc::new(Cell::new(0u32));
    let noop_cb = Rc::clone(&noop_count);
    let recent_date = format_imap_date(1_759_999_940, false);
    let hdr_new = b"From: \"PollSvc\" <noreply@poll.example>\r\nSubject: Code\r\nContent-Type: text/plain; charset=utf-8\r\n";
    let body_new = b"CODE: 314159";

    let (stream, _state) = FakeStream::new("* OK Ready\r\n", move |cmd| {
        let tag = tag_of(cmd);
        if cmd.contains("LOGIN ") {
            vec![reply(format!("{tag} OK Logged in\r\n"))]
        } else if cmd.contains("EXAMINE ") {
            vec![reply(format!(
                "* 0 EXISTS\r\n* OK [UIDVALIDITY 77] ok\r\n* OK [UIDNEXT 1] ok\r\n{tag} OK [READ-ONLY] Done\r\n"
            ))]
        } else if cmd.contains("CAPABILITY") {
            vec![reply(format!("* CAPABILITY IMAP4rev1\r\n{tag} OK Done\r\n"))]
        } else if cmd.contains("NOOP") {
            noop_cb.set(noop_cb.get() + 1);
            vec![reply(format!("{tag} OK Done\r\n"))]
        } else if cmd.contains("UID SEARCH UID 1:*") {
            vec![reply(format!("* SEARCH 1\r\n{tag} OK Done\r\n"))]
        } else if cmd.contains("UID FETCH 1 (UID INTERNALDATE)") {
            vec![reply(format!(
                "* 1 FETCH (UID 1 INTERNALDATE \"{recent_date}\")\r\n{tag} OK Done\r\n"
            ))]
        } else if cmd.contains("UID FETCH 1 ") && cmd.contains("HEADER.FIELDS") {
            vec![
                reply(literal_fetch(1, "BODY[HEADER.FIELDS (FROM SENDER SUBJECT CONTENT-TYPE CONTENT-TRANSFER-ENCODING CONTENT-DISPOSITION)]", hdr_new)),
                reply(format!("{tag} OK Done\r\n")),
            ]
        } else if cmd.contains("UID FETCH 1 ") && cmd.contains("BODY.PEEK[TEXT]") {
            vec![
                reply(literal_fetch(1, "BODY[TEXT]<0>", body_new)),
                reply(format!("{tag} OK Done\r\n")),
            ]
        } else if cmd.contains("LOGOUT") {
            vec![reply(format!("{tag} OK Bye\r\n"))]
        } else {
            vec![reply(format!("{tag} BAD unexpected\r\n"))]
        }
    });

    let account = sample_account(Provider::Custom);
    let Ok(inputs) = ValidatedInputs::parse("imap.custom.example", 993, "me@custom.example", Provider::Custom, b"pw") else {
        panic!("valid inputs rejected");
    };
    let mut batches: Vec<Vec<Incoming>> = Vec::new();
    let res = session::run(
        stream,
        &account,
        &inputs,
        true,
        &|| active_check.get(),
        &mut |batch| {
            let done = !batch.is_empty();
            batches.push(batch);
            if done {
                active_deliver.set(false);
            }
        },
        &synthetic_detect,
        &base_time,
        test_config(),
    );
    assert!(res.is_ok());
    assert!(noop_count.get() >= 1);
    assert_eq!(batches.len(), 2);
    assert!(batches[0].is_empty());
    assert_eq!(batches[1][0].code, "314159");
}

#[test]
fn fake_imap_live_handles_idle_no_response_and_network_error() {
    // Part 1: IDLE advertised but rejected with NO -> falls back to NOOP polling.
    let active = Rc::new(Cell::new(true));
    let active_check = Rc::clone(&active);
    let active_noop = Rc::clone(&active);
    let idle_attempts = Rc::new(Cell::new(0u32));
    let idle_cb = Rc::clone(&idle_attempts);
    let noop_hits = Rc::new(Cell::new(0u32));
    let noop_cb = Rc::clone(&noop_hits);
    let idle_tag = Rc::new(RefCell::new(String::new()));
    let idle_tag_cb = Rc::clone(&idle_tag);

    let (idle_stream, _idle_state) = FakeStream::new("* OK Ready\r\n", move |cmd| {
        let tag = tag_of(cmd);
        if cmd.contains("LOGIN ") {
            vec![reply(format!("{tag} OK Logged in\r\n"))]
        } else if cmd.contains("EXAMINE ") {
            vec![reply(format!(
                "* 0 EXISTS\r\n* OK [UIDVALIDITY 88] ok\r\n* OK [UIDNEXT 1] ok\r\n{tag} OK [READ-ONLY] Done\r\n"
            ))]
        } else if cmd.contains("CAPABILITY") {
            vec![reply(format!("* CAPABILITY IMAP4rev1 IDLE\r\n{tag} OK Done\r\n"))]
        } else if cmd.contains(" IDLE") {
            idle_cb.set(idle_cb.get() + 1);
            *idle_tag_cb.borrow_mut() = tag.to_string();
            vec![reply(format!("{tag} NO IDLE disabled\r\n"))]
        } else if cmd == "DONE" {
            let t = idle_tag_cb.borrow().clone();
            vec![reply(format!("{t} BAD not idling\r\n"))]
        } else if cmd.contains("NOOP") {
            noop_cb.set(noop_cb.get() + 1);
            active_noop.set(false);
            vec![reply(format!("{tag} OK Done\r\n"))]
        } else if cmd.contains("UID SEARCH UID 1:*") {
            vec![reply(format!("* SEARCH\r\n{tag} OK Done\r\n"))]
        } else if cmd.contains("LOGOUT") {
            vec![reply(format!("{tag} OK Bye\r\n"))]
        } else {
            vec![reply(format!("{tag} BAD unexpected\r\n"))]
        }
    });
    let account = sample_account(Provider::Qq);
    let Ok(inputs) = ValidatedInputs::parse("imap.qq.com", 993, "me@qq.com", Provider::Qq, b"pw") else {
        panic!("valid inputs rejected");
    };
    let mut ready_seen = false;
    let res_idle = session::run(
        idle_stream,
        &account,
        &inputs,
        true,
        &|| active_check.get(),
        &mut |batch| {
            if batch.is_empty() {
                ready_seen = true;
            }
        },
        &synthetic_detect,
        &base_time,
        test_config(),
    );
    assert!(res_idle.is_ok());
    assert!(ready_seen);
    assert_eq!(idle_attempts.get(), 1);
    assert_eq!(noop_hits.get(), 1);

    // Part 2: server returns Timeout on read -> static Chinese error, no retry loop.
    let (stream, state) = FakeStream::new("* OK Ready\r\n", |cmd| {
        let tag = tag_of(cmd);
        if cmd.contains("LOGIN ") {
            vec![ScriptStep::Error(io::ErrorKind::TimedOut)]
        } else {
            vec![reply(format!("{tag} BAD unexpected\r\n"))]
        }
    });
    let res = session::run(
        stream,
        &account,
        &inputs,
        false,
        &|| true,
        &mut |_| {},
        &synthetic_detect,
        &base_time,
        test_config(),
    );
    assert_eq!(res, Err("邮箱连接超时"));
    assert_eq!(state.borrow().commands.len(), 1);

    // Part 3: current() == false exits cleanly without sending LOGIN.
    let (stream2, state2) = FakeStream::new("* OK Ready\r\n", |cmd| {
        let tag = tag_of(cmd);
        vec![reply(format!("{tag} BAD unexpected\r\n"))]
    });
    let res2 = session::run(
        stream2,
        &account,
        &inputs,
        false,
        &|| false,
        &mut |_| {},
        &synthetic_detect,
        &base_time,
        test_config(),
    );
    assert!(res2.is_ok());
    assert!(state2.borrow().commands.is_empty());
}
