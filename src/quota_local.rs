//! Page 7 edits one named profile. The UI never receives an existing secret;
//! an explicitly imported developer key can only be saved for its original target.
use super::*;

#[derive(Clone, Default, PartialEq)]
pub(crate) struct EditableProvider {
    pub(crate) kind: String,
    pub(crate) enabled: bool,
    pub(crate) has_secret: bool,
    pub(crate) endpoint: String,
    pub(crate) exact_endpoint: bool,
    pub(crate) header: String,
    pub(crate) method: String,
    pub(crate) name: String,
    pub(crate) remaining_path: String,
    pub(crate) total_path: String,
    pub(crate) used_path: String,
    pub(crate) unit: String,
    pub(crate) reset_path: String,
}

impl EditableProvider {
    fn from_section(p: &Provider, has_secret: bool) -> Self {
        let exact_endpoint = p.kind() != "magpie" || !p.field("endpoint").is_empty();
        Self {
            kind: p.id.clone(),
            enabled: matches!(p.field("enabled").to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on"),
            has_secret,
            endpoint: if exact_endpoint { p.url() } else { p.field("base_url").into() },
            exact_endpoint,
            header: p.header().into(),
            method: p.method().into(),
            name: p.field("name").into(),
            remaining_path: p.field("remaining_path").into(),
            total_path: p.field("total_path").into(),
            used_path: p.field("used_path").into(),
            unit: p.field("unit").into(),
            reset_path: p.field("reset_path").into(),
        }
    }

    fn fields(&self) -> BTreeMap<String, String> {
        let base = self.kind == "magpie" && !self.exact_endpoint;
        let mut fields = BTreeMap::from([
            ("enabled".into(), self.enabled.to_string()),
            ("endpoint".into(), if base { String::new() } else { self.endpoint.trim().into() }),
            ("base_url".into(), if base { self.endpoint.trim().into() } else { String::new() }),
            ("header".into(), self.header.trim().into()),
            ("method".into(), self.method.trim().into()),
        ]);
        if self.kind == "custom" {
            for (key, value) in [
                ("name", &self.name), ("remaining_path", &self.remaining_path),
                ("total_path", &self.total_path), ("used_path", &self.used_path),
                ("reset_path", &self.reset_path), ("unit", &self.unit),
            ] {
                fields.insert(key.into(), value.trim().into());
            }
        }
        fields
    }

    fn section(&self) -> Provider {
        Provider { id: self.kind.clone(), fields: self.fields(), sealed: None }
    }

    pub(crate) fn destination(&self) -> String { self.section().url() }
}

pub(crate) struct PendingKey {
    binding: String,
    bytes: Sensitive<u8>,
}

pub(crate) struct LocalDetectResult {
    pub(crate) provider: Option<EditableProvider>,
    pub(crate) key: Option<PendingKey>,
    pub(crate) message: &'static str,
}

fn editable(path: &Path) -> Checked<Vec<EditableProvider>> {
    let input = ini_bytes(path)?;
    let ini = parse_ini(std::str::from_utf8(&input.0).map_err(|_| INI_ERROR)?)?;
    let vault = read_vault(&path.with_file_name("quota_secrets.dat"))?;
    let defaults = parse_ini(TEMPLATE)?;
    let mut result = Vec::with_capacity(PRESETS.len());
    for (kind, _) in PRESETS {
        let p = ini.sections.iter().chain(&defaults.sections).find(|p| p.id == kind).ok_or(INI_ERROR)?;
        let has_secret = ini.secrets.get(kind).copied() == Some(MARKER) && vault.contains_key(kind);
        result.push(EditableProvider::from_section(p, has_secret));
    }
    Ok(result)
}

pub(crate) fn load_editable_providers() -> Checked<Vec<EditableProvider>> {
    let _guard = MIGRATION.lock().map_err(|_| STORE_ERROR)?;
    editable(&config_path().map_err(|_| INI_ERROR)?)
}

pub(crate) fn save_editable_provider(
    p: &EditableProvider, new_key: String, detected: Option<PendingKey>,
) -> Checked<EditableProvider> {
    let key = Sensitive(new_key.into_bytes());
    let _guard = MIGRATION.lock().map_err(|_| STORE_ERROR)?;
    save_at(&config_path().map_err(|_| INI_ERROR)?, p, &key.0, detected, false)
}

pub(crate) fn clear_provider_secret(kind: &str) -> Checked<()> {
    let _guard = MIGRATION.lock().map_err(|_| STORE_ERROR)?;
    let path = config_path().map_err(|_| INI_ERROR)?;
    let p = EditableProvider { kind: kind.into(), ..Default::default() };
    save_at(&path, &p, &[], None, true).map(|_| ())
}

fn valid_key(key: &[u8]) -> bool {
    !key.is_empty() && key.len() <= 4096 && key != MARKER.as_bytes() && key.iter().all(u8::is_ascii_graphic)
}

fn exposes_key(field: &str, key: &[u8]) -> bool {
    field.as_bytes() == key || (key.len() >= 6 && field.as_bytes().windows(key.len()).any(|w| w == key))
}

fn save_at(
    path: &Path, p: &EditableProvider, typed: &[u8], detected: Option<PendingKey>, clear: bool,
) -> Checked<EditableProvider> {
    if !PRESETS.iter().any(|(kind, _)| *kind == p.kind) { return Err(INI_ERROR); }
    let mut section = p.section();
    if clear {
        section.fields.clear();
    } else {
        if section.fields.values().any(|v| v.chars().any(char::is_control))
            || !matches!(section.method().to_ascii_uppercase().as_str(), "GET" | "POST")
        { return Err(INI_ERROR); }
        if !section.header().eq_ignore_ascii_case("none") { header_prefix(section.header())?; }
        if p.enabled || !section.url().is_empty() || !typed.is_empty() || detected.is_some() {
            endpoint(&section.url())?;
        }
    }
    let binding = section.binding();
    let key = if !typed.is_empty() {
        Some(typed)
    } else if let Some(pending) = &detected {
        if pending.binding != binding { return Err("导入目标已改变，请重新读取或手动填写密钥"); }
        Some(pending.bytes.0.as_slice())
    } else { None };

    // A manual INI edit may contain plaintext. Reuse the original migration
    // rather than copying that text to another file during this save.
    let input = ini_bytes(path)?;
    let source = std::str::from_utf8(&input.0).map_err(|_| INI_ERROR)?;
    let ini = parse_ini(source)?;
    let vault = path.with_file_name("quota_secrets.dat");
    let before = read_vault(&vault)?;
    let mut after = before.clone();
    let replacing = (clear || key.is_some()).then_some(p.kind.as_str());
    migrate_secrets(&ini, &mut after, replacing)?;

    if clear {
        after.remove(&p.kind);
    } else if let Some(bytes) = key {
        if !valid_key(bytes) { return Err(KEY_ERROR); }
        if section.fields.values().any(|v| exposes_key(v, bytes)) {
            return Err("密钥只能填在密钥框中");
        }
        after.insert(p.kind.clone(), dpapi(bytes, &binding, true)?.0.clone());
    } else if ini.secrets.get(&p.kind).is_some_and(|v| !v.is_empty()) {
        // Validate the *new* binding, then immediately zero and discard the result.
        let sealed = after.get(&p.kind).ok_or(KEY_ERROR)?;
        dpapi(sealed, &binding, false).map_err(|_| "密钥与目标不符，请重填或先清除")?;
    } else {
        after.remove(&p.kind);
    }
    let has_secret = after.contains_key(&p.kind);
    if has_secret && section.header().eq_ignore_ascii_case("none") {
        return Err("无认证模式请先清除密钥");
    }
    section.fields.insert("api_key".into(), if has_secret { MARKER.into() } else { String::new() });
    let text = rewrite_section(&ini.clean, &p.kind, section.fields);
    if text.len() > 65536 || parse_ini(&text)?.clean != text { return Err(INI_ERROR); }
    if ini_bytes(path)?.0 != input.0 { return Err("配置已变更，请重新打开"); }
    if after != before { write_vault(&vault, &after)?; }
    if !ini_bytes(path).is_ok_and(|b| b.0 == input.0) || write_atomic(path, &text, true).is_err() {
        if after != before { write_vault(&vault, &before)?; }
        return Err(STORE_ERROR);
    }
    Ok(EditableProvider { has_secret, ..p.clone() })
}

// Preserve unrelated sections (including user-defined profiles), comments,
// line endings and any advanced fields the form does not edit.
fn rewrite_section(source: &str, id: &str, mut fields: BTreeMap<String, String>) -> String {
    let newline = if source.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = String::with_capacity(source.len());
    if source.starts_with('\u{feff}') { out.push('\u{feff}'); }
    let mut inside = false;
    let mut found = false;
    let append = |out: &mut String, fields: &mut BTreeMap<String, String>| {
        if !out.is_empty() && !out.ends_with('\n') { out.push_str(newline); }
        for (k, v) in std::mem::take(fields) {
            if !v.is_empty() || k == "api_key" { out.push_str(&format!("{k} = {v}{newline}")); }
        }
    };
    for raw in source.trim_start_matches('\u{feff}').split_inclusive('\n') {
        let line = raw.trim();
        if let Some(section) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            if inside { append(&mut out, &mut fields); }
            inside = section.trim().eq_ignore_ascii_case(id);
            found |= inside;
        } else if inside {
            if let Some((k, _)) = line.split_once('=') {
                let key = k.trim().to_ascii_lowercase();
                let key = match key.as_str() { "url" => "endpoint", "auth_header" => "header", k => k };
                if let Some(value) = fields.remove(key) {
                    out.push_str(&format!("{key} = {value}{newline}"));
                    continue;
                }
            }
        }
        out.push_str(raw);
    }
    if !found { out.push_str(&format!("{newline}[{id}]{newline}")); }
    if inside || !found { append(&mut out, &mut fields); }
    out
}

