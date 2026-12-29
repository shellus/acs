use acs_core::{
    config::{normalize_proxy, proxy_env},
    history, Agent, Client, CustomFields, Mode, Roots, Session, Store, WindowState,
};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{cell::RefCell, fs, path::Path};

fn fixture() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(Roots::under(dir.path()));
    for path in [&store.roots.codex, &store.roots.claude] {
        fs::create_dir_all(path).unwrap();
    }
    (dir, store)
}
fn custom(session: &mut Session) -> String {
    let mut draft = session.original.clone();
    draft.codex.mode = Mode::Custom;
    let id = draft.codex.add(Mode::Custom, "example API", None).unwrap();
    draft.codex.custom_fields.insert(
        id.clone(),
        CustomFields {
            provider_name: "example provider".into(),
            base_url: "https://api.example.com/v1".into(),
            api_key: "example-key".into(),
            model: "example-model".into(),
            effort: "medium".into(),
            ..Default::default()
        },
    );
    session.save(&session.view().revision, &draft).unwrap();
    id
}
fn official(session: &mut Session) -> String {
    let mut draft = session.original.clone();
    draft.codex.mode = Mode::Official;
    let id = draft
        .codex
        .add(Mode::Official, "example account", None)
        .unwrap();
    session.save(&session.view().revision, &draft).unwrap();
    id
}
fn credentials() -> Value {
    json!({"auth_mode":"chatgpt","tokens":{"access_token":"example-access","refresh_token":"example-refresh","account_id":"example-account","id_token":"example-id"}})
}
fn read(store: &Store, path: &str) -> String {
    fs::read_to_string(store.roots.codex.join(path)).unwrap()
}
fn seed_rollout(store: &Store) -> String {
    fs::create_dir_all(store.roots.codex.join("sessions")).unwrap();
    let input = "{\"type\":\"session_meta\",\"payload\":{\"model_provider\":\"old\",\"name\":\"example\"}}\r\n{\"type\":\"event_msg\",\"payload\":\"example\"}\n";
    fs::write(store.roots.codex.join("sessions/example.jsonl"), input).unwrap();
    input.into()
}
fn database(store: &Store, filename: &str, fail: bool) -> Connection {
    let path = store.roots.codex.join(filename);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = Connection::open(path).unwrap();
    db.execute_batch("CREATE TABLE threads (model_provider TEXT); INSERT INTO threads VALUES ('old'),(NULL); CREATE TABLE local_thread_catalog (model_provider TEXT); INSERT INTO local_thread_catalog VALUES ('old');").unwrap();
    if fail {
        db.execute_batch("CREATE TRIGGER fail BEFORE UPDATE ON threads BEGIN SELECT RAISE(ABORT, 'example failure'); END;").unwrap();
    }
    db
}

#[test]
fn saving_claude_preserves_invalid_unchanged_codex() {
    let (_dir, store) = fixture();
    let config = "model_provider = \"custom\"\n[model_providers.custom]\nbase_url = \"https://codex.example.com\"\n";
    let auth = "{\"auth_mode\":\"apikey\",\"OPENAI_API_KEY\":\"example-codex-key\"}";
    fs::write(store.roots.codex.join("config.toml"), config).unwrap();
    fs::write(store.roots.codex.join("auth.json"), auth).unwrap();
    let mut session = Session::open(store.clone()).unwrap();
    let mut draft = session.original.clone();
    draft.claude.mode = Mode::Custom;
    let id = draft
        .claude
        .add(Mode::Custom, "example Claude", None)
        .unwrap();
    draft.claude.custom_fields.insert(
        id,
        CustomFields {
            base_url: "https://claude.example.com".into(),
            api_key: "example-claude-key".into(),
            model: "example-model".into(),
            ..Default::default()
        },
    );
    session
        .save_for(&session.view().revision, &draft, Agent::Claude)
        .unwrap();
    session
        .save_for(
            &session.view().revision,
            &session.original.clone(),
            Agent::Claude,
        )
        .unwrap();
    assert_eq!(read(&store, "config.toml"), config);
    assert_eq!(read(&store, "auth.json"), auth);
    assert!(!store.roots.codex.join(".env").exists());
    let settings: Value = serde_json::from_str(
        &fs::read_to_string(store.roots.claude.join("settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        settings["env"]["ANTHROPIC_BASE_URL"],
        "https://claude.example.com"
    );
    session
        .launch_settings_for(&session.view().revision, &session.original, Agent::Claude)
        .unwrap();
}

#[test]
fn opening_and_drafts_do_not_write() {
    let (_dir, store) = fixture();
    let session = Session::open(store.clone()).unwrap();
    let before = store.snapshot().unwrap();
    let mut draft = session.original.clone();
    let id = draft.codex.add(Mode::Custom, "example", None).unwrap();
    draft.codex.delete(Mode::Custom, &id).unwrap();
    assert_eq!(before, store.snapshot().unwrap());
    assert!(!store.roots.acs.exists());
}
#[test]
fn saves_never_repair_and_launch_never_saves() {
    let (_dir, store) = fixture();
    let input = seed_rollout(&store);
    let mut s = Session::open(store.clone()).unwrap();
    custom(&mut s);
    assert_eq!(read(&store, "sessions/example.jsonl"), input);
    let before = store.snapshot().unwrap();
    let settings = s.launch_settings(&s.view().revision, &s.original).unwrap();
    assert_eq!(settings.mode, Mode::Custom);
    assert_eq!(before, store.snapshot().unwrap());
    let mut dirty = s.original.clone();
    dirty.codex.library.custom_providers[0].name = Some("changed".into());
    assert!(s.launch_settings(&s.view().revision, &dirty).is_err());
    assert_eq!(before, store.snapshot().unwrap());
}
#[test]
fn each_external_file_change_blocks_save_and_launch() {
    let cases = [
        ("codex", "config.toml"),
        ("codex", "auth.json"),
        ("acs", "profiles.json"),
        ("codex", ".env"),
    ];
    for (root, path) in cases {
        let (_dir, store) = fixture();
        let mut s = Session::open(store.clone()).unwrap();
        custom(&mut s);
        let base = if root == "codex" {
            &store.roots.codex
        } else {
            &store.roots.acs
        };
        fs::write(base.join(path), "example external change").unwrap();
        let before = store.snapshot().unwrap();
        assert!(s.save(&s.view().revision, &s.original.clone()).is_err());
        assert!(s.launch_settings(&s.view().revision, &s.original).is_err());
        assert_eq!(before, store.snapshot().unwrap());
    }
}
#[test]
fn launch_does_not_recover_missing_active_key_from_profile() {
    let (_dir, store) = fixture();
    let mut s = Session::open(store.clone()).unwrap();
    custom(&mut s);
    fs::write(
        store.roots.codex.join("auth.json"),
        r#"{"auth_mode":"apikey"}"#,
    )
    .unwrap();
    let s = Session::open(store).unwrap();
    assert!(s.launch_settings(&s.view().revision, &s.original).is_err());
}
#[test]
fn provider_snapshot_roundtrip_preserves_nested_unknown_values() {
    let (_dir, store) = fixture();
    let mut s = Session::open(store.clone()).unwrap();
    let id = custom(&mut s);
    let mut draft = s.original.clone();
    draft.codex.library.custom_providers[0]
        .model_providers_toml
        .as_mut()
        .unwrap()
        .push_str("\n[model_providers.custom.http_headers]\n\"X-Example\" = \"test\"\n");
    s.save(&s.view().revision, &draft).unwrap();
    let original = read(&store, "config.toml");
    official(&mut s);
    let clean = read(&store, "config.toml");
    assert!(clean.contains("[model_providers.custom]"));
    assert!(!clean.contains("base_url"));
    assert!(!clean.contains("X-Example"));
    s.save(&s.view().revision, &s.original.clone()).unwrap();
    let mut draft = s.original.clone();
    draft.codex.mode = Mode::Custom;
    draft.codex.library.selected_custom = id;
    s.save(&s.view().revision, &draft).unwrap();
    let restored = read(&store, "config.toml");
    assert!(restored.contains("X-Example"));
    assert_eq!(
        original
            .parse::<toml_edit::DocumentMut>()
            .unwrap()
            .to_string(),
        restored
            .parse::<toml_edit::DocumentMut>()
            .unwrap()
            .to_string()
    );
}
#[test]
fn mode_switches_preserve_user_providers_without_snapshotting_them() {
    let (_dir, store) = fixture();
    let user_config = "# User-owned provider\n[model_providers.other]\nname = 'example other'\nbase_url = 'https://other.example.com/v1'\nenv_key = 'EXAMPLE_API_KEY'\n[model_providers.other.http_headers]\n'X-Example' = 'user value'\n[model_providers.another]\nname = 'example another'\n[profiles.example]\nmodel_provider = 'other'\nmodel = 'example-model'\n";
    fs::write(store.roots.codex.join("config.toml"), user_config).unwrap();
    let mut s = Session::open(store.clone()).unwrap();
    let id = custom(&mut s);
    let assert_user_owned = |s: &Session| {
        let config = read(&store, "config.toml");
        let actual = config.parse::<toml_edit::DocumentMut>().unwrap();
        let expected = user_config.parse::<toml_edit::DocumentMut>().unwrap();
        assert!(config.contains("# User-owned provider"));
        for provider in ["other", "another"] {
            assert_eq!(
                actual["model_providers"][provider].to_string(),
                expected["model_providers"][provider].to_string()
            );
        }
        assert_eq!(
            actual["profiles"].to_string(),
            expected["profiles"].to_string()
        );
        let library = fs::read_to_string(store.roots.acs.join("profiles.json")).unwrap();
        assert!(!library.contains("model_providers.other"));
        assert!(!library.contains("model_providers.another"));
        assert!(!library.contains("profiles.example"));
        for profile in &s.original.codex.library.custom_providers {
            let snapshot = profile.model_providers_toml.as_ref().unwrap();
            let doc = snapshot.parse::<toml_edit::DocumentMut>().unwrap();
            let providers = doc["model_providers"].as_table().unwrap();
            assert_eq!(providers.len(), 1);
            assert!(providers.contains_key("custom"));
        }
    };
    assert_user_owned(&s);
    official(&mut s);
    assert_user_owned(&s);
    s.save(&s.view().revision, &s.original.clone()).unwrap();
    assert_user_owned(&s);
    // Reopen to verify persisted snapshots and fresh target baselines.
    let mut s = Session::open(store.clone()).unwrap();
    let mut draft = s.original.clone();
    draft.codex.mode = Mode::Custom;
    draft.codex.library.selected_custom = id;
    s.save(&s.view().revision, &draft).unwrap();
    assert_user_owned(&s);
    let before = store.snapshot().unwrap();
    s.save(&s.view().revision, &s.original.clone()).unwrap();
    assert_eq!(before, store.snapshot().unwrap());
    assert_user_owned(&s);
}
#[test]
fn auth_refresh_capture_and_logout_do_not_restore_old_tokens() {
    let (_dir, store) = fixture();
    let mut s = Session::open(store.clone()).unwrap();
    official(&mut s);
    fs::write(
        store.roots.codex.join("auth.json"),
        serde_json::to_vec(&credentials()).unwrap(),
    )
    .unwrap();
    let mut s = Session::open(store.clone()).unwrap();
    let id = s.original.codex.library.selected_official.clone();
    custom(&mut s);
    let mut draft = s.original.clone();
    draft.codex.mode = Mode::Official;
    draft.codex.library.selected_official = id.clone();
    s.save(&s.view().revision, &draft).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&read(&store, "auth.json")).unwrap()["tokens"]
            ["access_token"],
        "example-access"
    );
    fs::remove_file(store.roots.codex.join("auth.json")).unwrap();
    let mut s = Session::open(store.clone()).unwrap();
    assert!(s
        .original
        .codex
        .library
        .selected(Mode::Official)
        .unwrap()
        .official_auth
        .is_none());
    s.save(&s.view().revision, &s.original.clone()).unwrap();
    assert!(!store.roots.codex.join("auth.json").exists());
}
#[test]
fn new_official_account_without_credentials_removes_auth_file() {
    let (_dir, store) = fixture();
    let mut s = Session::open(store.clone()).unwrap();
    custom(&mut s);
    assert!(read(&store, "auth.json").contains("example-key"));
    official(&mut s);
    assert!(!store.roots.codex.join("auth.json").exists());
    let s = Session::open(store.clone()).unwrap();
    let settings = s.launch_settings(&s.view().revision, &s.original).unwrap();
    assert_eq!(settings.mode, Mode::Official);
}
#[test]
fn partial_tokens_block_without_clearing_library() {
    let (_dir, store) = fixture();
    let mut s = Session::open(store.clone()).unwrap();
    official(&mut s);
    fs::write(
        store.roots.codex.join("auth.json"),
        r#"{"auth_mode":"chatgpt","tokens":{"access_token":"example"}}"#,
    )
    .unwrap();
    let before = store.snapshot().unwrap();
    assert!(Session::open(store.clone()).is_err());
    assert_eq!(before, store.snapshot().unwrap());
}

