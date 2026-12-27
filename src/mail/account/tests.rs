use super::*;
use std::collections::HashSet;

const FIXTURE_GUID: &str = "11111111-2222-3333-4444-555555555555";
const FIXTURE_GUID_ALT: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> io::Result<Self> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "cattleya-mail-account-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture_account(provider: Provider, address: &str) -> Account {
    let mut account = Account::new(provider);
    account.address = address.to_owned();
    if provider == Provider::Outlook {
        account.client_id = FIXTURE_GUID.to_owned();
    } else if provider == Provider::Custom {
        account.host = "imap.example.com".to_owned();
        account.port = 1993;
        account.webmail = "https://mail.example.com/inbox".to_owned();
    }
    account
}

#[test]
fn new_accounts_have_unique_nonzero_ids_and_fixed_presets() {
    let mut ids = HashSet::new();
    for _ in 0..32 {
        let a = Account::new(Provider::Qq);
        assert_ne!(a.id, 0);
        assert!(ids.insert(a.id));
        assert_eq!(a.port, 993);
    }

    let qq = Account::new(Provider::Qq);
    assert!(qq.provider == Provider::Qq);
    assert_eq!(qq.endpoint(), ("imap.qq.com", 993));
    assert_eq!(qq.inbox_url(), Some("https://mail.qq.com/"));

    let outlook = Account::new(Provider::Outlook);
    assert!(outlook.provider == Provider::Outlook);
    assert_eq!(outlook.endpoint(), ("outlook.office365.com", 993));
    assert_eq!(outlook.inbox_url(), Some("https://outlook.live.com/mail/"));

    let gmail = Account::new(Provider::Gmail);
    assert!(gmail.provider == Provider::Gmail);
    assert_eq!(gmail.endpoint(), ("imap.gmail.com", 993));
    assert_eq!(gmail.inbox_url(), Some("https://mail.google.com/"));

    let mut custom = Account::new(Provider::Custom);
    assert!(custom.provider == Provider::Custom);
    assert_eq!(custom.endpoint(), ("", 993));
    assert_eq!(custom.inbox_url(), None);
    custom.host = "imap.example.org".to_owned();
    custom.port = 994;
    custom.webmail = "https://webmail.example.org/app".to_owned();
    assert_eq!(custom.endpoint(), ("imap.example.org", 994));
    assert_eq!(custom.inbox_url(), Some("https://webmail.example.org/app"));
}