// Only reached by an explicit per-channel click. No service discovery, login
// storage or arbitrary environment-variable names from third-party config.
pub(crate) fn detect_local_provider(kind: &str) -> LocalDetectResult {
    let dir = |var| std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute());
    detect(kind, dir("USERPROFILE").as_deref(), dir("APPDATA").as_deref(), &|name| {
        std::env::var(name).ok().map(|s| Sensitive(s.into_bytes()))
    })
}

type ReadEnv<'a> = dyn Fn(&str) -> Option<Sensitive<u8>> + 'a;

fn detect(kind: &str, home: Option<&Path>, roaming: Option<&Path>, env: &ReadEnv<'_>) -> LocalDetectResult {
    let missing = LocalDetectResult {
        provider: None, key: None, message: "未检测到可用配置，请手动填写",
    };
    let codex = || {
        let bytes = ini_bytes(&home?.join(".codex/config.toml")).ok()?;
        from_toml(kind, std::str::from_utf8(&bytes.0).ok()?, env)
    };
    let json = |path: PathBuf, url_path: &str, key_path: Option<&str>| {
        let bytes = ini_bytes(&path).ok()?;
        let root = Json::parse(std::str::from_utf8(&bytes.0).ok()?)?;
        let url = root.text(url_path)?;
        let key = key_path.and_then(|path| root.text(path))
            .filter(|key| !key.contains('\\')).map(|key| Sensitive(key.as_bytes().to_vec()));
        candidate(kind, url, key, if kind == "claude" { Source::Claude } else { Source::Alma })
    };
    let pair = |address: &str, key: &str| {
        let bytes = env(address)?;
        let url = std::str::from_utf8(&bytes.0).ok()?;
        candidate(kind, url, env(key), Source::Env)
    };
    let alma = |node: &str| json(roaming?.join("Alma/config.json"), node, None);
    let result = match kind {
        "codex" => codex(),
        "claude" => pair("ANTHROPIC_BASE_URL", "ANTHROPIC_API_KEY").or_else(|| {
            let home = home?;
            json(home.join(".claude/settings.json"), "env.ANTHROPIC_BASE_URL", Some("env.ANTHROPIC_API_KEY"))
                .or_else(|| json(home.join(".claude.json"), "env.ANTHROPIC_BASE_URL", None))
        }),
        "deepseek" => match env("DEEPSEEK_BASE_URL") {
            Some(url) => std::str::from_utf8(&url.0).ok()
                .and_then(|s| candidate(kind, s, env("DEEPSEEK_API_KEY"), Source::Env)),
            None => codex().or_else(|| candidate(kind, "https://api.deepseek.com/user/balance",
                Some(env("DEEPSEEK_API_KEY")?), Source::Env)),
        },
        "magpie" => codex().or_else(|| alma("providers.magpie.base_url")),
        "antigravity" => pair("ANTIGRAVITY_ENDPOINT", "ANTIGRAVITY_API_KEY")
            .or_else(|| alma("providers.antigravity.endpoint")),
        "custom" => roaming.and_then(|dir| {
            let _guard = MIGRATION.lock().ok()?;
            let path = dir.join("Cattleya/quota.ini");
            let input = ini_bytes(&path).ok()?;
            let ini = parse_ini(std::str::from_utf8(&input.0).ok()?).ok()?;
            let section = ini.sections.iter().find(|p| p.id == "custom")?;
            if section.url().is_empty() { return None; }
            endpoint(&section.url()).ok()?;
            let stored = ini.secrets.get("custom").copied() == Some(MARKER)
                && read_vault(&dir.join("Cattleya/quota_secrets.dat")).ok()?.contains_key("custom");
            Some(LocalDetectResult {
                provider: Some(EditableProvider::from_section(section, stored)), key: None,
                message: "已读取 quota.ini 自定义配置，保存生效",
            })
        }),
        _ => None,
    };
    result.unwrap_or(missing)
}