#[test]
fn unknown_official_account_is_not_added_to_the_library() {
    let (_dir, store) = fixture();
    fs::write(
        store.roots.codex.join("auth.json"),
        serde_json::to_vec(&credentials()).unwrap(),
    )
    .unwrap();
    let before = store.snapshot().unwrap();
    let first = Session::open(store.clone()).unwrap();
    let second = Session::open(store.clone()).unwrap();
    assert!(first.original.codex.library.official_accounts.is_empty());
    assert_eq!(first.original, second.original);
    assert_eq!(before, store.snapshot().unwrap());
}
#[test]
fn unknown_external_api_does_not_create_a_profile() {
    let (_dir, store) = fixture();
    let mut s = Session::open(store.clone()).unwrap();
    let old_id = custom(&mut s);
    let doc = read(&store, "config.toml").replace("api.example.com", "other.example.com");
    fs::write(store.roots.codex.join("config.toml"), doc).unwrap();
    let s = Session::open(store).unwrap();
    assert_eq!(s.original.codex.library.custom_providers.len(), 1);
    assert_eq!(s.original.codex.library.selected_custom, old_id);
    assert_eq!(
        s.original.codex.custom_fields[&old_id].base_url,
        "https://api.example.com/v1"
    );
}

#[test]
fn short_ids_are_unique_across_clients_and_modes_and_duplicates_never_save() {
    let (_dir, store) = fixture();
    let mut session = Session::open(store.clone()).unwrap();
    let mut draft = session.original.clone();
    let mut ids = std::collections::HashSet::new();
    for agent in Agent::ALL {
        let target = draft.agent_mut(agent);
        let official_id = target.add(Mode::Official, "example account", None).unwrap();
        let custom_id = target.add(Mode::Custom, "example API", None).unwrap();
        for id in [&official_id, &custom_id] {
            assert_eq!(id.len(), 8);
            assert!(id.bytes().all(|c| c.is_ascii_hexdigit()));
            assert!(ids.insert(id.clone()));
        }
        target.custom_fields.insert(
            custom_id,
            CustomFields {
                provider_name: "example".into(),
                base_url: "https://api.example.com/v1".into(),
                api_key: "example-key".into(),
                model: "example-model".into(),
                effort: "medium".into(),
                ..Default::default()
            },
        );
    }
    session.save(&session.view().revision, &draft).unwrap();
    let baseline = store.snapshot().unwrap();
    for cross_client in [false, true] {
        let mut invalid = session.original.clone();
        let repeated = invalid.codex.library.official_accounts[0].id.clone();
        let library = if cross_client {
            &mut invalid.claude.library
        } else {
            &mut invalid.codex.library
        };
        let mode = if cross_client {
            Mode::Official
        } else {
            Mode::Custom
        };
        library.profiles_mut(mode)[0].id = repeated.clone();
        library.select(mode, repeated);
        let error = session
            .save(&session.view().revision, &invalid)
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("全局唯一"), "{error}");
        assert_eq!(baseline, store.snapshot().unwrap());
        let libraries = acs_core::Libraries {
            codex: invalid.codex.library,
            claude: invalid.claude.library,
            ..Default::default()
        };
        fs::write(
            store.roots.acs.join("profiles.json"),
            serde_json::to_vec(&libraries).unwrap(),
        )
        .unwrap();
        let corrupted = store.snapshot().unwrap();
        assert!(Session::open(store.clone())
            .err()
            .unwrap()
            .to_string()
            .contains("全局唯一"));
        assert_eq!(corrupted, store.snapshot().unwrap());
        fs::write(
            store.roots.acs.join("profiles.json"),
            baseline[0].as_ref().unwrap(),
        )
        .unwrap();
    }
    let mut invalid = session.original.clone();
    invalid.codex.library.official_accounts[0].id = "a".repeat(32);
    invalid.codex.library.selected_official = "a".repeat(32);
    assert!(session
        .save(&session.view().revision, &invalid)
        .err()
        .unwrap()
        .to_string()
        .contains("8 位"));
    assert_eq!(baseline, store.snapshot().unwrap());
}

