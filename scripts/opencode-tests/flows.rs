use crate::{accounts, opencode, opencode_local, settings, AppHandle};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

// OAuth 与用量命令共享传输夹具，同一时刻只能由一个用例安装。
static TRANSPORT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn credential(workspace: &str) -> opencode::Credential {
    opencode::Credential {
        server: opencode::SERVER.into(),
        workspace_id: workspace.into(),
        workspace_name: "Fixture".into(),
        email: "fixture@example.invalid".into(),
        user_id: "fixture".into(),
        access: format!("access-{workspace}"),
        refresh: format!("refresh-{workspace}"),
        expires_at: chrono::Utc::now().timestamp_millis() - 1,
    }
}
fn add(id: &str, workspace: &str) -> String {
    let blob = credential(workspace).seal().unwrap();
    settings::mutate(|s| {
        s.accounts.push(accounts::Account {
            id: id.into(),
            kind: "opencode".into(),
            token: workspace.into(),
            note: String::new(),
            opencode_auth: Some(blob.clone()),
            auto_refresh_token: true,
            status: None,
        });
        Ok(())
    })
    .unwrap();
    blob
}

#[tokio::test]
async fn independent_sessions_refresh_once_and_switch_the_selected_native_workspace() {
    let _transport = TRANSPORT.lock().await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let requests = calls.clone();
    opencode::tests::set_transport(Some(Arc::new(move |method, path, secret| {
        requests
            .lock()
            .unwrap()
            .push((method.to_string(), path.to_string()));
        if method == "POST" && path == "/auth/device/code" {
            assert!(serde_json::from_str::<Value>(secret)
                .unwrap()
                .get("note")
                .is_none());
            return Ok((
                200,
                json!({"device_code":"device-fixture","user_code":"TEST",
            "verification_uri_complete":"/console/device?user_code=TEST-CODE&client_id=opencode-cli","expires_in":60,"interval":1}),
            ));
        }
        if method == "POST" {
            let body: Value = serde_json::from_str(secret).unwrap();
            let workspace = body["refresh_token"]
                .as_str()
                .and_then(|s| s.strip_prefix("refresh-"))
                .unwrap_or("wrk_authorized");
            return Ok((
                200,
                json!({"access_token":format!("new-{workspace}"),"refresh_token":format!("rotated-{workspace}"),
                "expires_in":3600,"org_id":workspace}),
            ));
        }
        let workspace = secret.strip_prefix("new-").unwrap();
        Ok((
            200,
            if path == "/api/user" {
                json!({"email":"fixture@example.invalid"})
            } else {
                json!({"org":{"id":workspace,"name":"Fixture"},"userId":"fixture","hasGoSubscription":true})
            },
        ))
    })));
    let original = add("refresh-a", "wrk_a");
    add("refresh-b", "wrk_b");
    let (a, b, c) = tokio::join!(
        opencode::credential(&AppHandle, "refresh-a", None),
        opencode::credential(&AppHandle, "refresh-a", None),
        opencode::credential(&AppHandle, "refresh-b", None)
    );
    assert_eq!(a.unwrap().access, b.unwrap().access);
    assert_eq!(c.unwrap().access, "new-wrk_b");
    assert_eq!(
        calls.lock().unwrap().len(),
        2,
        "one exchange per account despite concurrent reads"
    );
    assert_ne!(
        accounts::account_snapshot("refresh-a")
            .unwrap()
            .opencode_auth
            .unwrap(),
        original
    );
    // 401 重试请求引用已被替换的 access token 时直接读取新副本，不再次轮换。
    opencode::credential(&AppHandle, "refresh-a", Some("access-wrk_a"))
        .await
        .unwrap();
    assert_eq!(calls.lock().unwrap().len(), 2);

    let start =
        opencode::opencode_oauth_start(Some("wrk_authorized".into()), Some("工作账户".into()))
            .await
            .unwrap();
    assert_eq!(
        start["url"],
        "https://opencode.ai/console/device?user_code=TEST-CODE&client_id=opencode-cli"
    );
    let id = start["id"].as_str().unwrap().to_string();
    assert_eq!(
        opencode::opencode_oauth_poll(AppHandle, id.clone())
            .await
            .unwrap()["state"],
        "pending"
    );
    tokio::time::sleep(std::time::Duration::from_millis(1050)).await;
    let result = opencode::opencode_oauth_poll(AppHandle, id).await.unwrap();
    assert_eq!(result["state"], "complete");
    assert_eq!(
        settings::read(|s| s
            .accounts
            .iter()
            .find(|a| a.token == "wrk_authorized")
            .unwrap()
            .note
            .clone())
        .unwrap(),
        "工作账户"
    );
    let count = settings::read(|s| s.accounts.len()).unwrap();
    let start =
        opencode::opencode_oauth_start(Some("wrk_authorized".into()), Some("工作账户".into()))
            .await
            .unwrap();
    let id = start["id"].as_str().unwrap().to_string();
    tokio::time::sleep(std::time::Duration::from_millis(1050)).await;
    let (result, ()) = tokio::join!(
        opencode::opencode_oauth_poll(AppHandle, id.clone()),
        async {
            opencode::opencode_oauth_cancel(id).unwrap();
        }
    );
    assert_eq!(result.unwrap_err(), "opencode_oauth_cancelled");
    assert_eq!(settings::read(|s| s.accounts.len()).unwrap(), count);
    opencode::tests::set_transport(None);

    disabled_renewal_contract().await;
    native_contract().await;
}