enum Source { Claude, Alma, Env, Codex }

fn candidate(kind: &str, url: &str, key: Option<Sensitive<u8>>, source: Source) -> Option<LocalDetectResult> {
    let target = endpoint(url).ok()?;
    // Do not copy opaque URL parameters or credential-bearing links into a visible field.
    if url.contains(['?', '%']) || target.path.split('/').any(|s| s.len() > 48 || s.starts_with("sk-"))
        || key.as_ref().is_some_and(|k| exposes_key(url, &k.0))
    {
        return None;
    }
    let address = match (kind, url.trim_end_matches('/')) {
        ("deepseek", "https://api.deepseek.com" | "https://api.deepseek.com/v1") =>
            "https://api.deepseek.com/user/balance",
        _ => url,
    };
    let p = EditableProvider {
        kind: kind.into(), endpoint: address.into(), exact_endpoint: kind != "magpie",
        header: if kind == "claude" { "x-api-key" } else { "Authorization" }.into(),
        method: "GET".into(), ..Default::default()
    };
    let key = key.filter(|k| valid_key(&k.0)).map(|bytes| PendingKey { binding: p.section().binding(), bytes });
    let message = match (source, key.is_some()) {
        (Source::Env, true) if kind == "deepseek" && address == "https://api.deepseek.com/user/balance" =>
            "已读取环境变量密钥，使用 DeepSeek 官方接口",
        (Source::Env, true) => "已从环境变量读取地址与密钥，请核对后保存",
        (Source::Env, false) => "仅读取到环境变量地址，请补充密钥",
        (Source::Claude, true) => "已从 Claude 配置读取地址与密钥，请核对后保存",
        (Source::Claude, false) => "仅从 Claude 配置读取到地址，请补充密钥",
        (Source::Codex, true) => "已从 ~/.codex 读取地址与密钥，保存生效",
        (Source::Codex, false) => "仅读到 ~/.codex 地址，请核对并补密钥",
        (Source::Alma, _) => "仅从 Alma 读取到地址，请补充密钥",
    };
    Some(LocalDetectResult { provider: Some(p), key, message })
}

