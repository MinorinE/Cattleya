use mailparse::body::Body;
use mailparse::{
    addrparse_header, parse_content_disposition, parse_content_type, parse_headers, parse_mail,
    DispositionType, MailAddr, MailHeaderMap, ParsedMail, SingleInfo,
};

pub(super) const HEADER_BUDGET: usize = 16 * 1024;
pub(super) const BODY_BUDGET: usize = 48 * 1024;
const MAX_MIME_DEPTH: usize = 8;
const MAX_SUBJECT_BYTES: usize = 512;
const MAX_SERVICE_CHARS: usize = 24;
const MAX_DOMAIN_CHARS: usize = 32;
const DEFAULT_SERVICE: &str = "邮件";

const RELAY_PREFIXES: &[&str] = &[
    "mail",
    "noreply",
    "no-reply",
    "notify",
    "notifications",
    "account",
    "accounts",
    "auth",
    "login",
    "security",
    "verify",
    "id",
    "sso",
    "msg",
    "bounce",
    "em",
    "email",
    "m",
    "info",
    "service",
    "support",
    "news",
    "e",
    "send",
];

const TWO_PART_SUFFIXES: &[&str] = &[
    ".com.cn", ".net.cn", ".org.cn", ".gov.cn", ".edu.cn", ".co.uk", ".ac.uk", ".co.jp",
    ".com.hk", ".com.tw",
];

const SUBJECT_HINTS: &[&str] = &[
    "验证码",
    "校验码",
    "动态码",
    "verification code",
    "security code",
    "one-time",
    "passcode",
    "otp",
    "code is",
];

pub(super) struct DecodedMessage {
    pub(super) subject: String,
    pub(super) plain: String,
    pub(super) html: String,
}

pub(super) fn should_fetch_body(header_bytes: &[u8]) -> bool {
    let capped = &header_bytes[..header_bytes.len().min(HEADER_BUDGET)];
    let Ok((headers, _)) = parse_headers(capped) else {
        return false;
    };
    if let Some(disp) = headers.get_first_value("Content-Disposition") {
        if parse_content_disposition(&disp).disposition == DispositionType::Attachment {
            return false;
        }
    }
    let Some(raw_ctype) = headers.get_first_value("Content-Type") else {
        return true;
    };
    let mimetype = parse_content_type(&raw_ctype).mimetype;
    mimetype == "text/plain"
        || mimetype == "text/html"
        || (mimetype.starts_with("multipart/") && mimetype != "multipart/encrypted")
}

pub(super) fn decode_message(header_bytes: &[u8], body_bytes: &[u8]) -> DecodedMessage {
    let capped_headers = trim_trailing_newlines(&header_bytes[..header_bytes.len().min(HEADER_BUDGET)]);
    let capped_body = &body_bytes[..body_bytes.len().min(BODY_BUDGET)];

    let mut raw = Vec::with_capacity(capped_headers.len() + 4 + capped_body.len());
    raw.extend_from_slice(capped_headers);
    if !capped_headers.is_empty() {
        raw.extend_from_slice(b"\r\n\r\n");
    } else {
        raw.extend_from_slice(b"\r\n");
    }
    raw.extend_from_slice(capped_body);

    let Ok(parsed) = parse_mail(&raw) else {
        let subject = parse_headers(capped_headers)
            .ok()
            .and_then(|(headers, _)| headers.get_first_value("Subject"))
            .map(|s| normalize_subject(&s))
            .unwrap_or_default();
        return DecodedMessage {
            subject,
            plain: String::new(),
            html: String::new(),
        };
    };

    let subject = parsed
        .headers
        .get_first_value("Subject")
        .map(|s| normalize_subject(&s))
        .unwrap_or_default();

    let mut plain = String::new();
    let mut html = String::new();
    collect_parts(&parsed, 0, &mut plain, &mut html);

    DecodedMessage {
        subject,
        plain,
        html,
    }
}

