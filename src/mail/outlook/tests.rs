use super::*;

const FIXTURE_GUID: &str = "11111111-2222-3333-4444-555555555555";

fn outlook_account() -> Account {
    let mut a = Account::new(Provider::Outlook);
    a.address = "user+tag@outlook.com".to_owned();
    a.client_id = FIXTURE_GUID.to_owned();
    a
}

fn send_local(port: u16, payload: &[u8]) -> io::Result<String> {
    let mut stream = TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], port)))?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    if payload.is_empty() {
        let _ = stream.shutdown(std::net::Shutdown::Write);
        return Ok(String::new());
    }
    stream.write_all(payload)?;
    stream.flush()?;
    let mut reply = String::new();
    let _ = stream.read_to_string(&mut reply);
    Ok(reply)
}

#[test]
fn pkce_s256_matches_rfc7636_vector_and_random_tokens_are_distinct() -> Checked<()> {
    let verifier = b"dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    assert_eq!(
        pkce_challenge(verifier)?,
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );

    assert_eq!(base64url_no_pad(b"").0.as_slice(), b"");
    assert_eq!(base64url_no_pad(b"f").0.as_slice(), b"Zg");
    assert_eq!(base64url_no_pad(b"fo").0.as_slice(), b"Zm8");
    assert_eq!(base64url_no_pad(b"foo").0.as_slice(), b"Zm9v");
    assert_eq!(base64url_no_pad(&[0xfb, 0xff, 0xfe]).0.as_slice(), b"-__-");
    assert_eq!(base64url_no_pad(&[0u8; 24]).0.len(), 32);
    assert_eq!(base64url_no_pad(&[0u8; 32]).0.len(), 43);

    let v1 = random_base64url(32)?;
    let v2 = random_base64url(32)?;
    assert_eq!(v1.0.len(), 43);
    assert_eq!(v2.0.len(), 43);
    assert_ne!(v1.0.as_slice(), v2.0.as_slice());
    assert!(v1.0.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')));

    let s1 = random_base64url(24)?;
    let s2 = random_base64url(24)?;
    assert_eq!(s1.0.len(), 32);
    assert_ne!(s1.0.as_slice(), s2.0.as_slice());
    Ok(())
}

#[test]
fn authorize_url_and_token_bodies_use_fixed_endpoints_pkce_and_no_client_secret() -> Checked<()> {
    assert_eq!(TOKEN_HOST, "login.microsoftonline.com");
    assert_eq!(TOKEN_PORT, 443);
    assert_eq!(TOKEN_PATH, "/consumers/oauth2/v2.0/token");
    assert_eq!(SECURE_FLAG, 0x0080_0000);
    assert_eq!(DISABLE_OPTION, 63);
    assert_eq!(DISABLE_FEATURES, 7);
    assert_eq!(
        SCOPE,
        "https://outlook.office.com/IMAP.AccessAsUser.All offline_access"
    );

    let account = outlook_account();
    let redirect = "http://localhost:49152";
    let url = build_authorize_url(
        &account,
        redirect,
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM",
        b"state-fixture-123",
    )?;
    assert!(url.starts_with(
        "https://login.microsoftonline.com/consumers/oauth2/v2.0/authorize?"
    ));
    assert!(url.contains(&format!("client_id={FIXTURE_GUID}")));
    assert!(url.contains("response_type=code"));
    assert!(url.contains("response_mode=query"));
    assert!(url.contains("redirect_uri=http%3A%2F%2Flocalhost%3A49152"));
    assert!(url.contains("scope=https%3A%2F%2Foutlook.office.com%2FIMAP.AccessAsUser.All%20offline_access"));
    assert!(url.contains("state=state-fixture-123"));
    assert!(url.contains("code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"));
    assert!(url.contains("code_challenge_method=S256"));
    assert!(url.contains("login_hint=user%2Btag%40outlook.com"));
    assert!(!url.contains("client_secret"));

    assert!(build_authorize_url(&account, "http://localhost:0", "chal", b"st").is_err());
    assert!(build_authorize_url(&account, "https://evil.example/cb", "chal", b"st").is_err());

    let exchange = build_code_exchange_body(
        &account,
        b"auth-code-fixture",
        redirect,
        b"dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk",
    )?;
    let ex_text = std::str::from_utf8(&exchange.0).map_err(|_| BAD_RESPONSE)?;
    assert!(ex_text.contains("grant_type=authorization_code"));
    assert!(ex_text.contains("code=auth-code-fixture"));
    assert!(ex_text.contains("code_verifier=dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"));
    assert!(ex_text.contains("redirect_uri=http%3A%2F%2Flocalhost%3A49152"));
    assert!(ex_text.contains("scope=https%3A%2F%2Foutlook.office.com%2FIMAP.AccessAsUser.All%20offline_access"));
    assert!(!ex_text.contains("client_secret"));

    let refresh = build_refresh_body(&account, b"refresh-fixture+token/abc")?;
    let rf_text = std::str::from_utf8(&refresh.0).map_err(|_| BAD_RESPONSE)?;
    assert!(rf_text.contains("grant_type=refresh_token"));
    assert!(rf_text.contains("refresh_token=refresh-fixture%2Btoken%2Fabc"));
    assert!(rf_text.contains("scope=https%3A%2F%2Foutlook.office.com%2FIMAP.AccessAsUser.All%20offline_access"));
    assert!(!rf_text.contains("client_secret"));

    let mut qq = Account::new(Provider::Qq);
    qq.address = "user@qq.com".to_owned();
    assert_eq!(build_authorize_url(&qq, redirect, "c", b"s").err(), Some(NOT_OUTLOOK));
    assert_eq!(build_code_exchange_body(&qq, b"c", redirect, b"v").err(), Some(NOT_OUTLOOK));
    assert_eq!(build_refresh_body(&qq, b"r").err(), Some(NOT_OUTLOOK));
    Ok(())
}