#[test]
fn validate_checks_address_provider_custom_endpoints_webmail_and_outlook_guid() {
    assert!(fixture_account(Provider::Qq, "user+tag@qq.com").validate().is_ok());
    assert!(fixture_account(Provider::Gmail, "user.name@gmail.com").validate().is_ok());
    assert!(fixture_account(Provider::Outlook, "user@outlook.com").validate().is_ok());
    assert!(fixture_account(Provider::Custom, "user@example.com").validate().is_ok());

    let mut custom_no_web = fixture_account(Provider::Custom, "user@example.com");
    custom_no_web.webmail.clear();
    assert!(custom_no_web.validate().is_ok());
    assert_eq!(custom_no_web.inbox_url(), None);

    let mut custom_port_web = fixture_account(Provider::Custom, "user@example.com");
    custom_port_web.webmail = "https://mail.example.com:8443/web".to_owned();
    assert!(custom_port_web.validate().is_ok());
    assert_eq!(
        custom_port_web.inbox_url(),
        Some("https://mail.example.com:8443/web")
    );

    let mut zero_id = fixture_account(Provider::Qq, "user@qq.com");
    zero_id.id = 0;
    assert_eq!(zero_id.validate().err(), Some(INVALID_ID));

    for bad_addr in [
        "",
        "no-at-sign",
        "a@@example.com",
        "@example.com",
        "user@",
        "user@localhost",
        "user@127.0.0.1",
        "user@example.local",
        "user name@example.com",
        "user\r\n@example.com",
        ".user@example.com",
        "user.@example.com",
        "user..two@example.com",
    ] {
        let a = fixture_account(Provider::Qq, bad_addr);
        assert_eq!(a.validate().err(), Some(INVALID_ADDRESS));
    }

    for bad_guid in [
        "",
        "00000000-0000-0000-0000-000000000000",
        "{11111111-2222-3333-4444-555555555555}",
        "11111111-2222-3333-4444-55555555555g",
        "11111111222233334444555555555555",
        " 11111111-2222-3333-4444-555555555555",
    ] {
        let mut a = fixture_account(Provider::Outlook, "user@outlook.com");
        a.client_id = bad_guid.to_owned();
        assert_eq!(a.validate().err(), Some(INVALID_CLIENT_ID));
    }

    for bad_host in [
        "",
        "localhost",
        "mail.local",
        "mail.internal",
        "127.0.0.1",
        "192.168.1.1",
        "[::1]",
        "::1",
        "https://imap.example.com",
        "imap.example.com:993",
        "imap.example.com/path",
        "-imap.example.com",
        "imap..example.com",
        "imap.example.com ",
    ] {
        let mut a = fixture_account(Provider::Custom, "user@example.com");
        a.host = bad_host.to_owned();
        assert_eq!(a.validate().err(), Some(INVALID_HOST));
    }

    let mut bad_port = fixture_account(Provider::Custom, "user@example.com");
    bad_port.port = 0;
    assert_eq!(bad_port.validate().err(), Some(INVALID_PORT));

    for bad_webmail in [
        "http://mail.example.com/",
        "HTTPS://mail.example.com/",
        "javascript:alert(1)",
        "file:///C:/Windows/win.ini",
        "https://127.0.0.1/",
        "https://localhost/",
        "https://mail.local/",
        "https://user@mail.example.com/",
        "https://mail.example.com/?token=1",
        "https://mail.example.com/#frag",
        "https://mail.example.com\\@evil.example/",
        "https://mail.example.com/../secret",
        "https://mail.example.com//double",
        "https://mail.example.com:0/inbox",
        "https://mail.example.com:08443/inbox",
        "https://mail.example.com/\r\nX: 1",
    ] {
        let mut a = fixture_account(Provider::Custom, "user@example.com");
        a.webmail = bad_webmail.to_owned();
        assert_eq!(a.validate().err(), Some(INVALID_WEBMAIL));
        assert_eq!(a.inbox_url(), None);
    }

    let mut puny = fixture_account(Provider::Custom, "user@xn--bcher-kva.de");
    puny.host = "imap.xn--bcher-kva.de".to_owned();
    puny.webmail = "https://mail.xn--bcher-kva.de/".to_owned();
    assert!(puny.validate().is_ok());
}

#[test]
fn same_login_detects_case_and_cross_provider_duplicates() {
    let qq = fixture_account(Provider::Qq, "Alice@QQ.COM");
    let qq_lower = fixture_account(Provider::Qq, "alice@qq.com");
    assert!(qq.same_login(&qq_lower));

    let mut custom_qq = fixture_account(Provider::Custom, "ALICE@qq.com");
    custom_qq.host = "IMAP.QQ.COM".to_owned();
    custom_qq.port = 993;
    assert!(qq.same_login(&custom_qq));

    custom_qq.port = 1993;
    assert!(!qq.same_login(&custom_qq));

    custom_qq.port = 993;
    custom_qq.host = "imap.example.com".to_owned();
    assert!(!qq.same_login(&custom_qq));

    let blank = Account::new(Provider::Qq);
    let blank2 = Account::new(Provider::Qq);
    assert!(!blank.same_login(&blank2));
}