pub(super) fn detect_code(
    decoded: &DecodedMessage,
    detect: &dyn Fn(&str, &str) -> Option<String>,
) -> Option<String> {
    if !decoded.plain.is_empty() {
        if let Some(code) = accept_code(detect(&decoded.subject, &decoded.plain)) {
            return Some(code);
        }
    }
    if !decoded.html.is_empty() {
        if let Some(code) = accept_code(detect(&decoded.subject, &decoded.html)) {
            return Some(code);
        }
    }
    if decoded.plain.is_empty() && decoded.html.is_empty() && !decoded.subject.is_empty() {
        return accept_code(detect(&decoded.subject, ""));
    }
    None
}

fn accept_code(candidate: Option<String>) -> Option<String> {
    candidate.filter(|c| !c.trim().is_empty())
}

fn collect_parts(part: &ParsedMail<'_>, depth: usize, plain: &mut String, html: &mut String) {
    if depth > MAX_MIME_DEPTH {
        return;
    }
    if part.get_content_disposition().disposition == DispositionType::Attachment {
        return;
    }

    let mime = part.ctype.mimetype.as_str();
    if mime.starts_with("multipart/") {
        if mime == "multipart/encrypted" {
            return;
        }
        for sub in &part.subparts {
            if plain.len() >= BODY_BUDGET && html.len() >= BODY_BUDGET {
                break;
            }
            collect_parts(sub, depth + 1, plain, html);
        }
        return;
    }

    if mime == "text/plain" {
        if plain.len() >= BODY_BUDGET {
            return;
        }
        if let Some(text) = decode_text_part(part) {
            let cleaned = strip_plain_quotes(&text);
            append_with_budget(plain, &cleaned, BODY_BUDGET);
        }
    } else if mime == "text/html" {
        if html.len() >= BODY_BUDGET {
            return;
        }
        if let Some(text) = decode_text_part(part) {
            let cleaned = html_to_text(&text);
            append_with_budget(html, &cleaned, BODY_BUDGET);
        }
    }
}

fn decode_text_part(part: &ParsedMail<'_>) -> Option<String> {
    if let Ok(text) = part.get_body() {
        return Some(text);
    }
    // Recover valid prefix if a Base64 body was truncated by the 48 KiB partial fetch cap.
    if let Body::Base64(body) = part.get_body_encoded() {
        let mut cleaned = Vec::new();
        for &b in body.get_raw() {
            if b.is_ascii_alphanumeric() || b == b'+' || b == b'/' {
                cleaned.push(b);
            } else if b == b'=' {
                break;
            }
        }
        let aligned_len = (cleaned.len() / 4) * 4;
        if aligned_len == 0 {
            return None;
        }
        cleaned.truncate(aligned_len);
        let charset = sanitize_charset(&body.get_content_type().charset);
        let mut synthetic = format!(
            "Content-Type: text/plain; charset={charset}\r\nContent-Transfer-Encoding: base64\r\n\r\n"
        )
        .into_bytes();
        synthetic.extend_from_slice(&cleaned);
        if let Ok(reparsed) = parse_mail(&synthetic) {
            if let Ok(text) = reparsed.get_body() {
                return Some(text);
            }
        }
    }
    None
}

fn sanitize_charset(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 40 {
        return "utf-8";
    }
    if trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+'))
    {
        trimmed
    } else {
        "utf-8"
    }
}

pub(super) fn strip_plain_quotes(input: &str) -> String {
    let raw_lines: Vec<&str> = input.lines().collect();
    let mut kept = Vec::new();

    for (idx, line) in raw_lines.iter().enumerate() {
        let cleaned = strip_invisible_and_controls(line);
        let trimmed = cleaned.trim();
        if trimmed.starts_with('>') {
            continue;
        }
        let next_cleaned = raw_lines
            .get(idx + 1)
            .map(|l| strip_invisible_and_controls(l));
        let next_trimmed = next_cleaned.as_deref().map(str::trim);
        if is_quote_boundary(trimmed, next_trimmed) {
            break;
        }
        kept.push(cleaned);
    }

    normalize_lines(&kept.join("\n"), BODY_BUDGET)
}