// 与上面的传输夹具顺序执行，不让全局测试传输被不同用例互相替换。
async fn disabled_renewal_contract() {
    add("renewal-disabled", "wrk_disabled");
    let calls = Arc::new(Mutex::new(Vec::new()));
    let requests = calls.clone();
    opencode::tests::set_transport(Some(Arc::new(move |method, path, access| {
        requests.lock().unwrap().push((method.to_string(), path.to_string()));
        if method == "POST" {
            // 请求已经发出才关闭：新凭据仍必须落盘，不能丢失轮换后的 refresh token。
            settings::mutate(|s| {
                s.accounts.iter_mut().find(|a| a.id == "renewal-disabled").unwrap().auto_refresh_token = false;
                Ok(())
            }).unwrap();
            return Ok((200, json!({"access_token":"renewed-access","refresh_token":"renewed-refresh",
                "expires_in":3600,"org_id":"wrk_disabled"})));
        }
        if path == "/api/disable-during-read" {
            settings::mutate(|s| {
                s.accounts.iter_mut().find(|a| a.id == "renewal-disabled").unwrap().auto_refresh_token = false;
                Ok(())
            }).unwrap();
        }
        Ok((if path == "/api/ok" || access == "renewed-access" { 200 } else { 401 }, json!({})))
    })));
    for remaining in [3_600_000, 1000, -1000] {
        let mut auth = credential("wrk_disabled");
        auth.expires_at = chrono::Utc::now().timestamp_millis() + remaining;
        let blob = auth.seal().unwrap();
        settings::mutate(|s| {
            let account = s.accounts.iter_mut().find(|a| a.id == "renewal-disabled").unwrap();
            account.auto_refresh_token = false;
            account.opencode_auth = Some(blob.clone());
            Ok(())
        }).unwrap();
        calls.lock().unwrap().clear();
        opencode::account_get(&AppHandle, "renewal-disabled", "/api/ok").await.unwrap();
        assert_eq!(opencode::account_get(&AppHandle, "renewal-disabled", "/api/unauthorized").await.unwrap_err(), "opencode_http_401");
        assert_eq!(*calls.lock().unwrap(), vec![("GET".to_string(), "/api/ok".to_string()),
            ("GET".to_string(), "/api/unauthorized".to_string())]);
        assert_eq!(accounts::account_snapshot("renewal-disabled").unwrap().opencode_auth, Some(blob));
    }
    let mut fresh = credential("wrk_disabled");
    fresh.expires_at = chrono::Utc::now().timestamp_millis() + 3_600_000;
    settings::mutate(|s| {
        let account = s.accounts.iter_mut().find(|a| a.id == "renewal-disabled").unwrap();
        account.auto_refresh_token = true;
        account.opencode_auth = Some(fresh.seal()?);
        Ok(())
    }).unwrap();
    calls.lock().unwrap().clear();
    assert_eq!(opencode::account_get(&AppHandle, "renewal-disabled", "/api/disable-during-read").await.unwrap_err(), "opencode_http_401");
    assert_eq!(calls.lock().unwrap().len(), 1, "setting changed before the 401 retry must be re-read");
    settings::mutate(|s| {
        let account = s.accounts.iter_mut().find(|a| a.id == "renewal-disabled").unwrap();
        account.auto_refresh_token = true;
        account.opencode_auth = Some(credential("wrk_disabled").seal()?);
        Ok(())
    }).unwrap();
    calls.lock().unwrap().clear();
    opencode::account_get(&AppHandle, "renewal-disabled", "/api/unauthorized").await.unwrap();
    assert_eq!(*calls.lock().unwrap(), vec![("POST".to_string(), "/auth/device/token".to_string()),
        ("GET".to_string(), "/api/unauthorized".to_string())]);
    let account = accounts::account_snapshot("renewal-disabled").unwrap();
    assert!(!account.auto_refresh_token);
    assert_eq!(opencode::account_credential(&account).unwrap().refresh, "renewed-refresh");
    opencode::tests::set_transport(None);
}