#[test]
fn dpapi_seals_secret_and_binds_host_port_address_id_provider_and_client_id() -> Checked<()> {
    let mut custom = fixture_account(Provider::Custom, "user@example.com");
    assert_eq!(custom.secret().err(), Some(SECRET_MISSING));
    assert_eq!(custom.set_secret(b"bad\r\nvalue").err(), Some(SECRET_INVALID));
    assert_eq!(custom.set_secret(b"bad\0value").err(), Some(SECRET_INVALID));
    assert_eq!(custom.set_secret(b"   ").err(), Some(SECRET_INVALID));

    custom.set_secret(b"fixture-secret-only")?;
    assert!(!custom.sealed.is_empty());
    assert!(!custom
        .sealed
        .windows(b"fixture-secret-only".len())
        .any(|w| w == b"fixture-secret-only"));
    assert_eq!(custom.secret()?.0.as_slice(), b"fixture-secret-only");

    let mut changed_host = custom.clone();
    changed_host.host = "other.example.com".to_owned();
    assert_eq!(changed_host.secret().err(), Some(SECRET_ERROR));

    let mut changed_port = custom.clone();
    changed_port.port = 993;
    assert_eq!(changed_port.secret().err(), Some(SECRET_ERROR));

    let mut changed_addr = custom.clone();
    changed_addr.address = "other@example.com".to_owned();
    assert_eq!(changed_addr.secret().err(), Some(SECRET_ERROR));

    let mut changed_id = custom.clone();
    changed_id.id = changed_id.id.wrapping_add(1).max(1);
    assert_eq!(changed_id.secret().err(), Some(SECRET_ERROR));

    let mut changed_provider = custom.clone();
    changed_provider.provider = Provider::Qq;
    assert_eq!(changed_provider.secret().err(), Some(SECRET_ERROR));

    custom.set_secret(b"")?;
    assert!(custom.sealed.is_empty());
    assert_eq!(custom.secret().err(), Some(SECRET_MISSING));

    let mut outlook = fixture_account(Provider::Outlook, "user@outlook.com");
    assert_eq!(outlook.set_secret(b"bad token").err(), Some(SECRET_INVALID));
    outlook.set_secret(b"fixture-refresh-token-only")?;
    assert_eq!(outlook.secret()?.0.as_slice(), b"fixture-refresh-token-only");

    let mut changed_client = outlook.clone();
    changed_client.client_id = FIXTURE_GUID_ALT.to_owned();
    assert_eq!(changed_client.secret().err(), Some(SECRET_ERROR));
    Ok(())
}