fn is_quote_boundary(line: &str, next_line: Option<&str>) -> bool {
    if line.is_empty() {
        return false;
    }
    let lower = line.to_ascii_lowercase();
    if line.contains("---")
        && (lower.contains("original message")
            || lower.contains("forwarded message")
            || line.contains("原始邮件"))
    {
        return true;
    }
    if lower.starts_with("on ") && lower.ends_with("wrote:") {
        return true;
    }
    if line.starts_with('在') && (line.contains("写道：") || line.contains("写道:")) {
        return true;
    }
    if line.len() >= 20 && line.bytes().all(|b| b == b'_') {
        return true;
    }
    if let Some(next) = next_line {
        let next_lower = next.to_ascii_lowercase();
        let is_from = lower.starts_with("from:") || line.starts_with("发件人:") || line.starts_with("发件人：");
        let is_meta = next_lower.starts_with("sent:")
            || next_lower.starts_with("date:")
            || next.starts_with("发送时间:")
            || next.starts_with("发送时间：")
            || next.starts_with("时间:")
            || next.starts_with("时间：");
        if is_from && is_meta {
            return true;
        }
    }
    false
}

pub(super) fn html_to_text(html: &str) -> String {
    let mut out = String::new();
    let mut ignored_stack: Vec<String> = Vec::new();
    let mut idx = 0usize;
    let len = html.len();

    while idx < len && out.len() < BODY_BUDGET {
        let rest = &html[idx..];
        let Some(lt_rel) = rest.find('<') else {
            if ignored_stack.is_empty() {
                push_decoded_text(&mut out, rest);
            }
            break;
        };

        if ignored_stack.is_empty() && lt_rel > 0 {
            push_decoded_text(&mut out, &rest[..lt_rel]);
        }

        let tag_pos = idx + lt_rel;
        let after_lt = &html[tag_pos + 1..];

        if let Some(body) = after_lt.strip_prefix("!--") {
            if let Some(end_rel) = body.find("-->") {
                idx = tag_pos + 1 + 3 + end_rel + 3;
            } else {
                break;
            }
            continue;
        }

        if after_lt.starts_with('!') || after_lt.starts_with('?') {
            if let Some(end_rel) = find_tag_end(after_lt) {
                idx = tag_pos + 1 + end_rel + 1;
            } else {
                break;
            }
            continue;
        }

        let Some(gt_rel) = find_tag_end(after_lt) else {
            break;
        };
        let tag_inner = &after_lt[..gt_rel];
        idx = tag_pos + 1 + gt_rel + 1;

        let trimmed = tag_inner.trim();
        if trimmed.is_empty() {
            continue;
        }

        let (is_closing, body) = match trimmed.strip_prefix('/') {
            Some(b) => (true, b.trim_start()),
            None => (false, trimmed),
        };
        let is_self_closing = !is_closing && body.ends_with('/');
        let name_end = body
            .find(|c: char| c.is_ascii_whitespace() || c == '/')
            .unwrap_or(body.len());
        let tag_name = body[..name_end].to_ascii_lowercase();
        let attrs = if name_end < body.len() {
            &body[name_end..]
        } else {
            ""
        };

        if tag_name.is_empty() {
            continue;
        }

        if let Some(top) = ignored_stack.last() {
            let raw_text_ignored = is_raw_ignored_tag(top);
            if is_closing && &tag_name == top {
                ignored_stack.pop();
            } else if !is_closing && !is_self_closing && !raw_text_ignored && &tag_name == top {
                ignored_stack.push(tag_name);
            }
            continue;
        }

        if is_closing {
            if is_block_tag(&tag_name) {
                push_separator(&mut out, '\n');
            } else if tag_name == "td" || tag_name == "th" {
                push_separator(&mut out, ' ');
            }
            continue;
        }

        if is_active_ignored_container(&tag_name)
            || tag_name == "blockquote"
            || ((tag_name == "div" || tag_name == "section") && is_ignored_attr_block(attrs))
        {
            if !is_self_closing {
                ignored_stack.push(tag_name);
            }
            continue;
        }

        if is_block_tag(&tag_name) {
            push_separator(&mut out, '\n');
        } else if tag_name == "td" || tag_name == "th" {
            push_separator(&mut out, ' ');
        }
    }

    normalize_lines(&out, BODY_BUDGET)
}