struct TempDb(std::path::PathBuf);
impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
async fn native_contract() {
    let _fixture = opencode_local::tests::native_fixture_lock().lock().await;
    let file = TempDb(std::env::temp_dir().join(format!(
        "maa-opencode-fixture-{}-{}.sqlite",
        std::process::id(),
        accounts::new_id()
    )));
    let db = rusqlite::Connection::open(&file.0).unwrap();
    db.execute_batch("CREATE TABLE credential(id TEXT PRIMARY KEY,integration_id TEXT,value TEXT,active INTEGER,time_created INTEGER,time_updated INTEGER);").unwrap();
    let native_auth = |workspace: &str| {
        json!({"type":"oauth","methodID":"device","access":"native-access-never-replaced",
        "refresh":"native-refresh-never-replaced","expires":1,"metadata":{"server":opencode::SERVER,"orgID":workspace,"orgName":"Fixture"}}).to_string()
    };
    for (id, workspace, active) in [("cred_a", "wrk_a", 1), ("cred_b", "wrk_b", 0)] {
        db.execute(
            "INSERT INTO credential VALUES(?1,'opencode',?2,?3,1,1)",
            rusqlite::params![id, native_auth(workspace), active],
        )
        .unwrap();
    }
    settings::mutate(|s| {
        s.opencode_client.db_path = file.0.to_string_lossy().into();
        Ok(())
    })
    .unwrap();
    let db_path = file.0.clone();
    let state = Arc::new(Mutex::new("pending".to_string()));
    let status = state.clone();
    let activations = Arc::new(Mutex::new(Vec::new()));
    let activated = activations.clone();
    let oauth_calls = Arc::new(Mutex::new(Vec::new()));
    let calls = oauth_calls.clone();
    opencode_local::tests::set_runner(Some(Arc::new(move |args| {
        let db = rusqlite::Connection::open(&db_path).unwrap();
        if args == ["--version"] {
            return Ok("2.1.0".into());
        }
        assert_eq!(args[0], "api");
        let response = match (args[1], args[2]) {
            ("get", "/api/credential") => {
                let mut s = db.prepare("SELECT id,value FROM credential").unwrap();
                json!(s.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).unwrap()
                    .map(|r|{let (id,value)=r.unwrap();json!({"id":id,"integrationID":"opencode","value":serde_json::from_str::<Value>(&value).unwrap()})}).collect::<Vec<_>>())
            }
            ("post", "/api/credential") => {
                let input: Value = serde_json::from_str(args[4]).unwrap();
                assert_eq!(input["integrationID"], "opencode");
                assert_eq!(input["activate"], true);
                let login = &input["value"];
                assert_eq!(login["type"], "oauth");
                assert_eq!(login["methodID"], "device");
                assert_eq!(login["metadata"]["accountID"], "account_fixture");
                assert_eq!(login["metadata"]["orgID"], "wrk_saved");
                assert_eq!(login["access"], "replacement-access");
                assert_eq!(login["refresh"], "fresh-refresh");
                db.execute("UPDATE credential SET active=0", []).unwrap();
                db.execute(
                    "INSERT INTO credential VALUES(?1,'opencode',?2,1,4,4)",
                    rusqlite::params![input["id"].as_str().unwrap(), login.to_string()],
                )
                .unwrap();
                // Native commit succeeded, but the response was lost.
                return Err("opencode_cli_timeout".into());
            }
            ("post", path) if path.ends_with("/activate") => {
                let id = path
                    .strip_prefix("/api/credential/")
                    .unwrap()
                    .strip_suffix("/activate")
                    .unwrap();
                activated.lock().unwrap().push(id.to_string());
                db.execute("UPDATE credential SET active=(id=?1)", [id])
                    .unwrap();
                Value::Null
            }
            ("get", "/api/integration/opencode") => {
                // A cold V2 server can serve credentials before the device plugin loads.
                let mut calls = calls.lock().unwrap();
                calls.push("get");
                match calls.len() {
                    1 => return Err("opencode_client_http_404".into()),
                    2 => json!({"id":"opencode","methods":[{"type":"key"},{"type":"env"}]}),
                    _ => {
                        json!({"data":{"id":"opencode","methods":[{"type":"oauth","id":"device"}]}})
                    }
                }
            }
            ("post", "/api/integration/opencode/connect/oauth") => {
                let mut calls = calls.lock().unwrap();
                calls.push("post");
                if calls.len() < 4 {
                    return Err("opencode_client_http_500".into());
                }
                assert_eq!(args[3], "--data");
                assert_eq!(
                    serde_json::from_str::<Value>(args[4]).unwrap()["methodID"],
                    "device"
                );
                json!({"attemptID":"attempt_fixture","url":"https://opencode.ai/console/device?code=TEST","instructions":"Fixture"})
            }
            ("get", "/api/integration/opencode/connect/oauth/attempt_fixture") => {
                json!({"status":*status.lock().unwrap()})
            }
            ("delete", "/api/integration/opencode/connect/oauth/attempt_fixture") => Value::Null,
            _ => panic!("unexpected native API route"),
        };
        Ok(response.to_string())
    })));
    assert_eq!(opencode_local::read_identities().unwrap().len(), 2);
    let app_blob = accounts::account_snapshot("refresh-b")
        .unwrap()
        .opencode_auth;
    assert_eq!(
        opencode_local::opencode_switch_local(AppHandle, "refresh-b".into())
            .await
            .unwrap()["state"],
        "complete"
    );
    assert_eq!(*activations.lock().unwrap(), vec!["cred_b"]);
    assert!(oauth_calls.lock().unwrap().is_empty());
    assert_eq!(
        accounts::account_snapshot("refresh-b")
            .unwrap()
            .opencode_auth,
        app_blob
    );
    assert_eq!(
        db.query_row("SELECT value FROM credential WHERE id='cred_b'", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap(),
        native_auth("wrk_b")
    );

    add("saved-login", "wrk_saved");
    opencode::tests::set_transport(Some(Arc::new(|method, path, _| match (method, path) {
        ("POST", "/auth/device/token") => Ok((
            200,
            json!({"access_token":"fresh-access",
                "refresh_token":"fresh-refresh","expires_in":3600,"org_id":"wrk_saved"}),
        )),
        ("GET", "/api/orgs/current") => Ok((200, json!({"org":{"id":"wrk_other"}}))),
        _ => panic!("workspace mismatch must stop verification"),
    })));
    let failed = opencode_local::opencode_switch_local(AppHandle, "saved-login".into())
        .await
        .unwrap();
    assert_eq!(failed["clients"][0]["error"], "opencode_workspace_mismatch");
    assert!(oauth_calls.lock().unwrap().is_empty());
    assert_eq!(opencode_local::read_identities().unwrap().len(), 2);

    // Reauthorizing the same member while the workspace request is in flight must
    // not let the new session inherit the previous session's verification.
    let saved = accounts::account_snapshot("saved-login").unwrap();
    let mut replacement = opencode::account_credential(&saved).unwrap();
    replacement.access = "replacement-access".into();
    opencode::tests::set_transport(Some(Arc::new(move |_, path, access| match path {
        "/api/orgs/current" => {
            assert_eq!(access, "fresh-access");
            accounts::replace_opencode_auth(
                &AppHandle,
                "saved-login",
                saved.opencode_auth.as_deref(),
                &replacement,
            )?;
            Ok((200, json!({"org":{"id":"wrk_saved"},"userId":"fixture"})))
        }
        "/api/user" => {
            assert_eq!(access, "fresh-access");
            Ok((200, json!({"id":"account_fixture","email":"fixture@example.invalid"})))
        }
        _ => panic!("unexpected Console request during reauthorization"),
    })));
    let changed = opencode_local::opencode_switch_local(AppHandle, "saved-login".into())
        .await
        .unwrap();
    assert_eq!(changed["clients"][0]["error"], "account_changed");
    assert_eq!(opencode_local::read_identities().unwrap().len(), 2);
    assert!(oauth_calls.lock().unwrap().is_empty());

    opencode::tests::set_transport(Some(Arc::new(|method, path, _| {
        let body = match (method, path) {
            ("GET", "/api/orgs/current") => {
                json!({"org":{"id":"wrk_saved","name":"Saved"},"userId":"fixture"})
            }
            ("GET", "/api/user") => {
                json!({"id":"account_fixture","email":"fixture@example.invalid"})
            }
            _ => panic!("unexpected Console request"),
        };
        Ok((200, body))
    })));
    let result = opencode_local::opencode_switch_local(AppHandle, "saved-login".into())
        .await
        .unwrap();
    assert_eq!(result["switched"], true);
    assert!(!result.to_string().contains("replacement-access"));
    assert!(!result.to_string().contains("fresh-refresh"));
    assert!(oauth_calls.lock().unwrap().is_empty());
    opencode::tests::set_transport(None);
    for id in ["refresh-b", "saved-login", "refresh-b"] {
        let result = opencode_local::opencode_switch_local(AppHandle, id.into())
            .await
            .unwrap();
        assert_eq!(result["switched"], true);
    }
    assert_eq!(opencode_local::read_identities().unwrap().len(), 3);
    assert!(oauth_calls.lock().unwrap().is_empty());

    // An imported workspace with no independent authorization still needs device login.
    accounts::save_opencode(&AppHandle, None, "wrk_native_new", "", "", None).unwrap();
    let imported = settings::read(|s| s.accounts.last().unwrap().id.clone()).unwrap();
    let started = opencode_local::opencode_switch_local(AppHandle, imported.clone())
        .await
        .unwrap();
    assert_eq!(*oauth_calls.lock().unwrap(), ["get", "get", "get", "post"]);
    assert_eq!(started["state"], "pending");
    let mut attempt_id = started["id"].as_str().unwrap().to_string();
    assert!(opencode_local::with_client_config_update(||Ok(())).is_err());
    assert!(opencode_local::opencode_switch_local(AppHandle, "refresh-a".into())
        .await
        .is_err());
    assert_eq!(
        opencode_local::opencode_client_oauth_poll(attempt_id.clone(), false)
            .await
            .unwrap()["state"],
        "pending"
    );
    // 浏览器选错工作区；模拟官方 OAuth 创建并激活后，适配器必须回滚原登录。
    db.execute(
        "INSERT INTO credential VALUES('cred_wrong','opencode',?1,1,2,2)",
        [native_auth("wrk_wrong")],
    )
    .unwrap();
    db.execute("UPDATE credential SET active=0 WHERE id!='cred_wrong'", [])
        .unwrap();
    *state.lock().unwrap() = "complete".into();
    assert_eq!(
        opencode_local::opencode_client_oauth_poll(attempt_id.clone(), false)
            .await
            .unwrap()["clients"][0]["error"],
        "opencode_workspace_mismatch"
    );
    assert_eq!(
        db.query_row("SELECT id FROM credential WHERE active=1", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "cred_b"
    );
    *state.lock().unwrap() = "pending".into();
    let started = opencode_local::opencode_switch_local(AppHandle, imported.clone()).await.unwrap();
    attempt_id = started["id"].as_str().unwrap().to_string();
    assert_eq!(
        opencode_local::opencode_client_oauth_poll(attempt_id.clone(), true)
            .await
            .unwrap()["state"],
        "cancelled"
    );
    assert!(
        opencode_local::opencode_client_oauth_poll(attempt_id.clone(), true)
            .await
            .is_ok()
    );
    let started = opencode_local::opencode_switch_local(AppHandle, imported).await.unwrap();
    attempt_id = started["id"].as_str().unwrap().to_string();
    db.execute(
        "INSERT INTO credential VALUES('cred_new','opencode',?1,0,3,3)",
        [native_auth("wrk_native_new")],
    )
    .unwrap();
    *state.lock().unwrap() = "complete".into();
    assert_eq!(
        opencode_local::opencode_client_oauth_poll(attempt_id.clone(), false)
            .await
            .unwrap()["state"],
        "complete"
    );
    assert_eq!(
        db.query_row("SELECT id FROM credential WHERE active=1", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "cred_new"
    );
    opencode_local::tests::set_runner(None);
    settings::mutate(|s| {
        s.opencode_client.db_path.clear();
        Ok(())
    })
    .unwrap();
    drop(db);
}

#[tokio::test]
async fn overlapping_usage_queries_share_downloads_but_keep_their_own_ranges_and_errors() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    let _transport = TRANSPORT.lock().await;
    let root = tempfile::tempdir().unwrap();
    let mut auth = credential("wrk_usage");
    auth.expires_at += 3_600_000;
    let id = accounts::save_opencode(&AppHandle, Some(&auth), "wrk_usage", "", "", None)
        .unwrap().account.id;
    let rounds = Arc::new(AtomicUsize::new(0));
    let event_at = chrono::Utc::now().timestamp_millis() - 1000;
    let checks = Arc::new(AtomicUsize::new(0));
    let mut events = crate::check_events().subscribe();
    let fail_checks = Arc::new(AtomicBool::new(false));
    let unavailable = fail_checks.clone();
    let fail = Arc::new(AtomicBool::new(false));
    let (count, reconciled, offline) = (rounds.clone(), checks.clone(), fail.clone());
    opencode::tests::set_transport(Some(Arc::new(move |method, path, _| {
        assert_eq!(method, "GET");
        let url = reqwest::Url::parse(&format!("https://example.invalid{path}")).unwrap();
        let body = match url.path() {
            "/api/orgs/current" => {
                count.fetch_add(1, SeqCst);
                json!({"org":{"id":"wrk_usage"},"role":"owner"})
            }
            "/api/request-logs" => {
                // 独立分段可能有多页，按工作区校验次数统计真实下载轮数。
                let query: std::collections::HashMap<_, _> = url.query_pairs().collect();
                assert_eq!(query["limit"], "100");
                if offline.load(SeqCst) { return Err("opencode_network_error".into()); }
                let until = query["until"].parse::<i64>().unwrap();
                let since = query["since"].parse::<i64>().unwrap();
                if !(since..=until).contains(&event_at) {
                    return Ok((200, json!({"until":until,"nextCursor":null,"items":[]})));
                }
                json!({"until":until,"nextCursor":null,"items":[{
                    "category":"inference","provider":"opencode","product":"go",
                    "id":"fixture","model":"model","startedAt":event_at,"inputTokens":42
                }]})
            }
            "/api/usage/summary" => {
                reconciled.fetch_add(1, SeqCst);
                if unavailable.load(SeqCst) { return Err("opencode_network_error".into()); }
                json!({"totalInputTokens":"0","totalOutputTokens":"0","totalCacheReadTokens":"0",
                    "totalCacheWrite5mTokens":"0","totalCacheWrite1hTokens":"0"})
            }
            "/api/usage/cost-by-day" => json!([]),
            "/api/usage/models" => json!({"items":[],"pageInfo":{"page":1,"pageCount":1}}),
            _ => panic!("unexpected path"),
        };
        Ok((200, body))
    })));
    let fetch = |mode: &str, end| crate::opencode_store::opencode_usage_fetch(
        AppHandle, id.clone(), None, end, Some(mode.to_string()), Some(0),
    );
    let scenario = crate::paths::ARCHIVE_DIR.scope(root.path().to_owned(), async {
        let gate = opencode::tests::hold_next_summary();
        let (full, small, second) = tokio::join!(biased;
            fetch("full", None), fetch("sync", Some(1)), fetch("full", None)
        );
        let full = full.unwrap();
        assert_eq!(full["agg"]["totalTokens"], 42.0);
        assert_eq!(full["agg"]["reconciliation"]["state"], "pending");
        assert_eq!(small.unwrap()["agg"]["totalTokens"], 0.0);
        assert_eq!(second.unwrap()["agg"]["reconciliation"], full["agg"]["reconciliation"]);
        gate.wait().await;
        let read = fetch("read", None).await.unwrap();
        assert_eq!(read["agg"]["totalTokens"], 42.0);
        assert_eq!(read["agg"]["reconciliation"]["state"], "pending");
        assert_eq!(checks.load(SeqCst), 0);
        gate.wait().await;
        let event = events.recv().await.unwrap();
        assert_eq!(event["accountId"], id);
        assert_eq!(event["workspaceId"], "wrk_usage");
        assert_eq!(event["reconciliation"]["checkId"], full["agg"]["reconciliation"]["checkId"]);
        assert_eq!(event["reconciliation"]["state"], "matched");
        assert_eq!(fetch("read", None).await.unwrap()["agg"]["reconciliation"], event["reconciliation"]);
        assert_eq!((rounds.load(SeqCst), checks.load(SeqCst)), (1, 1));

        let (incremental, manual) = tokio::join!(biased; fetch("sync", None), fetch("full", None));
        assert!(incremental.unwrap()["syncError"].is_null());
        assert!(manual.unwrap()["syncError"].is_null());
        events.recv().await.unwrap();
        assert_eq!((rounds.load(SeqCst), checks.load(SeqCst)), (3, 2));

        fail.store(true, SeqCst);
        let (failed, waiting, read) = tokio::join!(biased;
            fetch("full", None), fetch("sync", None), fetch("read", None)
        );
        for result in [failed, waiting] {
            let entry = result.unwrap();
            assert_eq!(entry["syncError"], "opencode_network_error");
            assert_eq!(entry["agg"]["totalTokens"], 42.0);
        }
        assert!(read.unwrap()["syncError"].is_null());
        assert_eq!(rounds.load(SeqCst), 4);
        fail.store(false, SeqCst);
        assert!(fetch("sync", None).await.unwrap()["syncError"].is_null());
        assert_eq!(rounds.load(SeqCst), 5);
        assert_eq!(checks.load(SeqCst), 2);

        // 旧核对未完成时连续刷新。旧结果不能发布，中间批次合并到最后一次。
        let gate = opencode::tests::hold_next_summary();
        let first = fetch("full", None).await.unwrap();
        gate.wait().await;
        fetch("full", None).await.unwrap();
        let newest = fetch("full", None).await.unwrap();
        assert_ne!(first["agg"]["reconciliation"]["checkId"], newest["agg"]["reconciliation"]["checkId"]);
        fail_checks.store(true, SeqCst);
        gate.wait().await;
        let failed = events.recv().await.unwrap();
        assert_eq!(failed["reconciliation"]["checkId"], newest["agg"]["reconciliation"]["checkId"]);
        assert_eq!(failed["reconciliation"]["state"], "unavailable");
        assert_eq!(checks.load(SeqCst), 4);
        let read = fetch("read", None).await.unwrap();
        assert!(read["syncError"].is_null());
        assert_eq!(read["syncedAt"], newest["syncedAt"]);
        assert_eq!(read["agg"]["totalTokens"], 42.0);

        // 归档恢复时作废旧核对，后续新请求仍能正常发布。
        fail_checks.store(false, SeqCst);
        let gate = opencode::tests::hold_next_summary();
        fetch("full", None).await.unwrap();
        gate.wait().await;
        let backup = crate::opencode_store::export_archives().unwrap();
        crate::opencode_store::import_archives(&backup).await.unwrap();
        assert!(fetch("read", None).await.unwrap()["agg"]["reconciliation"].is_null());
        let restored = fetch("full", None).await.unwrap();
        gate.wait().await;
        let event = events.recv().await.unwrap();
        assert_eq!(event["reconciliation"]["checkId"], restored["agg"]["reconciliation"]["checkId"]);
        assert_eq!(event["reconciliation"]["state"], "matched");
        assert!(events.try_recv().is_err());
    });
    tokio::time::timeout(std::time::Duration::from_secs(8), scenario).await.unwrap();
    opencode::tests::set_transport(None);
}

#[tokio::test]
async fn console_client_reuses_one_socket_until_proxy_changes_and_never_follows_redirects() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::time::Duration;
    // 每个端口只接收一条连接。第二次 GET 只可能通过首条连接完成。
    let serve = |replies: Vec<&'static str>| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            drop(listener);
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader = BufReader::new(stream);
            for status in replies {
                loop {
                    let mut line = String::new();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" { break; }
                }
                write!(reader.get_mut(), "HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n").unwrap();
            }
        });
        (url, server)
    };
    let (origin, direct) = serve(vec!["200 OK", "200 OK"]);
    let (proxy, proxied) = serve(vec!["307 Temporary Redirect\r\nLocation: /elsewhere"]);
    for (mode, url, expected) in [("direct", "", 200), ("direct", "", 200), ("custom", proxy.as_str(), 307)] {
        settings::mutate(|s| {
            s.proxy = crate::proxy::ProxyConfig { mode: mode.into(), url: url.into() };
            Ok(())
        }).unwrap();
        let response = crate::http::private_client().unwrap().get(&origin)
            .timeout(Duration::from_secs(5)).send().await.unwrap();
        assert_eq!(response.status().as_u16(), expected);
        response.bytes().await.unwrap();
    }
    direct.join().unwrap();
    proxied.join().unwrap();
    settings::mutate(|s| { s.proxy = Default::default(); Ok(()) }).unwrap();
}

#[test]
fn desktop_command_futures_are_send() {
    fn send<T: Send>(_: T) {}
    send(opencode::opencode_oauth_poll(AppHandle, "fixture".into()));
    send(opencode_local::opencode_switch_local(AppHandle, "fixture".into()));
    send(crate::opencode_store::opencode_usage_fetch(
        AppHandle,
        "fixture".into(),
        None,
        None,
        None,
        None,
    ));
}