#[test]
fn callback_parser_validates_method_host_path_state_duplicates_and_errors() {
    let port = 51234u16;
    let state = b"expected-state";
    let ok = format!(
        "GET /?code=abc%2D123&state=expected-state HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"
    );
    match parse_callback_head(ok.as_bytes(), port, state) {
        CallbackOutcome::Code(code) => assert_eq!(code.0.as_slice(), b"abc-123"),
        _ => panic!("expected valid code"),
    }

    let ok_v4 = format!(
        "GET /?code=xyz&state=expected-state HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"
    );
    assert!(matches!(
        parse_callback_head(ok_v4.as_bytes(), port, state),
        CallbackOutcome::Code(_)
    ));

    let ok_v6 = format!(
        "GET /?code=xyz&state=expected-state HTTP/1.1\r\nHost: [::1]:{port}\r\n\r\n"
    );
    assert!(matches!(
        parse_callback_head(ok_v6.as_bytes(), port, state),
        CallbackOutcome::Code(_)
    ));

    let favicon = format!("GET /favicon.ico HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n");
    assert!(matches!(
        parse_callback_head(favicon.as_bytes(), port, state),
        CallbackOutcome::IgnoreFavicon
    ));

    let denied = format!(
        "GET /?error=access_denied&state=expected-state HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"
    );
    assert!(matches!(
        parse_callback_head(denied.as_bytes(), port, state),
        CallbackOutcome::Cancelled
    ));

    let forged_denied = format!(
        "GET /?error=access_denied&state=wrong HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"
    );
    assert!(matches!(
        parse_callback_head(forged_denied.as_bytes(), port, state),
        CallbackOutcome::Error(BAD_STATE)
    ));

    for bad in [
        format!("POST /?code=a&state=expected-state HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"),
        format!("GET /other?code=a&state=expected-state HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"),
        format!("GET /?code=a&state=expected-state HTTP/1.1\r\nHost: evil.example:{port}\r\n\r\n"),
        "GET /?code=a&state=expected-state HTTP/1.1\r\n\r\n".to_owned(),
        format!("GET /?code=a&state=expected-state HTTP/1.1\r\nHost: localhost:{port}\r\nHost: localhost:{port}\r\n\r\n"),
        format!("GET /?code=a HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"),
        format!("GET /?code=a&state=wrong HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"),
        format!("GET /?code=a&state=expected-state&state=expected-state HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"),
        format!("GET /?code=a&code=b&state=expected-state HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"),
        format!("GET /?code=a&error=access_denied&state=expected-state HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"),
        format!("GET /?code=%ZZ&state=expected-state HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"),
        format!("GET /?code=a+b&state=expected-state HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"),
        format!("GET /?code=a&state=expected-state#frag HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"),
    ] {
        assert!(matches!(
            parse_callback_head(bad.as_bytes(), port, state),
            CallbackOutcome::Error(_)
        ));
    }

    let oversized = vec![b'A'; MAX_CALLBACK_BYTES + 1];
    assert!(matches!(
        parse_callback_head(&oversized, port, state),
        CallbackOutcome::Error(BAD_CALLBACK)
    ));
}