#[test]
fn profile_load_save_reload_enforce_limits_uniqueness_and_refuse_corrupt_overwrite() -> Checked<()> {
    let dir = TempDir::new("profile").map_err(|_| STORE_ERROR)?;
    let path = dir.path(PROFILE_FILE);

    // First-run missing file defaults only for load(), never for reload().
    assert!(Profile::load_from(&path)?.accounts.is_empty());
    assert_eq!(Profile::reload_from(&path).err(), Some(MISSING_ERROR));
    assert!(!path.exists());

    // Saving an empty profile round-trips cleanly.
    Profile::default().save_to(&path)?;
    assert!(Profile::load_from(&path)?.accounts.is_empty());
    assert!(Profile::reload_from(&path)?.accounts.is_empty());

    // Mix sealed accounts and a valid unauthorized Outlook account.
    let mut qq = fixture_account(Provider::Qq, "one@qq.com");
    qq.live = true;
    qq.set_secret(b"fixture-qq-app-pass")?;
    let mut gmail = fixture_account(Provider::Gmail, "two@gmail.com");
    gmail.set_secret(b"fixture-gmail-app-pass")?;
    let outlook = fixture_account(Provider::Outlook, "three@outlook.com");
    let mut custom = fixture_account(Provider::Custom, "four@example.com");
    custom.set_secret(b"fixture-custom-pass")?;

    let profile = Profile {
        accounts: vec![qq.clone(), gmail.clone(), outlook.clone(), custom.clone()],
    };
    profile.save_to(&path)?;
    let disk = fs::read_to_string(&path).map_err(|_| PROFILE_ERROR)?;
    assert!(!disk.contains("fixture-qq-app-pass"));
    assert!(!disk.contains("fixture-gmail-app-pass"));
    assert!(!disk.contains("fixture-custom-pass"));

    let reloaded = Profile::reload_from(&path)?;
    assert_eq!(reloaded.accounts.len(), 4);
    assert_eq!(reloaded.accounts[0].id, qq.id);
    assert!(reloaded.accounts[0].live);
    assert_eq!(reloaded.accounts[0].secret()?.0.as_slice(), b"fixture-qq-app-pass");
    assert_eq!(reloaded.accounts[1].secret()?.0.as_slice(), b"fixture-gmail-app-pass");
    assert!(reloaded.accounts[2].sealed.is_empty());
    assert!(reloaded.accounts[2].provider == Provider::Outlook);
    assert_eq!(reloaded.accounts[3].secret()?.0.as_slice(), b"fixture-custom-pass");

    // Duplicate id and duplicate login are rejected.
    let mut dup_id = fixture_account(Provider::Gmail, "unique@gmail.com");
    dup_id.id = qq.id;
    assert_eq!(
        Profile { accounts: vec![qq.clone(), dup_id] }.save_to(&path).err(),
        Some(DUPLICATE_ID)
    );
    let dup_login = fixture_account(Provider::Qq, "ONE@qq.com");
    assert_eq!(
        Profile { accounts: vec![qq.clone(), dup_login] }.save_to(&path).err(),
        Some(DUPLICATE_ACCOUNT)
    );

    // Exactly 8 accounts allowed; 9 rejected.
    let eight: Vec<Account> = (0..MAX_ACCOUNTS)
        .map(|i| fixture_account(Provider::Qq, &format!("u{i}@qq.com")))
        .collect();
    Profile { accounts: eight.clone() }.save_to(&path)?;
    assert_eq!(Profile::reload_from(&path)?.accounts.len(), MAX_ACCOUNTS);

    let mut nine = eight;
    nine.push(fixture_account(Provider::Qq, "u8@qq.com"));
    assert_eq!(Profile { accounts: nine }.save_to(&path).err(), Some(TOO_MANY_ACCOUNTS));

    // Corrupt, empty, whitespace-only, tampered, and invalid-UTF-8 files must fail and never be overwritten.
    let safe_profile = Profile { accounts: vec![outlook] };
    let bad_payloads: [&[u8]; 9] = [
        b"",
        b"   \r\n\t\n",
        b"wrong-header\n",
        b"cattleya-mail-v1\n\n",
        b"cattleya-mail-v1\n1\tqq\tu@qq.com\t\t993\t\t\t0\n",
        b"cattleya-mail-v1\n1\tqq\tu@qq.com\t\t993\t\t\t0\tZZZZ\n",
        b"cattleya-mail-v1\n1\tqq\tu@qq.com\tevil.example.com\t993\t\t\t0\t\n",
        b"cattleya-mail-v1\n1\tqq\tu0@qq.com\t\t993\t\t\t0\t\n\
          2\tqq\tu1@qq.com\t\t993\t\t\t0\t\n\
          3\tqq\tu2@qq.com\t\t993\t\t\t0\t\n\
          4\tqq\tu3@qq.com\t\t993\t\t\t0\t\n\
          5\tqq\tu4@qq.com\t\t993\t\t\t0\t\n\
          6\tqq\tu5@qq.com\t\t993\t\t\t0\t\n\
          7\tqq\tu6@qq.com\t\t993\t\t\t0\t\n\
          8\tqq\tu7@qq.com\t\t993\t\t\t0\t\n\
          9\tqq\tu8@qq.com\t\t993\t\t\t0\t\n",
        &[0xff, 0xfe, 0x80],
    ];
    for (idx, payload) in bad_payloads.iter().enumerate() {
        let bad_path = dir.path(&format!("bad-{idx}.dat"));
        fs::write(&bad_path, payload).map_err(|_| STORE_ERROR)?;
        assert_eq!(Profile::load_from(&bad_path).err(), Some(PROFILE_ERROR));
        assert_eq!(Profile::reload_from(&bad_path).err(), Some(PROFILE_ERROR));
        assert_eq!(safe_profile.save_to(&bad_path).err(), Some(PROFILE_ERROR));
        let unchanged = fs::read(&bad_path).map_err(|_| PROFILE_ERROR)?;
        assert_eq!(unchanged.as_slice(), *payload);
    }
    Ok(())
}