fn desktop_json(store: &Store, path: &str) -> Value {
    serde_json::from_slice(&fs::read(store.roots.claude_desktop.join(path)).unwrap()).unwrap()
}
#[test]
fn claude_desktop_follows_mode_and_preserves_user_entries() {
    let (_dir, store) = fixture();
    let desktop = &store.roots.claude_desktop;
    let profile_path = format!(
        "configLibrary/{}.json",
        acs_core::storage::DESKTOP_PROFILE_ID
    );
    // 未用过桌面版 3P 时，官方模式保存不创建桌面版文件。
    let mut session = Session::open(store.clone()).unwrap();
    let mut draft = session.original.clone();
    draft
        .claude
        .add(Mode::Official, "example account", None)
        .unwrap();
    session
        .save_for(&session.view().revision, &draft, Agent::Claude)
        .unwrap();
    assert!(!desktop.exists());

    fs::create_dir_all(desktop.join("configLibrary")).unwrap();
    fs::write(
        desktop.join("claude_desktop_config.json"),
        r#"{"preferences":{"example":true}}"#,
    )
    .unwrap();
    fs::write(
        desktop.join("configLibrary/_meta.json"),
        r#"{"appliedId":"11111111-1111-4111-8111-111111111111","entries":[{"id":"11111111-1111-4111-8111-111111111111","name":"Default"}]}"#,
    )
    .unwrap();
    fs::write(desktop.join(&profile_path), r#"{"exampleUserKey":1}"#).unwrap();
    let mut session = Session::open(store.clone()).unwrap();
    let mut draft = session.original.clone();
    draft.claude.mode = Mode::Custom;
    let id = draft
        .claude
        .add(Mode::Custom, "example Claude", None)
        .unwrap();
    draft.claude.custom_fields.insert(
        id.clone(),
        CustomFields {
            base_url: "https://claude.example.com".into(),
            api_key: "example-claude-key".into(),
            model: "example-model".into(),
            ..Default::default()
        },
    );
    session
        .save_for(&session.view().revision, &draft, Agent::Claude)
        .unwrap();
    let config = desktop_json(&store, "claude_desktop_config.json");
    assert_eq!(config["deploymentMode"], "3p");
    assert_eq!(config["preferences"]["example"], true);
    let meta = desktop_json(&store, "configLibrary/_meta.json");
    assert_eq!(meta["appliedId"], acs_core::storage::DESKTOP_PROFILE_ID);
    assert_eq!(meta["entries"].as_array().unwrap().len(), 2);
    let profile = desktop_json(&store, &profile_path);
    assert_eq!(profile["inferenceProvider"], "gateway");
    assert_eq!(
        profile["inferenceGatewayBaseUrl"],
        "https://claude.example.com"
    );
    assert_eq!(profile["inferenceGatewayApiKey"], "example-claude-key");
    assert_eq!(profile["inferenceGatewayAuthScheme"], "bearer");
    assert_eq!(profile["exampleUserKey"], 1);
    // 非 Claude 名称的模型会让桌面版拒收整个列表，交给模型发现。
    assert!(profile.get("inferenceModels").is_none());
    session
        .launch_settings_for(&session.view().revision, &session.original, Agent::Claude)
        .unwrap();

    let before = store.snapshot().unwrap();
    session
        .save_for(
            &session.view().revision,
            &session.original.clone(),
            Agent::Claude,
        )
        .unwrap();
    assert_eq!(before, store.snapshot().unwrap());

    let mut draft = session.original.clone();
    draft.claude.custom_fields.get_mut(&id).unwrap().model = "claude-sonnet-5".into();
    session
        .save_for(&session.view().revision, &draft, Agent::Claude)
        .unwrap();
    assert_eq!(
        desktop_json(&store, &profile_path)["inferenceModels"],
        json!(["claude-sonnet-5"])
    );

    // 桌面版自己切回 1P 后，自定义模式的启动被阻止，等待重新保存。
    let mut config = desktop_json(&store, "claude_desktop_config.json");
    config["deploymentMode"] = json!("1p");
    fs::write(
        desktop.join("claude_desktop_config.json"),
        config.to_string(),
    )
    .unwrap();
    let session_after = Session::open(store.clone()).unwrap();
    assert!(session_after
        .launch_settings_for(
            &session_after.view().revision,
            &session_after.original,
            Agent::Claude
        )
        .is_err());

    let mut session = session_after;
    let mut draft = session.original.clone();
    draft.claude.mode = Mode::Official;
    session
        .save_for(&session.view().revision, &draft, Agent::Claude)
        .unwrap();
    assert_eq!(
        desktop_json(&store, "claude_desktop_config.json")["deploymentMode"],
        "1p"
    );
    let meta = desktop_json(&store, "configLibrary/_meta.json");
    assert_eq!(meta["appliedId"], "11111111-1111-4111-8111-111111111111");
    assert_eq!(meta["entries"].as_array().unwrap().len(), 1);
    assert_eq!(
        desktop_json(&store, &profile_path),
        json!({"exampleUserKey": 1})
    );
    session
        .launch_settings_for(&session.view().revision, &session.original, Agent::Claude)
        .unwrap();
}
#[test]
fn claude_login_refresh_keeps_the_existing_id_and_unknown_accounts_are_not_added() {
    let (_dir, store) = fixture();
    let mut session = Session::open(store.clone()).unwrap();
    let mut draft = session.original.clone();
    let id = draft
        .claude
        .add(Mode::Official, "example account", None)
        .unwrap();
    session
        .save_for(&session.view().revision, &draft, Agent::Claude)
        .unwrap();
    let credentials_path = store.roots.claude.join(".credentials.json");
    fs::write(
        &credentials_path,
        r#"{"claudeAiOauth":{"accessToken":"example-access","refreshToken":"example-refresh"}}"#,
    )
    .unwrap();
    fs::write(&store.roots.claude_json, r#"{"oauthAccount":{"accountUuid":"example-account","emailAddress":"account@example.com"}}"#).unwrap();
    let mut session = Session::open(store.clone()).unwrap();
    assert_eq!(session.original.claude.library.selected_official, id);
    assert_eq!(session.original.claude.library.official_accounts.len(), 1);
    assert_eq!(
        session.original.claude.library.official_accounts[0]
            .account_id
            .as_deref(),
        Some("example-account")
    );
    session
        .save_for(
            &session.view().revision,
            &session.original.clone(),
            Agent::Claude,
        )
        .unwrap();
    fs::write(
        &credentials_path,
        r#"{"claudeAiOauth":{"accessToken":"example-refreshed","refreshToken":"example-refresh"}}"#,
    )
    .unwrap();
    let refreshed = Session::open(store.clone()).unwrap();
    assert_eq!(
        refreshed.original.claude.library.official_accounts[0].id,
        id
    );
    assert!(refreshed.original.claude.library.official_accounts[0]
        .official_auth
        .as_ref()
        .unwrap()
        .contains("example-refreshed"));
    fs::write(
        &store.roots.claude_json,
        r#"{"oauthAccount":{"accountUuid":"example-other"}}"#,
    )
    .unwrap();
    assert_eq!(
        Session::open(store.clone())
            .unwrap()
            .original
            .claude
            .library
            .official_accounts
            .len(),
        1
    );
    fs::remove_file(store.roots.acs.join("profiles.json")).unwrap();
    let before = store.snapshot().unwrap();
    assert!(Session::open(store.clone())
        .unwrap()
        .original
        .claude
        .library
        .official_accounts
        .is_empty());
    assert_eq!(before, store.snapshot().unwrap());
}
#[test]
fn proxy_validation_roundtrip_and_parent_environment_unchanged() {
    for invalid in [
        "https://example.com:80",
        "http://user:pass@example.com:80",
        "http://example.com/path",
        "http://example.com:0",
        "http://example.com:80?q=1",
    ] {
        assert!(normalize_proxy(invalid).is_err(), "{invalid}");
    }
    for original in ["", "EXAMPLE=1", "EXAMPLE=1\n", "EXAMPLE=1\r\n"] {
        let updated = proxy_env(original, "http://127.0.0.1:7890").unwrap();
        assert_eq!(
            proxy_env(&updated, "http://127.0.0.1:7890").unwrap(),
            updated
        );
        assert_eq!(proxy_env(&updated, "").unwrap(), original);
    }
    // 2.x 的旧标记必须继续被清理，否则遗留代理变量会继续生效。
    assert!(proxy_env("# END CHATGPT API ONLY PROXY\n", "").is_err());
    let env_before: std::collections::BTreeMap<_, _> = std::env::vars_os().collect();
    let settings = acs_core::launch::Settings {
        agent: Agent::Codex,
        mode: Mode::Official,
        proxy: "http://127.0.0.1:7890".into(),
        roots: Roots::under(Path::new("example")),
        model: String::new(),
    };
    let plan = settings.plan("example".into(), true, vec![]).unwrap();
    let _command = plan.command();
    assert!(plan.args[0].starts_with("--proxy-server="));
    assert!(plan.remove_env.contains(&"OPENAI_API_KEY".into()));
    assert_eq!(env_before, std::env::vars_os().collect());
    let cli = settings.plan("example".into(), false, vec![]).unwrap();
    assert!(cli.args.is_empty());
    // Claude 桌面版 3P 不访问 OpenAI 域名，直连时不加阻断；代理同样走 --proxy-server。
    for proxy in ["", "http://127.0.0.1:7890"] {
        let claude = acs_core::launch::Settings {
            agent: Agent::Claude,
            mode: Mode::Custom,
            proxy: proxy.into(),
            roots: Roots::under(Path::new("example")),
            model: String::new(),
        };
        let plan = claude.plan("example".into(), true, vec![]).unwrap();
        assert!(plan
            .args
            .iter()
            .all(|a| !a.starts_with("--host-resolver-rules")));
        assert_eq!(plan.args.is_empty(), proxy.is_empty());
        assert!(plan.remove_env.contains(&"ANTHROPIC_AUTH_TOKEN".into()));
        assert!(plan.env.iter().all(|(k, _)| k != "CODEX_HOME"));
    }
    // 非 Claude 名称的模型只阻止桌面版启动，Claude Code CLI 照常可用；空模型交给模型发现。
    for (model, desktop_ok) in [
        ("gemini-3.8-flash", false),
        ("claude-sonnet-5", true),
        ("", true),
    ] {
        let claude = acs_core::launch::Settings {
            agent: Agent::Claude,
            mode: Mode::Custom,
            proxy: String::new(),
            roots: Roots::under(Path::new("example")),
            model: model.into(),
        };
        assert_eq!(
            claude.plan("example".into(), true, vec![]).is_ok(),
            desktop_ok
        );
        assert!(claude.plan("example".into(), false, vec![]).is_ok());
    }
}
#[test]
fn custom_api_proxy_is_per_profile_and_replaces_domain_blocking() {
    const PROXY: &str = "http://127.0.0.1:7890";
    let (_dir, store) = fixture();
    let mut s = Session::open(store.clone()).unwrap();
    let id = custom(&mut s);
    let direct = s
        .launch_settings(&s.view().revision, &s.original.clone())
        .unwrap();
    let plan = direct.plan("example".into(), true, vec![]).unwrap();
    assert!(plan.args[0].starts_with("--host-resolver-rules="));
    assert!(plan.env.iter().all(|(k, _)| k != "HTTPS_PROXY"));

    let mut draft = s.original.clone();
    draft.codex.custom_fields.get_mut(&id).unwrap().proxy_url = "ftp://example".into();
    let before = store.snapshot().unwrap();
    assert!(s.save(&s.view().revision, &draft).is_err());
    assert_eq!(before, store.snapshot().unwrap());

    draft.codex.custom_fields.get_mut(&id).unwrap().proxy_url = format!("{PROXY}/");
    s.save(&s.view().revision, &draft).unwrap();
    assert!(read(&store, ".env").contains(&format!("HTTPS_PROXY={PROXY}")));
    let mut s = Session::open(store.clone()).unwrap();
    assert_eq!(s.original.codex.custom_fields[&id].proxy_url, PROXY);
    // 无变更再次保存保持幂等。
    let before = store.snapshot().unwrap();
    s.save(&s.view().revision, &s.original.clone()).unwrap();
    assert_eq!(before, store.snapshot().unwrap());
    let proxied = s
        .launch_settings(&s.view().revision, &s.original.clone())
        .unwrap();
    let plan = proxied.plan("example".into(), true, vec![]).unwrap();
    assert_eq!(plan.args, vec![format!("--proxy-server={PROXY}")]);
    assert!(plan
        .env
        .contains(&("HTTPS_PROXY".to_string(), PROXY.to_string())));

    // 官方账号不继承自定义 API 的代理。
    let mut draft = s.original.clone();
    draft.codex.mode = Mode::Official;
    draft
        .codex
        .add(Mode::Official, "example account", None)
        .unwrap();
    s.save(&s.view().revision, &draft).unwrap();
    assert!(!read(&store, ".env").contains("HTTPS_PROXY"));

    let mut draft = s.original.clone();
    draft.claude.mode = Mode::Custom;
    let claude = draft
        .claude
        .add(Mode::Custom, "example Claude", None)
        .unwrap();
    draft.claude.custom_fields.insert(
        claude.clone(),
        CustomFields {
            base_url: "https://claude.example.com".into(),
            api_key: "example-claude-key".into(),
            proxy_url: PROXY.into(),
            ..Default::default()
        },
    );
    s.save_for(&s.view().revision, &draft, Agent::Claude)
        .unwrap();
    let settings: Value =
        serde_json::from_slice(&fs::read(store.roots.claude.join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(settings["env"]["HTTPS_PROXY"], PROXY);
    assert_eq!(
        settings["env"]["ANTHROPIC_BASE_URL"],
        "https://claude.example.com"
    );
    let mut s = Session::open(store.clone()).unwrap();
    assert_eq!(s.original.claude.custom_fields[&claude].proxy_url, PROXY);
    let launch = s
        .launch_settings_for(&s.view().revision, &s.original.clone(), Agent::Claude)
        .unwrap();
    assert_eq!(launch.proxy, PROXY);

    let mut draft = s.original.clone();
    draft
        .claude
        .custom_fields
        .get_mut(&claude)
        .unwrap()
        .proxy_url = String::new();
    s.save_for(&s.view().revision, &draft, Agent::Claude)
        .unwrap();
    let settings: Value =
        serde_json::from_slice(&fs::read(store.roots.claude.join("settings.json")).unwrap())
            .unwrap();
    assert!(settings["env"]["HTTPS_PROXY"].is_null());
    assert!(settings["env"]["NODE_USE_ENV_PROXY"].is_null());
    assert_eq!(
        settings["env"]["ANTHROPIC_AUTH_TOKEN"],
        "example-claude-key"
    );
}
#[test]
fn invalid_proxy_marker_blocks_all_four_file_changes() {
    let (_dir, store) = fixture();
    let mut s = Session::open(store.clone()).unwrap();
    official(&mut s);
    // 2.x 旧标记若残留且不完整，同样必须阻止写入。
    fs::write(
        store.roots.codex.join(".env"),
        "# BEGIN CHATGPT API ONLY PROXY\n",
    )
    .unwrap();
    let mut s = Session::open(store.clone()).unwrap();
    let before = store.snapshot().unwrap();
    assert!(s.save(&s.view().revision, &s.original.clone()).is_err());
    assert_eq!(before, store.snapshot().unwrap());
}
#[test]
fn conflicting_routing_is_not_silently_removed() {
    for setting in [
        "profile='example'",
        "forced_login_method='chatgpt'",
        "cli_auth_credentials_store='keyring'",
        "openai_base_url='https://example.com/v1'",
    ] {
        let (_dir, store) = fixture();
        fs::write(store.roots.codex.join("config.toml"), setting).unwrap();
        let mut s = Session::open(store.clone()).unwrap();
        let mut draft = s.original.clone();
        draft.codex.add(Mode::Official, "example", None).unwrap();
        let before = store.snapshot().unwrap();
        assert!(s.save(&s.view().revision, &draft).is_err());
        assert_eq!(before, store.snapshot().unwrap());
    }
}
#[test]
fn repair_success_backup_metadata_and_idempotence() {
    let (_dir, store) = fixture();
    let original = seed_rollout(&store);
    let db = database(&store, "state_5.sqlite", false);
    db.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
    let events = RefCell::new(Vec::new());
    let result = history::repair(&store, |p| events.borrow_mut().push(p)).unwrap();
    assert_eq!(result.changed, 4);
    assert_eq!(result.provider, "openai");
    let backup = result.backup.unwrap();
    assert_eq!(
        fs::read_to_string(backup.join("sessions/example.jsonl")).unwrap(),
        original
    );
    let backup_db = Connection::open(backup.join("state_5.sqlite")).unwrap();
    assert_eq!(
        backup_db
            .query_row(
                "SELECT COUNT(*) FROM threads WHERE model_provider IS NOT 'openai'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        2
    );
    let result = read(&store, "sessions/example.jsonl");
    assert!(result.contains("\"model_provider\":\"openai\""));
    assert!(result.contains("\"name\":\"example\""));
    assert!(result.contains("\r\n"));
    assert_eq!(history::repair(&store, |_| {}).unwrap().changed, 0);
    assert!(events.borrow().iter().all(|p| p.completed <= p.total));

    // 切换到自定义 API 模式后显式修复，应将历史对话对齐为 custom 并清除账号绑定字段。
    let mut s = Session::open(store.clone()).unwrap();
    custom(&mut s);
    let scoped = "{\"type\":\"session_meta\",\"payload\":{\"account_scoped\":true,\"creator_user_id\":\"user-a\",\"creator_account_id\":\"acct-a\",\"model_provider\":\"openai\",\"name\":\"scoped\"}}\n";
    fs::write(store.roots.codex.join("sessions/scoped.jsonl"), scoped).unwrap();
    let custom_repair = history::repair(&store, |_| {}).unwrap();
    assert_eq!(custom_repair.provider, "custom");
    assert_eq!(custom_repair.changed, 5);
    let updated_scoped = read(&store, "sessions/scoped.jsonl");
    assert!(updated_scoped.contains("\"model_provider\":\"custom\""));
    assert!(!updated_scoped.contains("account_scoped"));
    assert!(!updated_scoped.contains("creator_user_id"));
    assert!(!updated_scoped.contains("creator_account_id"));
    assert_eq!(history::repair(&store, |_| {}).unwrap().changed, 0);
}
#[test]
fn second_database_failure_rolls_back_all_databases_and_rollouts() {
    let (_dir, store) = fixture();
    let original = seed_rollout(&store);
    let a = database(&store, "sqlite/a.db", false);
    let b = database(&store, "sqlite/b.db", true);
    assert!(history::repair(&store, |_| {}).is_err());
    assert_eq!(read(&store, "sessions/example.jsonl"), original);
    for db in [a, b] {
        assert_eq!(
            db.query_row(
                "SELECT COUNT(*) FROM threads WHERE model_provider IS NOT 'custom'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            2
        );
    }
    assert!(store
        .roots
        .codex
        .join("backups_state/provider-sync")
        .exists());
}

#[test]
fn unrelated_databases_are_not_attached_or_backed_up() {
    let (_dir, store) = fixture();
    let _history = database(&store, "state_5.sqlite", false);
    fs::create_dir_all(store.roots.codex.join("sqlite")).unwrap();
    let mut unrelated = Vec::new();
    for i in 0..12 {
        let db =
            Connection::open(store.roots.codex.join(format!("sqlite/example-{i}.db"))).unwrap();
        db.execute_batch("CREATE TABLE settings (value TEXT); INSERT INTO settings VALUES ('example'); BEGIN IMMEDIATE;").unwrap();
        unrelated.push(db);
    }
    let result = history::repair(&store, |_| {}).unwrap();
    assert_eq!(result.changed, 3);
    assert!(!result.backup.unwrap().join("sqlite").exists());
    for db in unrelated {
        db.execute_batch("ROLLBACK;").unwrap();
    }
}
#[test]
fn changing_rollout_aborts_sql_transaction() {
    let (_dir, store) = fixture();
    seed_rollout(&store);
    let db = database(&store, "state_5.sqlite", false);
    let result = history::repair(&store, |p| {
        if p.phase == "修复对话" && p.completed == 0 {
            fs::write(
                store.roots.codex.join("sessions/example.jsonl"),
                "example external write",
            )
            .unwrap();
        }
    });
    assert!(result.is_err());
    assert_eq!(
        read(&store, "sessions/example.jsonl"),
        "example external write"
    );
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM threads WHERE model_provider IS NOT 'custom'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        2
    );
}
#[test]
fn failed_rollout_after_first_write_restores_first_and_sql() {
    let (_dir, store) = fixture();
    let original = seed_rollout(&store);
    fs::write(store.roots.codex.join("sessions/second.jsonl"), &original).unwrap();
    let db = database(&store, "state_5.sqlite", false);
    let result = history::repair(&store, |p| {
        if p.phase == "修复对话" && p.completed == 4 {
            fs::write(
                store.roots.codex.join("sessions/second.jsonl"),
                "example external write",
            )
            .unwrap();
        }
    });
    assert!(result.is_err());
    assert_eq!(read(&store, "sessions/example.jsonl"), original);
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM threads WHERE model_provider IS NOT 'custom'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        2
    );
}
#[test]
fn window_geometry_persists_without_disturbing_the_saved_file_baseline() {
    let (_dir, store) = fixture();
    let mut session = Session::open(store.clone()).unwrap();
    custom(&mut session);
    let revision = session.view().revision;
    let state = WindowState {
        width: 900.0,
        height: 660.0,
        x: 120.0,
        y: 60.0,
        maximized: false,
    };
    store.set_window_state(&state);
    assert_eq!(store.window_state(), Some(state));
    // 窗口几何不属于目标文件基线，记住尺寸不得让已打开的草稿失效。
    session.save(&revision, &session.original.clone()).unwrap();
}

#[test]
fn antigravity_is_a_third_client_with_independent_proxy_and_launch_capabilities() {
    let (_dir, store) = fixture();
    // 能力声明与 Agent 边界：Antigravity 具备官方账号、代理与桌面启动，不具备自定义 API，不进入环境 Agent 枚举。
    let caps = Client::Antigravity.capabilities();
    assert!(
        caps.official_accounts
            && !caps.custom_api
            && caps.has_profiles()
            && caps.proxy
            && !caps.cli_launch
            && caps.desktop_launch
    );
    assert!(
        !caps.oauth_login && !caps.daemon_restart && !caps.history_repair && !caps.download_links
    );
    assert_eq!(
        "antigravity".parse::<Client>().unwrap(),
        Client::Antigravity
    );
    assert!("antigravity".parse::<Agent>().is_err());
    assert!(acs_core::launch::open_download_for(Client::Antigravity, false).is_err());

    // 兼容现有无 antigravity 字段的 profiles.json。
    fs::create_dir_all(&store.roots.acs).unwrap();
    fs::write(
        store.roots.acs.join("profiles.json"),
        r#"{"codex":{},"claude":{}}"#,
    )
    .unwrap();
    let mut session = Session::open(store.clone()).unwrap();
    assert_eq!(session.original.client_proxy(Client::Antigravity), "");

    // 即使 Codex 和 Claude 尚无任何配置，Antigravity 代理仍可经统一 save_client 保存、清空和生成启动计划。
    let mut draft = session.original.clone();
    draft.set_client_proxy(Client::Antigravity, "http://127.0.0.1:7890/".into());
    // 未保存修改必须阻止启动 Antigravity。
    assert!(session
        .launch_for(&session.view().revision, &draft, Client::Antigravity)
        .is_err());

    let view = session
        .save_client(&session.view().revision, &draft, Client::Antigravity)
        .unwrap();
    assert_eq!(
        view.draft.client_proxy(Client::Antigravity),
        "http://127.0.0.1:7890"
    );
    assert!(!store.roots.codex.join("config.toml").exists());
    assert!(!store.roots.codex.join(".env").exists());
    assert!(!store.roots.claude.join("settings.json").exists());

    // 启动计划：拒绝非桌面模式；桌面模式携带 --proxy-server 和全套代理变量（含 NO_PROXY 覆盖本机）。
    let launch = session
        .launch_for(&view.revision, &view.draft, Client::Antigravity)
        .unwrap();
    assert!(launch
        .plan(
            std::path::PathBuf::from("Antigravity.exe"),
            false,
            Vec::new()
        )
        .is_err());
    let plan = launch
        .plan(
            std::path::PathBuf::from("Antigravity.exe"),
            true,
            Vec::new(),
        )
        .unwrap();
    assert_eq!(plan.args, vec!["--proxy-server=http://127.0.0.1:7890"]);
    assert!(plan
        .env
        .iter()
        .any(|(k, v)| k == "HTTPS_PROXY" && v == "http://127.0.0.1:7890"));
    assert!(plan.env.iter().any(|(k, v)| k == "NO_PROXY"
        && v.contains("127.0.0.1")
        && v.contains("localhost")
        && v.contains("::1")));

    // 无效地址被核心拒绝，不改写已保存内容。
    let before = store.snapshot().unwrap();
    let mut bad = view.draft.clone();
    bad.set_client_proxy(Client::Antigravity, "socks5://127.0.0.1:1080".into());
    assert!(session
        .save_client(&view.revision, &bad, Client::Antigravity)
        .is_err());
    assert_eq!(store.snapshot().unwrap(), before);

    // 清空代理后，启动计划不带 --proxy-server 与代理环境变量。
    let mut cleared = view.draft.clone();
    cleared.set_client_proxy(Client::Antigravity, String::new());
    let view = session
        .save_client(&view.revision, &cleared, Client::Antigravity)
        .unwrap();
    assert_eq!(view.draft.client_proxy(Client::Antigravity), "");
    let plan = session
        .launch_for(&view.revision, &view.draft, Client::Antigravity)
        .unwrap()
        .plan(
            std::path::PathBuf::from("Antigravity.exe"),
            true,
            Vec::new(),
        )
        .unwrap();
    assert!(plan.args.is_empty());
    assert!(plan.env.is_empty());

    // 即使 Codex 和 Claude 配置了自己的代理，Antigravity 仍保持为空，绝不隐式借用。
    let mut with_agents = view.draft.clone();
    with_agents.codex.mode = Mode::Official;
    with_agents
        .codex
        .add(Mode::Official, "example codex", None)
        .unwrap();
    with_agents.set_client_proxy(Client::Codex, "http://127.0.0.1:8888".into());
    with_agents.claude.mode = Mode::Official;
    with_agents
        .claude
        .add(Mode::Official, "example claude", None)
        .unwrap();
    with_agents.set_client_proxy(Client::Claude, "http://127.0.0.1:9999".into());
    let view = session.save(&view.revision, &with_agents).unwrap();
    let codex_config = fs::read(store.roots.codex.join("config.toml")).unwrap();
    let codex_env = fs::read(store.roots.codex.join(".env")).unwrap();
    let claude_settings = fs::read(store.roots.claude.join("settings.json")).unwrap();
    assert_eq!(view.draft.client_proxy(Client::Antigravity), "");
    let plan = session
        .launch_for(&view.revision, &view.draft, Client::Antigravity)
        .unwrap()
        .plan(
            std::path::PathBuf::from("Antigravity.exe"),
            true,
            Vec::new(),
        )
        .unwrap();
    assert!(plan.args.is_empty() && plan.env.is_empty());

    // 保存 Antigravity 代理不得改动 Codex / Claude 的活动配置与快照。
    let mut next = view.draft.clone();
    next.set_client_proxy(Client::Antigravity, "http://127.0.0.1:7890".into());
    let view = session
        .save_client(&view.revision, &next, Client::Antigravity)
        .unwrap();
    assert_eq!(
        fs::read(store.roots.codex.join("config.toml")).unwrap(),
        codex_config
    );
    assert_eq!(fs::read(store.roots.codex.join(".env")).unwrap(), codex_env);
    assert_eq!(
        fs::read(store.roots.claude.join("settings.json")).unwrap(),
        claude_settings
    );

    // 外部修改文件会阻止保存与启动。
    let mut next = view.draft.clone();
    next.set_client_proxy(Client::Antigravity, "http://127.0.0.1:7891".into());
    fs::write(store.roots.codex.join(".env"), "EXAMPLE=external\n").unwrap();
    assert!(session
        .save_client(&view.revision, &next, Client::Antigravity)
        .is_err());
    assert!(session
        .launch_for(&view.revision, &view.draft, Client::Antigravity)
        .is_err());
}

fn sample_ag_cred(email: &str, access: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "token": {
            "access_token": access,
            "token_type": "Bearer",
            "refresh_token": "example-refresh-token",
            "expiry": "2026-12-04T12:00:00Z",
            "expires_in": 3599
        },
        "auth_method": "consumer",
        "id_token_email": email,
        "writer_id": "vnd_example"
    }))
    .unwrap()
}

#[test]
fn antigravity_official_accounts_capture_switch_logout_delete_and_preserve_agents() {
    let (_dir, store) = fixture();
    let cred_path = store.roots.antigravity.join("credential.json");

    // 兼容只有 proxy_url 的既有 profiles.json，且无账号时保存代理不触碰活动凭据。
    fs::create_dir_all(&store.roots.acs).unwrap();
    fs::create_dir_all(&store.roots.antigravity).unwrap();
    let initial_cred = sample_ag_cred("Work@Example.com", "example-existing-token");
    fs::write(&cred_path, &initial_cred).unwrap();
    fs::write(
        store.roots.acs.join("profiles.json"),
        r#"{"codex":{},"claude":{},"antigravity":{"proxy_url":"http://127.0.0.1:7890"}}"#,
    )
    .unwrap();

    let mut session = Session::open(store.clone()).unwrap();
    assert_eq!(
        session.original.antigravity.proxy_url,
        "http://127.0.0.1:7890"
    );
    assert!(session.original.antigravity.official_accounts.is_empty());
    let mut draft = session.original.clone();
    draft.set_client_proxy(Client::Antigravity, "http://127.0.0.1:7891".into());
    let view = session
        .save_client(&session.view().revision, &draft, Client::Antigravity)
        .unwrap();
    assert_eq!(fs::read(&cred_path).unwrap(), initial_cred);

    // 拒绝给 Antigravity 添加自定义 API。
    let mut bad_add = view.draft.clone();
    assert!(bad_add
        .add_profile(Client::Antigravity, Mode::Custom, "example custom", None)
        .is_err());

    // 首次新增账号 A 并保存：尚未入库的现有登录归属到账号 A，不清空活动凭据，且不改动 Codex/Claude 文件。
    let mut d = view.draft.clone();
    let id_a = d
        .add_profile(Client::Antigravity, Mode::Official, "工作账号", None)
        .unwrap();
    let view_a = session
        .save_client(&view.revision, &d, Client::Antigravity)
        .unwrap();
    assert_eq!(fs::read(&cred_path).unwrap(), initial_cred);
    let adopted = view_a.draft.antigravity.selected().unwrap();
    assert_eq!(adopted.account_id.as_deref(), Some("work@example.com"));
    assert_eq!(
        adopted.official_auth.as_deref().map(str::as_bytes),
        Some(initial_cred.as_slice())
    );
    assert!(!store.roots.codex.join("config.toml").exists());
    assert!(!store.roots.claude.join("settings.json").exists());

    // 模拟客户端刷新账号 A 的令牌；重新打开 acs 按邮箱更新账号 A 的快照。
    let cred_a = sample_ag_cred("Work@Example.com", "example-token-work");
    fs::write(&cred_path, &cred_a).unwrap();
    let mut session = Session::open(store.clone()).unwrap();
    assert_eq!(session.original.antigravity.selected_official, id_a);
    let p_a = session.original.antigravity.selected().unwrap();
    assert_eq!(p_a.email.as_deref(), Some("Work@Example.com"));
    assert_eq!(p_a.account_id.as_deref(), Some("work@example.com"));
    assert!(p_a.official_auth.is_some());
    // 刚捕获的账号 A 可直接通过启动校验。
    session
        .launch_for(
            &session.view().revision,
            &session.original,
            Client::Antigravity,
        )
        .unwrap();

    // 新增账号 B 并保存：账号 A 的凭据快照自动保留在 profiles.json，活动凭据被清空供登录 B。
    let mut d = session.original.clone();
    let id_b = d
        .add_profile(Client::Antigravity, Mode::Official, "个人账号", None)
        .unwrap();
    let view = session
        .save_client(&session.view().revision, &d, Client::Antigravity)
        .unwrap();
    assert!(!cred_path.exists());
    assert_eq!(view.draft.antigravity.selected_official, id_b);
    assert!(view.draft.antigravity.official_accounts[0]
        .official_auth
        .is_some());

    // 模拟登录账号 B。
    let cred_b = sample_ag_cred("personal@example.com", "example-token-personal");
    fs::write(&cred_path, &cred_b).unwrap();
    let mut session = Session::open(store.clone()).unwrap();
    assert_eq!(session.original.antigravity.selected_official, id_b);
    assert_eq!(
        session
            .original
            .antigravity
            .selected()
            .unwrap()
            .email
            .as_deref(),
        Some("personal@example.com")
    );

    // 切回账号 A 并保存：活动凭据恢复为 A，账号 B 快照保留。
    let mut d = session.original.clone();
    d.antigravity.select(id_a.clone());
    let view = session
        .save_client(&session.view().revision, &d, Client::Antigravity)
        .unwrap();
    assert_eq!(fs::read(&cred_path).unwrap(), cred_a);
    assert_eq!(view.draft.antigravity.selected_official, id_a);
    assert!(view.draft.antigravity.official_accounts[1]
        .official_auth
        .is_some());

    // 模拟用户在客户端退出登录（删除凭据）：重新打开后清空账号 A 的快照，下次保存不会恢复旧令牌。
    fs::remove_file(&cred_path).unwrap();
    let mut session = Session::open(store.clone()).unwrap();
    assert!(session
        .original
        .antigravity
        .selected()
        .unwrap()
        .official_auth
        .is_none());
    let view = session
        .save_client(
            &session.view().revision,
            &session.original.clone(),
            Client::Antigravity,
        )
        .unwrap();
    assert!(!cred_path.exists());

    // 重命名与删除账号 B。
    let mut d = view.draft.clone();
    d.rename_profile(Client::Antigravity, Mode::Official, &id_b, "备用账号")
        .unwrap();
    assert_eq!(
        d.antigravity.official_accounts[1].name.as_deref(),
        Some("备用账号")
    );
    d.delete_profile(Client::Antigravity, Mode::Official, &id_b)
        .unwrap();
    let view = session
        .save_client(&view.revision, &d, Client::Antigravity)
        .unwrap();
    assert_eq!(view.draft.antigravity.official_accounts.len(), 1);
    assert_eq!(view.draft.antigravity.selected_official, id_a);
}

#[test]
fn antigravity_guard_external_change_rollback_and_global_id_uniqueness() {
    use acs_core::antigravity::CredentialBackend;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    };

    struct MockBackend {
        data: Mutex<Option<Vec<u8>>>,
        fail_write: AtomicBool,
    }
    impl CredentialBackend for MockBackend {
        fn read(&self) -> anyhow::Result<Option<Vec<u8>>> {
            Ok(self.data.lock().unwrap().clone())
        }
        fn write(&self, bytes: Option<&[u8]>) -> anyhow::Result<()> {
            if self.fail_write.load(Ordering::SeqCst) {
                anyhow::bail!("example keyring write error");
            }
            *self.data.lock().unwrap() = bytes.map(|b| b.to_vec());
            Ok(())
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let backend = Arc::new(MockBackend {
        data: Mutex::new(Some(sample_ag_cred("one@example.com", "example-secret-1"))),
        fail_write: AtomicBool::new(false),
    });
    let quit_fails = Arc::new(AtomicBool::new(false));
    let quits = Arc::new(Mutex::new(Vec::new()));
    let (fail_flag, quit_log) = (quit_fails.clone(), quits.clone());
    let store = Store::new(Roots::under(dir.path()))
        .with_antigravity_backend(backend.clone())
        .with_force_quit(move |scope| {
            assert!(scope.desktop && scope.cli);
            quit_log.lock().unwrap().push(scope.client);
            if fail_flag.load(Ordering::SeqCst) {
                anyhow::bail!(
                    "无法强制退出 Antigravity 桌面版与 agy CLI：agy（PID 1）仍在运行，已阻止继续"
                );
            }
            Ok(())
        });

    // 准备两个已登录账号。
    let mut session = Session::open(store.clone()).unwrap();
    let mut d = session.original.clone();
    let id1 = d
        .add_profile(Client::Antigravity, Mode::Official, "账号一", None)
        .unwrap();
    d.antigravity.official_accounts[0].email = Some("one@example.com".into());
    d.antigravity.official_accounts[0].account_id = Some("one@example.com".into());
    d.antigravity.official_accounts[0].official_auth =
        Some(String::from_utf8(sample_ag_cred("one@example.com", "example-secret-1")).unwrap());
    let id2 = d
        .add_profile(Client::Antigravity, Mode::Official, "账号二", None)
        .unwrap();
    d.antigravity.official_accounts[1].email = Some("two@example.com".into());
    d.antigravity.official_accounts[1].account_id = Some("two@example.com".into());
    d.antigravity.official_accounts[1].official_auth =
        Some(String::from_utf8(sample_ag_cred("two@example.com", "example-secret-2")).unwrap());
    d.antigravity.select(id1.clone());
    let view = session
        .save_client(&session.view().revision, &d, Client::Antigravity)
        .unwrap();

    // 选中账号与活动凭据一致、仅修改代理不改动凭据时，都不结束任何客户端。
    assert!(quits.lock().unwrap().is_empty());
    let mut proxy_only = view.draft.clone();
    proxy_only.set_client_proxy(Client::Antigravity, "http://127.0.0.1:7890".into());
    let view = session
        .save_client(&view.revision, &proxy_only, Client::Antigravity)
        .unwrap();
    assert!(quits.lock().unwrap().is_empty());

    // 切换账号需要修改凭据：强制退出失败（仍在运行或检测失败）必须阻止保存，原凭据与库不变。
    quit_fails.store(true, Ordering::SeqCst);
    let before_snap = store.snapshot().unwrap();
    let mut switch = view.draft.clone();
    switch.antigravity.select(id2.clone());
    let err = session
        .save_client(&view.revision, &switch, Client::Antigravity)
        .err()
        .unwrap();
    assert!(err.to_string().contains("仍在运行"), "{err:#}");
    assert_eq!(store.snapshot().unwrap(), before_snap);
    assert_eq!(
        quits.lock().unwrap().drain(..).collect::<Vec<_>>(),
        vec![Client::Antigravity]
    );

    // 强制退出成功但凭据写入失败：阻止保存且 profiles.json 未被改写。
    quit_fails.store(false, Ordering::SeqCst);
    backend.fail_write.store(true, Ordering::SeqCst);
    let err = session
        .save_client(&view.revision, &switch, Client::Antigravity)
        .err()
        .unwrap();
    assert!(
        err.to_string().contains("example keyring write error"),
        "{err:#}"
    );
    assert!(!err.to_string().contains("example-secret-2"), "{err:#}");
    assert_eq!(store.snapshot().unwrap(), before_snap);
    backend.fail_write.store(false, Ordering::SeqCst);

    // 外部修改凭据：阻止保存与启动。
    *backend.data.lock().unwrap() = Some(sample_ag_cred("one@example.com", "example-external"));
    assert!(session
        .save_client(&view.revision, &switch, Client::Antigravity)
        .is_err());
    assert!(session
        .launch_for(&view.revision, &view.draft, Client::Antigravity)
        .is_err());

    // 全局 ID 唯一性：Codex 与 Antigravity 之间也不允许重复 ID。
    let mut session = Session::open(store.clone()).unwrap();
    let mut dup = session.original.clone();
    dup.codex.library.official_accounts.push(acs_core::Profile {
        id: id1.clone(),
        name: Some("重复 ID".into()),
        ..Default::default()
    });
    dup.codex.library.selected_official = id1;
    let err = session.save(&session.view().revision, &dup).err().unwrap();
    assert!(err.to_string().contains("重复"), "{err:#}");
}

#[test]
fn claude_first_official_account_adopts_unowned_login_instead_of_clearing() {
    let (_dir, store) = fixture();
    let creds = json!({
        "claudeAiOauth": {
            "accessToken": "example-claude-access",
            "refreshToken": "example-claude-refresh",
            "expiresAt": 4102444800000_i64
        }
    });
    let account = json!({
        "accountUuid": "00000000-0000-4000-8000-000000000001",
        "emailAddress": "claude-one@example.com",
        "displayName": "Example Claude"
    });
    fs::write(
        store.roots.claude.join(".credentials.json"),
        serde_json::to_vec_pretty(&creds).unwrap(),
    )
    .unwrap();
    fs::write(
        &store.roots.claude_json,
        serde_json::to_vec_pretty(&json!({
            "oauthAccount": account,
            "theme": "dark"
        }))
        .unwrap(),
    )
    .unwrap();

    // 首次新增 Claude 官方账号并保存：已有未入库登录归属到新账号，不清空凭据且保留 .claude.json 其他字段。
    let mut session = Session::open(store.clone()).unwrap();
    assert!(session.original.claude.library.official_accounts.is_empty());
    let mut draft = session.original.clone();
    draft.claude.mode = Mode::Official;
    let id1 = draft
        .claude
        .add(Mode::Official, "Claude主号", None)
        .unwrap();
    let view = session
        .save_client(&session.view().revision, &draft, Client::Claude)
        .unwrap();
    let p1 = view.draft.claude.library.selected(Mode::Official).unwrap();
    assert_eq!(p1.id, id1);
    assert_eq!(
        p1.account_id.as_deref(),
        Some("00000000-0000-4000-8000-000000000001")
    );
    assert_eq!(p1.email.as_deref(), Some("claude-one@example.com"));
    assert_eq!(p1.account_name.as_deref(), Some("Example Claude"));
    assert!(p1.official_auth.is_some());

    let disk_creds: Value =
        serde_json::from_slice(&fs::read(store.roots.claude.join(".credentials.json")).unwrap())
            .unwrap();
    assert_eq!(disk_creds, creds);
    let disk_claude_json: Value =
        serde_json::from_slice(&fs::read(&store.roots.claude_json).unwrap()).unwrap();
    assert_eq!(disk_claude_json["oauthAccount"], account);
    assert_eq!(disk_claude_json["theme"], "dark");

    // 重新打开仍识别为已登录并归属账号一。
    let mut session = Session::open(store.clone()).unwrap();
    assert_eq!(
        session
            .original
            .claude
            .library
            .selected(Mode::Official)
            .unwrap()
            .email
            .as_deref(),
        Some("claude-one@example.com")
    );

    // 新增第二个 Claude 官方账号：账号一已归属当前登录，因此清空活动凭据以待新账号登录，账号一保留快照。
    let mut draft2 = session.original.clone();
    draft2.claude.mode = Mode::Official;
    let id2 = draft2
        .claude
        .add(Mode::Official, "Claude副号", None)
        .unwrap();
    let view2 = session
        .save_client(&session.view().revision, &draft2, Client::Claude)
        .unwrap();
    assert!(!store.roots.claude.join(".credentials.json").exists());
    let disk_claude_json: Value =
        serde_json::from_slice(&fs::read(&store.roots.claude_json).unwrap()).unwrap();
    assert!(disk_claude_json.get("oauthAccount").is_none());
    assert_eq!(disk_claude_json["theme"], "dark");
    assert!(view2
        .draft
        .claude
        .library
        .official_accounts
        .iter()
        .find(|p| p.id == id2)
        .unwrap()
        .official_auth
        .is_none());
    assert!(view2
        .draft
        .claude
        .library
        .official_accounts
        .iter()
        .find(|p| p.id == id1)
        .unwrap()
        .official_auth
        .is_some());

    // 切回账号一并保存：恢复 .credentials.json 与 oauthAccount。
    let mut switch = view2.draft.clone();
    switch.claude.library.selected_official = id1;
    session
        .save_client(&view2.revision, &switch, Client::Claude)
        .unwrap();
    let restored_creds: Value =
        serde_json::from_slice(&fs::read(store.roots.claude.join(".credentials.json")).unwrap())
            .unwrap();
    assert_eq!(restored_creds, creds);
    let restored_json: Value =
        serde_json::from_slice(&fs::read(&store.roots.claude_json).unwrap()).unwrap();
    assert_eq!(restored_json["oauthAccount"], account);
}

#[test]
fn claude_first_official_account_adopts_credentials_without_oauth_account() {
    let (_dir, store) = fixture();
    let creds = json!({
        "claudeAiOauth": {
            "accessToken": "example-claude-access-no-acct",
            "refreshToken": "example-claude-refresh-no-acct"
        }
    });
    fs::write(
        store.roots.claude.join(".credentials.json"),
        serde_json::to_vec_pretty(&creds).unwrap(),
    )
    .unwrap();

    let mut session = Session::open(store.clone()).unwrap();
    let mut draft = session.original.clone();
    draft.claude.mode = Mode::Official;
    let id1 = draft.claude.add(Mode::Official, "账号一", None).unwrap();
    let view = session
        .save_client(&session.view().revision, &draft, Client::Claude)
        .unwrap();
    let p1 = view
        .draft
        .claude
        .library
        .official_accounts
        .iter()
        .find(|p| p.id == id1)
        .unwrap();
    assert!(p1.account_id.is_none());
    assert!(p1.official_auth.is_some());
    assert!(store.roots.claude.join(".credentials.json").exists());

    // 无 accountUuid 时再新增账号二：凭据已由账号一快照持有，不再被账号二夺走。
    let mut draft2 = view.draft.clone();
    let id2 = draft2.claude.add(Mode::Official, "账号二", None).unwrap();
    let view2 = session
        .save_client(&view.revision, &draft2, Client::Claude)
        .unwrap();
    assert!(!store.roots.claude.join(".credentials.json").exists());
    assert!(view2
        .draft
        .claude
        .library
        .official_accounts
        .iter()
        .find(|p| p.id == id2)
        .unwrap()
        .official_auth
        .is_none());
}

#[test]
fn codex_first_official_account_adopts_unowned_login_instead_of_clearing() {
    let (_dir, store) = fixture();
    // 合成 JWT payload: {"email":"codex-one@example.com","name":"Example Codex"}
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    let payload =
        URL_SAFE_NO_PAD.encode(r#"{"email":"codex-one@example.com","name":"Example Codex"}"#);
    let id_token = format!("eyJhbGciOiJub25lIn0.{payload}.sig");
    let creds = json!({
        "auth_mode": "chatgpt",
        "tokens": {
            "access_token": "example-codex-access",
            "refresh_token": "example-codex-refresh",
            "account_id": "acct_example_codex_1",
            "id_token": id_token
        }
    });
    fs::write(
        store.roots.codex.join("auth.json"),
        serde_json::to_vec_pretty(&creds).unwrap(),
    )
    .unwrap();

    // 首次新增 Codex 官方账号并保存：已有未入库登录归属到新账号，不删除 auth.json。
    let mut session = Session::open(store.clone()).unwrap();
    assert!(session.original.codex.library.official_accounts.is_empty());
    let mut draft = session.original.clone();
    draft.codex.mode = Mode::Official;
    let id1 = draft.codex.add(Mode::Official, "Codex主号", None).unwrap();
    let view = session
        .save_client(&session.view().revision, &draft, Client::Codex)
        .unwrap();
    let p1 = view.draft.codex.library.selected(Mode::Official).unwrap();
    assert_eq!(p1.id, id1);
    assert_eq!(p1.account_id.as_deref(), Some("acct_example_codex_1"));
    assert_eq!(p1.email.as_deref(), Some("codex-one@example.com"));
    assert_eq!(p1.account_name.as_deref(), Some("Example Codex"));
    assert!(p1.official_auth.is_some());

    let disk_auth: Value =
        serde_json::from_slice(&fs::read(store.roots.codex.join("auth.json")).unwrap()).unwrap();
    assert_eq!(disk_auth["auth_mode"], "chatgpt");
    assert_eq!(disk_auth["tokens"]["access_token"], "example-codex-access");
    assert_eq!(disk_auth["tokens"]["account_id"], "acct_example_codex_1");

    // 重新打开仍识别为已登录并归属账号一。
    let mut session = Session::open(store.clone()).unwrap();
    assert_eq!(
        session
            .original
            .codex
            .library
            .selected(Mode::Official)
            .unwrap()
            .email
            .as_deref(),
        Some("codex-one@example.com")
    );

    // 新增第二个 Codex 官方账号：账号一已归属当前登录，清空 auth.json 以待新账号登录，账号一保留快照。
    let mut draft2 = session.original.clone();
    draft2.codex.mode = Mode::Official;
    let id2 = draft2.codex.add(Mode::Official, "Codex副号", None).unwrap();
    let view2 = session
        .save_client(&session.view().revision, &draft2, Client::Codex)
        .unwrap();
    assert!(!store.roots.codex.join("auth.json").exists());
    assert!(view2
        .draft
        .codex
        .library
        .official_accounts
        .iter()
        .find(|p| p.id == id2)
        .unwrap()
        .official_auth
        .is_none());
    assert!(view2
        .draft
        .codex
        .library
        .official_accounts
        .iter()
        .find(|p| p.id == id1)
        .unwrap()
        .official_auth
        .is_some());

    // 切回账号一并保存：恢复 auth.json。
    let mut switch = view2.draft.clone();
    switch.codex.library.selected_official = id1;
    session
        .save_client(&view2.revision, &switch, Client::Codex)
        .unwrap();
    let restored: Value =
        serde_json::from_slice(&fs::read(store.roots.codex.join("auth.json")).unwrap()).unwrap();
    assert_eq!(restored["tokens"]["access_token"], "example-codex-access");
    assert_eq!(restored["tokens"]["account_id"], "acct_example_codex_1");
}

#[test]
fn switching_codex_accounts_automatically_unbinds_account_scoped_history() {
    let (_dir, store) = fixture();
    fs::create_dir_all(store.roots.codex.join("sessions/2026/12/28")).unwrap();
    fs::create_dir_all(store.roots.codex.join("archived_sessions")).unwrap();
    let active_rollout = store
        .roots
        .codex
        .join("sessions/2026/12/28/rollout-active.jsonl");
    let archived_rollout = store
        .roots
        .codex
        .join("archived_sessions/rollout-archived.jsonl");
    let unscoped_rollout = store
        .roots
        .codex
        .join("sessions/2026/12/28/rollout-legacy.jsonl");
    fs::write(
        &active_rollout,
        "{\"type\":\"session_meta\",\"payload\":{\"account_scoped\":true,\"creator_user_id\":\"user-1\",\"creator_account_id\":\"acct-1\",\"id\":\"thread-1\",\"model_provider\":\"openai\"}}\r\n{\"type\":\"event_msg\",\"payload\":\"keep\"}\r\n",
    )
    .unwrap();
    fs::write(
        &archived_rollout,
        "{\"type\":\"session_meta\",\"payload\":{\"account_scoped\":true,\"creator_user_id\":\"user-2\",\"creator_account_id\":\"acct-2\",\"id\":\"thread-2\",\"model_provider\":\"custom\"}}\n",
    )
    .unwrap();
    let legacy_content =
        "{\"type\":\"session_meta\",\"payload\":{\"id\":\"thread-3\",\"model_provider\":\"custom\"}}\n";
    fs::write(&unscoped_rollout, legacy_content).unwrap();
    let fixed_mtime = filetime::FileTime::from_unix_time(1_700_000_000, 0);
    filetime::set_file_mtime(&active_rollout, fixed_mtime).unwrap();

    let db_path = store.roots.codex.join("state_5.sqlite");
    let db = Connection::open(&db_path).unwrap();
    db.execute_batch(
        "CREATE TABLE threads (id TEXT PRIMARY KEY, model_provider TEXT, creator_user_id TEXT, creator_account_id TEXT);
         INSERT INTO threads VALUES ('thread-1', 'openai', 'user-1', 'acct-1');
         INSERT INTO threads VALUES ('thread-2', 'custom', 'user-2', 'acct-2');",
    )
    .unwrap();

    // 仅保存 Claude 配置不会触碰 Codex 的历史对话与数据库。
    let mut session = Session::open(store.clone()).unwrap();
    let mut claude_draft = session.original.clone();
    claude_draft
        .claude
        .add(Mode::Official, "Claude账号", None)
        .unwrap();
    session
        .save_client(&session.view().revision, &claude_draft, Client::Claude)
        .unwrap();
    assert!(fs::read_to_string(&active_rollout)
        .unwrap()
        .contains("account_scoped"));
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM threads WHERE creator_account_id IS NOT NULL",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        2
    );

    // 保存/切换 Codex 活动配置后：自动解除所有账号归属，保留原 model_provider、换行符及 mtime，不产生全量备份。
    let mut codex_draft = session.original.clone();
    let id1 = codex_draft
        .codex
        .add(Mode::Official, "账号一", None)
        .unwrap();
    codex_draft.codex.library.official_accounts[0].official_auth = Some(
        json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "access_token": "access-1",
                "refresh_token": "refresh-1",
                "account_id": "acct-1",
                "id_token": "id-1"
            }
        })
        .to_string(),
    );
    let id2 = codex_draft
        .codex
        .add(Mode::Official, "账号二", None)
        .unwrap();
    codex_draft.codex.library.official_accounts[1].official_auth = Some(
        json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "access_token": "access-2",
                "refresh_token": "refresh-2",
                "account_id": "acct-2",
                "id_token": "id-2"
            }
        })
        .to_string(),
    );
    codex_draft.codex.library.select(Mode::Official, id1);
    session
        .save_client(&session.view().revision, &codex_draft, Client::Codex)
        .unwrap();

    for path in [&active_rollout, &archived_rollout] {
        let text = fs::read_to_string(path).unwrap();
        assert!(!text.contains("account_scoped"), "{text}");
        assert!(!text.contains("creator_user_id"), "{text}");
        assert!(!text.contains("creator_account_id"), "{text}");
    }
    assert!(fs::read_to_string(&active_rollout)
        .unwrap()
        .contains("\"model_provider\":\"openai\""));
    assert!(fs::read_to_string(&active_rollout)
        .unwrap()
        .contains("\r\n"));
    assert_eq!(
        filetime::FileTime::from_last_modification_time(&fs::metadata(&active_rollout).unwrap()),
        fixed_mtime
    );
    assert_eq!(
        fs::read_to_string(&unscoped_rollout).unwrap(),
        legacy_content
    );
    assert!(fs::read_to_string(&archived_rollout)
        .unwrap()
        .contains("\"model_provider\":\"custom\""));
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM threads WHERE creator_user_id IS NOT NULL OR creator_account_id IS NOT NULL",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        db.query_row(
            "SELECT model_provider FROM threads WHERE id = 'thread-2'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "custom"
    );
    assert!(!store.roots.codex.join("backups_state").exists());

    // 若账号一产生新绑定会话后切换到账号二，但数据库更新失败，应回滚且阻止写入新凭据。
    fs::write(
        &active_rollout,
        "{\"type\":\"session_meta\",\"payload\":{\"account_scoped\":true,\"creator_user_id\":\"user-1\",\"creator_account_id\":\"acct-1\",\"id\":\"thread-1\",\"model_provider\":\"openai\"}}\n",
    )
    .unwrap();
    db.execute_batch(
        "UPDATE threads SET creator_user_id = 'user-1', creator_account_id = 'acct-1' WHERE id = 'thread-1';
         CREATE TRIGGER fail_unbind BEFORE UPDATE ON threads BEGIN SELECT RAISE(ABORT, 'unbind failed'); END;",
    )
    .unwrap();
    let before_switch = store.snapshot().unwrap();
    let mut switch_draft = session.original.clone();
    switch_draft.codex.library.select(Mode::Official, id2);
    assert!(session
        .save_client(&session.view().revision, &switch_draft, Client::Codex)
        .is_err());
    assert_eq!(store.snapshot().unwrap(), before_switch);
    assert!(fs::read_to_string(&active_rollout)
        .unwrap()
        .contains("account_scoped"));
}

#[test]
fn switching_modes_keeps_user_skill_settings_and_comments() {
    let (_dir, store) = fixture();
    let path = store.roots.codex.join("config.toml");
    let block = "# example note\n[[skills.config]]\nname = \"example-skill\"\nenabled = false\n";
    fs::write(&path, format!("model = \"example\"\n\n{block}")).unwrap();
    let mut session = Session::open(store).unwrap();
    custom(&mut session);
    assert!(fs::read_to_string(&path).unwrap().contains(block));
    official(&mut session);
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains(block), "{text}");
    text.parse::<toml_edit::DocumentMut>().unwrap();
}