// A deliberately small TOML subset: single-line quoted scalar fields in
// [model_providers.<id>]. No expansion, command execution or regex scanning.
fn from_toml(kind: &str, text: &str, env: &ReadEnv<'_>) -> Option<LocalDetectResult> {
    let mut selected = None;
    let mut top = None;
    let mut table = "";
    let mut fields = BTreeMap::new();
    for raw in text.trim_start_matches('\u{feff}').lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') { continue; }
        if line.contains("\"\"\"") || line.contains("'''") { return None; }
        if line.starts_with('[') {
            table = line.split('#').next()?.trim().strip_prefix('[')?.strip_suffix(']')?.trim();
            continue;
        }
        let Some((name, value)) = line.split_once('=') else { continue };
        let name = name.trim();
        if !(table.is_empty() && matches!(name, "model_provider" | "openai_base_url" | "base_url")
            || table.starts_with("model_providers.") && matches!(name, "base_url" | "env_key")) {
            continue;
        }
        let value = value.trim();
        let quote = value.chars().next().filter(|&c| matches!(c, '\'' | '"'))?;
        let (v, tail) = value[1..].split_once(quote)?;
        if v.contains('\\') || !(tail.trim().is_empty() || tail.trim_start().starts_with('#')) { return None; }
        let old = if table.is_empty() {
            if name == "model_provider" { selected.replace(v) } else { top.replace(v) }
        } else {
            let id = table.strip_prefix("model_providers.")?.trim_matches(['"', '\'']);
            fields.insert((id, name), v)
        };
        if old.is_some() { return None; }
    }
    let id = if kind == "codex" { selected.unwrap_or("openai") } else { kind };
    let url = fields.get(&(id, "base_url")).copied().or_else(|| {
        if kind == "codex" && id == "openai" { top } else { None }
    })?;
    // A config file must not be able to name arbitrary process secrets. Only
    // accept the selected channel's own explicit developer-key reference.
    let key = match (kind, fields.get(&(id, "env_key")).copied()) {
        ("magpie", Some("MAGPIE_API_KEY")) => env("MAGPIE_API_KEY"),
        ("deepseek", Some("DEEPSEEK_API_KEY")) if matches!(url.trim_end_matches('/'), "https://api.deepseek.com" | "https://api.deepseek.com/v1" | "https://api.deepseek.com/user/balance") =>
            env("DEEPSEEK_API_KEY"),
        ("codex", Some("OPENAI_API_KEY")) if matches!(url.trim_end_matches('/'), "https://api.openai.com" | "https://api.openai.com/v1") =>
            env("OPENAI_API_KEY"),
        _ => None,
    };
    candidate(kind, url, key, Source::Codex)
}