fn find_tag_end(s: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (i, &b) in s.as_bytes().iter().enumerate() {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(i),
            None => {}
        }
    }
    None
}

fn is_raw_ignored_tag(tag: &str) -> bool {
    matches!(tag, "script" | "style" | "noscript" | "template")
}

fn is_active_ignored_container(tag: &str) -> bool {
    // Note: <embed> is a void tag in HTML5, so it must not be pushed onto the ignored stack.
    matches!(
        tag,
        "script"
            | "style"
            | "noscript"
            | "template"
            | "iframe"
            | "object"
            | "applet"
            | "svg"
            | "math"
            | "head"
    )
}

fn is_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "p" | "div"
            | "br"
            | "tr"
            | "li"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "hr"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "table"
            | "dt"
            | "dd"
            | "pre"
    )
}

fn is_ignored_attr_block(attrs: &str) -> bool {
    let bytes = attrs.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'/' {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let name = &attrs[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let val = if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                let v_start = i;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                let v = &attrs[v_start..i];
                if i < bytes.len() {
                    i += 1;
                }
                v
            } else {
                let v_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'/' {
                    i += 1;
                }
                &attrs[v_start..i]
            }
        } else {
            ""
        };

        if name.eq_ignore_ascii_case("class") || name.eq_ignore_ascii_case("id") {
            let lower = val.to_ascii_lowercase();
            if is_quote_marker(&lower) {
                return true;
            }
        } else if name.eq_ignore_ascii_case("style") {
            let compact: String = val
                .chars()
                .filter(|c| !c.is_ascii_whitespace())
                .map(|c| c.to_ascii_lowercase())
                .collect();
            if compact.contains("display:none") || compact.contains("visibility:hidden") {
                return true;
            }
        }
    }
    false
}

fn is_quote_marker(lower: &str) -> bool {
    const MARKERS: &[&str] = &[
        "gmail_quote",
        "gmail_extra",
        "yahoo_quoted",
        "moz-cite-prefix",
        "protonmail_quote",
        "zmail_extra",
        "foxmail_quote",
        "qqmail_quote",
        "divrplyfwdmsg",
        "appendonsend",
        "outlookmessageheader",
    ];
    MARKERS.iter().any(|m| lower.contains(m))
}

fn push_separator(out: &mut String, ch: char) {
    if out.len() >= BODY_BUDGET {
        return;
    }
    if ch == '\n' {
        if !out.ends_with('\n') && !out.is_empty() {
            out.push('\n');
        }
    } else if !out.is_empty() && !out.ends_with('\n') && !out.ends_with(' ') {
        out.push(' ');
    }
}

fn push_decoded_text(out: &mut String, text: &str) {
    let mut rest = text;
    while !rest.is_empty() && out.len() < BODY_BUDGET {
        let Some(amp) = rest.find('&') else {
            push_filtered_chunk(out, rest);
            break;
        };
        if amp > 0 {
            push_filtered_chunk(out, &rest[..amp]);
        }
        let after = &rest[amp + 1..];
        let search_limit = after.len().min(12);
        if let Some(semi) = after[..search_limit].find(';') {
            let entity = &after[..semi];
            if let Some(ch) = decode_html_entity(entity) {
                if !is_dropped_char(ch) {
                    push_char_bounded(out, ch, BODY_BUDGET);
                }
                rest = &after[semi + 1..];
                continue;
            }
        }
        push_char_bounded(out, '&', BODY_BUDGET);
        rest = after;
    }
}