#[test]
fn loopback_listener_handles_preconnect_favicon_code_cancel_timeout_and_bad_state() -> Checked<()> {
    let listener = bind_loopback()?;
    let port = listener.port;
    let state = b"loopback-state-xyz";
    let worker = thread::spawn(move || -> (io::Result<String>, io::Result<String>, io::Result<String>) {
        let preconnect = send_local(port, b"");
        let fav_req = format!("GET /favicon.ico HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n");
        let favicon = send_local(port, fav_req.as_bytes());
        let cb_req = format!(
            "GET /?code=secret-code-fixture&state=loopback-state-xyz HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"
        );
        let callback = send_local(port, cb_req.as_bytes());
        (preconnect, favicon, callback)
    });
    let code = wait_callback(&listener, state, &|| true, Duration::from_secs(3))?;
    assert_eq!(code.0.as_slice(), b"secret-code-fixture");
    let (_, favicon_reply, callback_reply) = worker.join().map_err(|_| LISTENER_ERROR)?;
    assert!(favicon_reply.map_err(|_| LISTENER_ERROR)?.starts_with("HTTP/1.1 404"));
    let ok_reply = callback_reply.map_err(|_| LISTENER_ERROR)?;
    assert!(ok_reply.starts_with("HTTP/1.1 200 OK"));
    assert!(ok_reply.contains("Cache-Control: no-store"));
    assert!(ok_reply.contains("Content-Security-Policy: default-src 'none'"));
    assert!(!ok_reply.contains("secret-code-fixture"));
    assert!(!ok_reply.contains("loopback-state-xyz"));

    let bad_listener = bind_loopback()?;
    let bad_port = bad_listener.port;
    let bad_worker = thread::spawn(move || {
        let req = format!(
            "GET /?code=x&state=wrong HTTP/1.1\r\nHost: localhost:{bad_port}\r\n\r\n"
        );
        send_local(bad_port, req.as_bytes())
    });
    assert_eq!(
        wait_callback(&bad_listener, state, &|| true, Duration::from_secs(2)).err(),
        Some(BAD_STATE)
    );
    let bad_reply = bad_worker.join().map_err(|_| LISTENER_ERROR)?.map_err(|_| LISTENER_ERROR)?;
    assert!(bad_reply.starts_with("HTTP/1.1 400 Bad Request"));

    let deny_listener = bind_loopback()?;
    let deny_port = deny_listener.port;
    let deny_worker = thread::spawn(move || {
        let req = format!(
            "GET /?error=access_denied&state=loopback-state-xyz HTTP/1.1\r\nHost: localhost:{deny_port}\r\n\r\n"
        );
        send_local(deny_port, req.as_bytes())
    });
    assert_eq!(
        wait_callback(&deny_listener, state, &|| true, Duration::from_secs(2)).err(),
        Some(CANCELLED)
    );
    let _ = deny_worker.join();

    let cancel_listener = bind_loopback()?;
    assert_eq!(
        wait_callback(&cancel_listener, state, &|| false, Duration::from_secs(2)).err(),
        Some(CANCELLED)
    );
    assert_eq!(
        wait_callback(&cancel_listener, state, &|| true, Duration::from_millis(60)).err(),
        Some(TIMEOUT)
    );
    Ok(())
}

#[test]
fn preflight_rejects_cancelled_non_outlook_and_invalid_refresh_without_io() {
    let outlook = outlook_account();
    assert_eq!(authorize(&outlook, &|| false).err(), Some(CANCELLED));
    assert_eq!(access(&outlook, b"refresh-fixture", &|| false).err(), Some(CANCELLED));

    let mut qq = Account::new(Provider::Qq);
    qq.address = "user@qq.com".to_owned();
    assert_eq!(authorize(&qq, &|| true).err(), Some(NOT_OUTLOOK));
    assert_eq!(access(&qq, b"refresh-fixture", &|| true).err(), Some(NOT_OUTLOOK));

    let mut bad_outlook = Account::new(Provider::Outlook);
    bad_outlook.address = "user@outlook.com".to_owned();
    bad_outlook.client_id = "not-a-guid".to_owned();
    assert!(authorize(&bad_outlook, &|| true).is_err());
    assert!(access(&bad_outlook, b"refresh-fixture", &|| true).is_err());

    for bad_refresh in [&b""[..], b"bad\r\nrefresh", b"has space"] {
        assert_eq!(access(&outlook, bad_refresh, &|| true).err(), Some(BAD_REFRESH));
    }
}

