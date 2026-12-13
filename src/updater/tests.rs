use super::*;

fn digest(parts: &[&[u8]]) -> Result<String> {
    let mut hash = Sha256::new()?;
    for part in parts { hash.add(part)?; }
    hash.finish()
}

fn fixture() -> String {
    let tag = "v1.10.1";
    let stem = format!("cattleya-{tag}-windows-x86_64");
    let asset = |name: &str| format!(
        r#"{{"name":"{name}","browser_download_url":"{DOWNLOAD}/{tag}/{name}","size":438,"digest":"sha256:{}"}}"#,
        "b".repeat(64));
    format!(r#"{{"draft":false,"prerelease":false,"tag_name":"{tag}","assets":[{},{},{}]}}"#,
        asset(&format!("{stem}.exe")), asset(&format!("{stem}.zip")), asset(SUMS))
}

#[test]
fn only_newer_stable_three_part_tags_are_accepted() -> Result<()> {
    assert!(version(TAG).is_some());
    assert!(version("v0.10.0") > version("v0.9.99"));
    for bad in ["0.3.1", "v1.0", "v1.2.3.4", "v1.0.3+meta", "v1.2.3-rc.1", "v1.02.3",
        "v4294967296.1.0", "v+1.0.2", "v1.2.3 ", "v1.2."] {
        assert!(version(bad).is_none(), "{bad}");
    }
    let body = fixture();
    assert!(Release::parse(&body, "v1.9.9")?.is_some());
    assert!(Release::parse(&body, "v1.10.1")?.is_none());
    assert!(Release::parse(&body, "v1.10.2")?.is_none());
    Ok(())
}

#[test]
fn api_labels_must_match_the_tag_repository_and_limits() {
    let data = fixture();
    for bad in [
        data.replace("false", "true"), data.replace("v1.10.1-windows", "v1.9.1-windows"),
        data.replace(SUMS, "hashes.txt"), data.replace("MinorinE/", "other/"),
        data.replace("x86_64", "arm64"), data.replace(":438", ":16777217"),
        data.replace("https://", "http://"), data.replace(".zip", ".exe"),
        data.replacen("\"tag_name\":", "\"tag_name\":\"v5.0.0\",\"tag_name\":", 1),
    ] {
        assert!(Release::parse(&bad, "v1.0.0").is_err());
    }
}

#[test]
fn manifest_requires_two_distinct_exact_lowercase_records() -> Result<()> {
    let release = Release::parse(&fixture(), "v1.0.0")?.ok_or_else(invalid)?;
    let hash = "b".repeat(64);
    let exe = format!("{hash}  {}", release.exe.name);
    let zip = format!("{hash}  {}", release.zip.name);
    let valid = format!("{zip}\r\n{exe}\r\n");
    assert_eq!(release.expected(&valid)?, hash);
    for bad in [
        format!("{exe}\n{exe}"), format!("{valid}{zip}"), zip, exe,
        valid.replace("  ", " "), valid.replace("  ", "   "),
        valid.replace(&hash, &hash.to_uppercase()), valid.replace(&hash, &"a".repeat(64)),
        valid.replace(&hash, &"b".repeat(63)), valid.replace(&hash, &"z".repeat(64)),
        valid.replace(".exe", ".exe.bak"), valid.replace("  ", "  ../"),
    ] {
        assert!(release.expected(&bad).is_err());
    }
    Ok(())
}

#[test]
fn streamed_bcrypt_matches_known_vectors() -> Result<()> {
    assert_eq!(digest(&[])?, "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    assert_eq!(digest(&[b"a", b"bc"])?, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    Ok(())
}

#[test]
fn every_redirect_must_remain_on_an_exact_https_asset_host() -> Result<()> {
    let url = format!("{DOWNLOAD}/v1.0.0/{SUMS}");
    assert_eq!(http::endpoint(LATEST, LATEST, 0)?.0, "api.github.com");
    assert!(http::endpoint(&url, &url, 0).is_ok());
    let cdn = "https://release-assets.githubusercontent.com/x?a=1%2F";
    assert_eq!(http::endpoint(&url, cdn, 1)?.1, "/x?a=1%2F");
    assert!(http::endpoint(&url, "https://objects.githubusercontent.com/x", 3).is_ok());
    assert!(http::endpoint(&url, cdn, 4).is_err());
    assert!(http::endpoint(LATEST, cdn, 1).is_err());
    assert!(http::endpoint(cdn, cdn, 0).is_err());
    for bad in ["http://objects.githubusercontent.com/x", "https://other@objects.githubusercontent.com/x",
        "https://github.com.evil/x", "https://objects.githubusercontent.com:443/x",
        "https://objects.githubusercontent.com.evil/x", "https://objects.githubusercontent.com//evil",
        "https://objects.githubusercontent.com/x#y", "https://objects.githubusercontent.com/x\r\nX: y",
        "https://objects.githubusercontent.com\\@evil/x", "https://github.com/other/x", "/somewhere",
        "https://github.com/MinorinE/Cattleya/releases/download/../../other",
    ] {
        assert!(http::endpoint(bad, bad, 0).is_err());
        assert!(http::endpoint(&url, bad, 1).is_err());
    }
    assert!(http::remaining(Instant::now()).is_err());
    Ok(())
}