fn decode_html_entity(entity: &str) -> Option<char> {
    if let Some(num) = entity.strip_prefix('#') {
        let code = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
            u32::from_str_radix(hex, 16).ok()?
        } else {
            num.parse::<u32>().ok()?
        };
        let ch = char::from_u32(code)?;
        return Some(ch);
    }
    match entity {
        "nbsp" => Some(' '),
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "ensp" => Some(' '),
        "emsp" => Some(' '),
        "thinsp" => Some(' '),
        "mdash" => Some('—'),
        "ndash" => Some('–'),
        "copy" => Some('©'),
        "reg" => Some('®'),
        "zwnj" | "zwj" => Some('\u{200B}'),
        _ => None,
    }
}

pub(super) fn extract_service(header_bytes: &[u8], code: &str) -> String {
    let capped = &header_bytes[..header_bytes.len().min(HEADER_BUDGET)];
    let Ok((headers, _)) = parse_headers(capped) else {
        return DEFAULT_SERVICE.to_string();
    };
    let Some(hdr) = headers
        .get_first_header("From")
        .or_else(|| headers.get_first_header("Sender"))
    else {
        return DEFAULT_SERVICE.to_string();
    };
    let Ok(addrs) = addrparse_header(hdr) else {
        return DEFAULT_SERVICE.to_string();
    };
    let Some(single) = first_single_addr(&addrs) else {
        return DEFAULT_SERVICE.to_string();
    };

    if let Some(name) = single.display_name.as_deref() {
        if let Some(safe) = safe_display_name(name, code) {
            return safe;
        }
    }
    if let Some(domain) = safe_domain(&single.addr, code) {
        return domain;
    }
    DEFAULT_SERVICE.to_string()
}

fn first_single_addr(addrs: &[MailAddr]) -> Option<&SingleInfo> {
    for addr in addrs {
        match addr {
            MailAddr::Single(info) => return Some(info),
            MailAddr::Group(group) => {
                if let Some(first) = group.addrs.first() {
                    return Some(first);
                }
            }
        }
    }
    None
}

fn safe_display_name(raw: &str, code: &str) -> Option<String> {
    let mut cleaned = String::new();
    let mut prev_space = true;
    for ch in raw.chars() {
        if is_format_or_control(ch) {
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space {
                cleaned.push(' ');
                prev_space = true;
            }
        } else {
            cleaned.push(ch);
            prev_space = false;
        }
    }
    let trimmed = cleaned.trim().trim_matches(|c| matches!(c, '"' | '\'')).trim();
    if trimmed.is_empty() {
        return None;
    }

    let lower = trimmed.to_ascii_lowercase();
    if trimmed.contains('@') || lower.contains("://") || lower.contains("www.") {
        return None;
    }
    if contains_code_hint(trimmed, code) {
        return None;
    }
    if has_digit_run(trimmed, 4) {
        return None;
    }
    if SUBJECT_HINTS.iter().any(|hint| lower.contains(hint)) {
        return None;
    }

    let result = truncate_chars(trimmed, MAX_SERVICE_CHARS);
    (!result.is_empty()).then_some(result)
}

fn safe_domain(addr: &str, code: &str) -> Option<String> {
    let (_, raw_domain) = addr.rsplit_once('@')?;
    let trimmed = raw_domain.trim().trim_end_matches('.');
    if trimmed.is_empty() || !trimmed.is_ascii() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let labels: Vec<&str> = lower.split('.').collect();
    if labels.len() < 2 {
        return None;
    }
    for label in &labels {
        if label.is_empty() {
            return None;
        }
        let bytes = label.as_bytes();
        if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
            return None;
        }
        if !bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        {
            return None;
        }
    }

    let min_labels = if TWO_PART_SUFFIXES.iter().any(|suf| lower.ends_with(suf)) {
        3
    } else {
        2
    };
    let mut start = 0usize;
    while labels.len().saturating_sub(start) > min_labels
        && RELAY_PREFIXES.contains(&labels[start])
    {
        start += 1;
    }

    let compact = labels[start..].join(".");
    if contains_code_hint(&compact, code) {
        return None;
    }
    let result = truncate_chars(&compact, MAX_DOMAIN_CHARS);
    (!result.is_empty()).then_some(result)
}