#[test]
fn token_response_parser_validates_bearer_scope_rotation_and_errors() -> Checked<()> {
    let body = br#"{"token_type":"Bearer","scope":"https:\/\/outlook.office.com\/IMAP.AccessAsUser.All offline_access","expires_in":3600,"access_token":"acc\/1","refresh_token":"ref-1"}"#;
    let refresh = parse_authorize_response(200, body)?;
    assert_eq!(refresh.0.as_slice(), b"ref-1");

    let (acc_same, rotated_none) = parse_access_response(200, body, b"ref-1")?;
    assert_eq!(acc_same.0.as_slice(), b"acc/1");
    assert!(rotated_none.is_none());

    let (acc_new, rotated_some) = parse_access_response(200, body, b"ref-old")?;
    assert_eq!(acc_new.0.as_slice(), b"acc/1");
    match rotated_some {
        Some(next) => assert_eq!(next.0.as_slice(), b"ref-1"),
        None => panic!("expected rotated refresh token"),
    }

    let no_refresh = br#"{"token_type":"bearer","scope":"IMAP.AccessAsUser.All offline_access","access_token":"acc-2"}"#;
    assert_eq!(parse_authorize_response(200, no_refresh).err(), Some(BAD_RESPONSE));
    let (acc2, rot2) = parse_access_response(200, no_refresh, b"ref-keep")?;
    assert_eq!(acc2.0.as_slice(), b"acc-2");
    assert!(rot2.is_none());

    let null_refresh = br#"{"token_type":"Bearer","scope":"https://outlook.office.com/IMAP.AccessAsUser.All","access_token":"acc-3","refresh_token":null}"#;
    assert_eq!(parse_authorize_response(200, null_refresh).err(), Some(BAD_RESPONSE));
    assert!(parse_access_response(200, null_refresh, b"ref-keep")?.1.is_none());

    for bad_body in [
        &br#"{"token_type":"Basic","scope":"https://outlook.office.com/IMAP.AccessAsUser.All","access_token":"a","refresh_token":"r"}"#[..],
        br#"{"token_type":"Bearer","access_token":"a","refresh_token":"r"}"#,
        br#"{"token_type":"Bearer","scope":"User.Read","access_token":"a","refresh_token":"r"}"#,
        br#"{"token_type":"Bearer","scope":"https://evil.example/IMAP.AccessAsUser.All","access_token":"a","refresh_token":"r"}"#,
        br#"{"token_type":"Bearer","scope":"https://outlook.office.com/IMAP.AccessAsUser.All","expires_in":0,"access_token":"a","refresh_token":"r"}"#,
        br#"{"token_type":"Bearer","scope":"https://outlook.office.com/IMAP.AccessAsUser.All","expires_in":-5,"access_token":"a","refresh_token":"r"}"#,
        br#"{"token_type":"Bearer","scope":"https://outlook.office.com/IMAP.AccessAsUser.All","expires_in":"bad","access_token":"a","refresh_token":"r"}"#,
        br#"{"token_type":"Bearer","scope":"https://outlook.office.com/IMAP.AccessAsUser.All","access_token":"a b","refresh_token":"r"}"#,
        br#"{"token_type":"Bearer","scope":"https://outlook.office.com/IMAP.AccessAsUser.All","access_token":"a","refresh_token":""}"#,
        br#"{"token_type":"Bearer","scope":"https://outlook.office.com/IMAP.AccessAsUser.All","access_token":"a","access_token":"b","refresh_token":"r"}"#,
        br#"{"token\u005ftype":"Bearer","scope":"https://outlook.office.com/IMAP.AccessAsUser.All","access_token":"a","refresh_token":"r"}"#,
        br#"[]"#,
    ] {
        assert!(parse_authorize_response(200, bad_body).is_err());
    }

    assert_eq!(parse_authorize_response(302, b"").err(), Some(BAD_RESPONSE));
    assert_eq!(parse_authorize_response(400, br#"{"error":"invalid_grant"}"#).err(), Some(AUTH_EXPIRED));
    assert_eq!(parse_authorize_response(400, br#"{"error":"unauthorized_client"}"#).err(), Some(CLIENT_ERROR));
    assert_eq!(parse_authorize_response(400, br#"{"error":"invalid_scope"}"#).err(), Some(SCOPE_ERROR));
    assert_eq!(parse_authorize_response(400, br#"{"error":"access_denied"}"#).err(), Some(CANCELLED));
    assert_eq!(parse_authorize_response(429, b"").err(), Some(LIMITED));
    assert_eq!(parse_authorize_response(500, b"").err(), Some(NETWORK));
    Ok(())
}