#[cfg(test)]
mod tests {
    use super::*;

    type Test = Result<(), Box<dyn std::error::Error>>;

    fn fixture(name: &str) -> io::Result<PathBuf> {
        let dir = std::env::temp_dir().join(format!("cattleya-local-{name}-{}-{}",
            std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                .map_err(io::Error::other)?.as_nanos()));
        fs::create_dir(&dir)?;
        Ok(dir)
    }

    #[test]
    fn local_profiles_only_read_the_requested_configuration() -> Test {
        let dir = fixture("profiles")?;
        for folder in [".codex", ".claude", "Alma", "Cattleya"] { fs::create_dir(dir.join(folder))?; }
        let toml = r#"model_provider = "relay"
[model_providers.relay]
base_url = "https://relay.example/v1" # endpoint only
env_key = "OPENAI_API_KEY"
[model_providers.magpie]
base_url = 'https://mag.example'
env_key = 'MAGPIE_API_KEY'
[model_providers.deepseek]
base_url = "https://api.deepseek.com/v1"
env_key = "DEEPSEEK_API_KEY"
"#;
        fs::write(dir.join(".codex/config.toml"), toml)?;
        fs::write(dir.join(".claude/settings.json"),
            r#"{"env":{"ANTHROPIC_BASE_URL":"https://claude.example/quota","ANTHROPIC_API_KEY":"test-claude"}}"#)?;
        fs::write(dir.join("Cattleya/quota.ini"),
            "[custom]\nname=演示\nendpoint=https://usage.example/v1\nmethod=POST\nremaining_path=data.left\nheader=none\n")?;
        let read = |kind: &str| detect(kind, Some(&dir), Some(&dir), &|var| {
            let data = match var {
                "MAGPIE_API_KEY" | "DEEPSEEK_API_KEY" | "ANTIGRAVITY_API_KEY" => "test-only",
                "ANTIGRAVITY_ENDPOINT" => "http://127.0.0.1:7400/usage",
                "OPENAI_API_KEY" => panic!("a relay must not request a first-party key"),
                _ => return None,
            };
            Some(Sensitive(data.as_bytes().to_vec()))
        });
        for (kind, expected, has_key) in [
            ("codex", "https://relay.example/v1", false),
            ("claude", "https://claude.example/quota", true),
            ("deepseek", "https://api.deepseek.com/user/balance", true),
            ("magpie", "https://mag.example/api/usage/token", true),
            ("antigravity", "http://127.0.0.1:7400/usage", true),
            ("custom", "https://usage.example/v1", false),
        ] {
            let result = read(kind);
            let p = result.provider.ok_or(INI_ERROR)?;
            assert_eq!(p.destination(), expected);
            assert_eq!(result.key.is_some(), has_key);
            assert!(!p.has_secret && !result.message.contains("test-") && !result.message.contains("://"));
            if kind == "custom" { assert_eq!((p.method.as_str(), p.remaining_path.as_str()), ("POST", "data.left")); }
        }
        assert_eq!(fs::read_to_string(dir.join(".codex/config.toml"))?, toml);
        fs::write(dir.join(".codex/config.toml"), "[model_providers.magpie\nbase_url='https://wrong'\n")?;
        assert!(read("magpie").provider.is_none());
        fs::write(dir.join("Alma/config.json"), r#"{"providers":{"magpie":{"base_url":"https://m.example"}}}"#)?;
        let magpie = read("magpie");
        assert_eq!(magpie.provider.ok_or(INI_ERROR)?.endpoint, "https://m.example");
        assert!(magpie.key.is_none());
        fs::write(dir.join(".claude/settings.json"), "{invalid")?;
        assert!(read("claude").provider.is_none());
        fs::write(dir.join(".claude.json"),
            r#"{"env":{"ANTHROPIC_BASE_URL":"https://a.example","ANTHROPIC_AUTH_TOKEN":"ignore"}}"#)?;
        let claude = read("claude");
        assert_eq!(claude.provider.ok_or(INI_ERROR)?.endpoint, "https://a.example");
        assert!(claude.key.is_none());
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn no_implicit_scans_or_credential_pairing() {
        for (id, _) in PRESETS {
            assert!(detect(id, None, None, &|_| None).provider.is_none());
        }
        for input in [
            "base_url = 'https://x.example?api_key=test'",
            "base_url = 'http://example.com'",
            "base_url = 'https://user@example.com'",
            "base_url = 'https://x.example'\nbase_url = 'https://x.example'",
            "base_url = \"https://x.example",
        ] {
            assert!(from_toml("codex", input, &|_| None).is_none());
        }
        let config = "[model_providers.magpie]\nbase_url='https://example.com'\nenv_key='OTHER_SECRET'";
        let result = from_toml("magpie", config, &|_| panic!("untrusted reference"));
        assert!(result.is_some_and(|r| r.key.is_none()));
        assert!(candidate("codex", "https://example.com/test-only",
            Some(Sensitive(b"test-only".to_vec())), Source::Codex).is_none());
        let invalid = detect("deepseek", None, None, &|name| {
            let value = if name == "DEEPSEEK_BASE_URL" { "http://insecure.example" } else { "test-key" };
            Some(Sensitive(value.as_bytes().to_vec()))
        });
        assert!(invalid.provider.is_none());
    }

    #[test]
    fn editor_preserves_other_sections_and_never_rebinds_a_secret() -> Test {
        let dir = fixture("editor")?;
        let path = dir.join("quota.ini");
        let vault = dir.join("quota_secrets.dat");
        let extra = "[custom.second]\r\n; preserve\r\nenabled = false\r\nname = second\r\n";
        fs::write(&path, format!("{TEMPLATE}{extra}"))?;
        let profiles = editable(&path)?;
        assert_eq!(profiles.len(), 6);
        let mut saved = profiles[2].clone();
        saved.enabled = true;
        let key = b"test-only";
        let first = save_at(&path, &saved, key, None, false)?;
        assert!(first.has_secret && editable(&path)?[2].has_secret);
        let initial = read_vault(&vault)?;
        let encrypted = initial.get("deepseek").ok_or(KEY_ERROR)?;
        assert!(dpapi(encrypted, &saved.section().binding(), false)?.0.as_slice() == key);
        let mut changed = first.clone();
        changed.enabled = false;
        save_at(&path, &changed, &[], None, false)?;
        assert!(read_vault(&vault)? == initial);
        changed.endpoint = "https://different.example".into();
        assert!(save_at(&path, &changed, &[], None, false).is_err());
        let detected = candidate("deepseek", &first.endpoint, Some(Sensitive(key.to_vec())), Source::Env).ok_or(INI_ERROR)?;
        assert!(save_at(&path, &changed, &[], detected.key, false).is_err());
        changed.endpoint = first.endpoint.clone();
        changed.header = "x-api-key".into();
        assert!(save_at(&path, &changed, &[], None, false).is_err());
        changed.header = "x-api-key\napi_key=bad".into();
        assert!(save_at(&path, &changed, key, None, false).is_err());

        let detected = candidate("magpie", "https://m.example", Some(Sensitive(key.to_vec())), Source::Codex).ok_or(INI_ERROR)?;
        let magpie = detected.provider.ok_or(INI_ERROR)?;
        save_at(&path, &magpie, &[], detected.key, false)?;
        let text = fs::read_to_string(&path)?;
        assert!(text.ends_with(extra) && !text.contains("test-only"));
        assert_eq!(text.matches("api_key = <encrypted>").count(), 2);
        assert!(fs::read_to_string(&vault)?.find("test-only").is_none());
        save_at(&path, &magpie, &[], None, true)?;
        assert!(read_vault(&vault)? == initial);
        assert!(!editable(&path)?[3].has_secret);
        assert_eq!(fs::read_to_string(&path)?.matches("api_key = <encrypted>").count(), 1);
        fs::remove_dir_all(dir)?;
        Ok(())
    }
}