fn contains_code_hint(text: &str, code: &str) -> bool {
    let needle = code.trim();
    if needle.is_empty() {
        return false;
    }
    let text_lower = text.to_ascii_lowercase();
    let needle_lower = needle.to_ascii_lowercase();
    if text_lower.contains(&needle_lower) {
        return true;
    }
    let text_compact: String = text_lower
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '_'))
        .collect();
    let needle_compact: String = needle_lower
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '_'))
        .collect();
    !needle_compact.is_empty() && text_compact.contains(&needle_compact)
}

fn has_digit_run(text: &str, threshold: usize) -> bool {
    let mut run = 0usize;
    for b in text.bytes() {
        if b.is_ascii_digit() {
            run += 1;
            if run >= threshold {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

fn normalize_subject(raw: &str) -> String {
    let cleaned = strip_invisible_and_controls(raw);
    let mut out = String::new();
    let mut prev_space = true;
    for ch in cleaned.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                push_char_bounded(&mut out, ' ', MAX_SUBJECT_BYTES);
                prev_space = true;
            }
        } else {
            push_char_bounded(&mut out, ch, MAX_SUBJECT_BYTES);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

fn normalize_lines(raw: &str, max_bytes: usize) -> String {
    let mut out = String::new();
    let mut pending_blank = false;

    for line in raw.lines() {
        let mut norm = String::new();
        let mut prev_space = true;
        for ch in line.chars() {
            if is_dropped_char(ch) {
                continue;
            }
            if ch.is_whitespace() {
                if !prev_space {
                    norm.push(' ');
                    prev_space = true;
                }
            } else {
                norm.push(ch);
                prev_space = false;
            }
        }
        let trimmed = norm.trim();
        if trimmed.is_empty() {
            if !out.is_empty() {
                pending_blank = true;
            }
            continue;
        }
        if pending_blank && !out.is_empty() {
            if out.len() + 2 > max_bytes {
                break;
            }
            out.push('\n');
            out.push('\n');
        } else if !out.is_empty() {
            if out.len() + 1 > max_bytes {
                break;
            }
            out.push('\n');
        }
        pending_blank = false;
        let remain = max_bytes.saturating_sub(out.len());
        if remain == 0 {
            break;
        }
        out.push_str(truncate_utf8(trimmed, remain));
        if out.len() >= max_bytes {
            break;
        }
    }
    out
}

fn strip_invisible_and_controls(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if is_dropped_char(ch) {
            continue;
        }
        if ch == '\t' {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}

fn is_dropped_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}' | '\u{00AD}'
    ) || (ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
}

fn is_format_or_control(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{00AD}'
        )
}

fn push_filtered_chunk(out: &mut String, chunk: &str) {
    for ch in chunk.chars() {
        if is_dropped_char(ch) {
            continue;
        }
        if !push_char_bounded(out, ch, BODY_BUDGET) {
            break;
        }
    }
}

fn push_char_bounded(out: &mut String, ch: char, max_bytes: usize) -> bool {
    if out.len() + ch.len_utf8() > max_bytes {
        return false;
    }
    out.push(ch);
    true
}

fn append_with_budget(target: &mut String, chunk: &str, max_bytes: usize) {
    if chunk.is_empty() || target.len() >= max_bytes {
        return;
    }
    if !target.is_empty() {
        if target.len() + 1 > max_bytes {
            return;
        }
        target.push('\n');
    }
    let remain = max_bytes.saturating_sub(target.len());
    target.push_str(truncate_utf8(chunk, remain));
}

fn trim_trailing_newlines(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    while end > 0 && matches!(bytes[end - 1], b'\r' | b'\n') {
        end -= 1;
    }
    &bytes[..end]
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}
