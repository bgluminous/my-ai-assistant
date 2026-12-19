//! Each distinct local database is addressed explicitly by an owned native server.
//! This avoids `api` silently attaching to another installation's background service.
//! The server is retained during OAuth and stopped on completion/cancellation.
use crate::{accounts, local_client as common, opencode, opencode_local as local};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::Read,
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

struct NativeServer {
    child: Child,
    url: String,
    password: String,
    _dir: tempfile::TempDir,
    #[cfg(windows)]
    _job: OwnedJob,
}
impl Drop for NativeServer {
    fn drop(&mut self) {
        #[cfg(windows)]
        self._job.close();
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let _ = Command::new("kill")
                .args(["-TERM", &self.child.id().to_string()])
                .output();
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline && self.child.try_wait().ok().flatten().is_none() {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl NativeServer {
    fn request(
        &self,
        method: &str,
        path: &str,
        data: Option<Value>,
        timeout: Duration,
    ) -> Result<Value, String> {
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| "opencode_cli_failed")?;
        let method = reqwest::Method::from_bytes(method.to_uppercase().as_bytes())
            .map_err(|_| "opencode_cli_failed")?;
        let mut request = client
            .request(method, format!("{}{path}", self.url))
            .basic_auth("opencode", Some(&self.password));
        if let Some(data) = data {
            request = request.json(&data);
        }
        let response = request.send().map_err(|error| {
            if error.is_timeout() {
                "opencode_cli_timeout"
            } else {
                "opencode_cli_failed"
            }
        })?;
        if !response.status().is_success() {
            return Err(format!(
                "opencode_client_http_{}",
                response.status().as_u16()
            ));
        }
        let mut bytes = Vec::new();
        response
            .take(16 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "opencode_cli_failed")?;
        if bytes.len() > 16 * 1024 * 1024 {
            return Err("opencode_cli_output_too_large".into());
        }
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        let value: Value =
            serde_json::from_slice(&bytes).map_err(|_| "opencode_cli_invalid_response")?;
        Ok(unwrap_data(value))
    }
    fn start(exe: &Path, db: &Path) -> Result<Self, String> {
        let port = TcpListener::bind("127.0.0.1:0")
            .map_err(|_| "opencode_client_port_failed")?
            .local_addr()
            .map_err(|_| "opencode_client_port_failed")?
            .port();
        let dir = tempfile::tempdir().map_err(|_| "opencode_cli_failed")?;
        let mut random = [0u8; 32];
        getrandom::getrandom(&mut random).map_err(|_| "random_failed")?;
        let password: String = random.iter().map(|b| format!("{b:02x}")).collect();
        let mut command = Command::new(exe);
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            // Positional arguments keep paths out of shell source. The monitor owns
            // only this helper and stops it if the assistant is terminated abruptly.
            command = Command::new("/bin/sh");
            command.args(["-c", "parent=$1; shift; \"$@\" & child=$!; trap 'kill \"$child\" 2>/dev/null' EXIT TERM INT; while kill -0 \"$parent\" 2>/dev/null && kill -0 \"$child\" 2>/dev/null; do sleep 1; done; kill \"$child\" 2>/dev/null; wait \"$child\"", "opencode-helper", &std::process::id().to_string()]).arg(exe);
        }
        command
            .args([
                "serve",
                "--hostname",
                "127.0.0.1",
                "--port",
                &port.to_string(),
            ])
            .env("OPENCODE_DB", db)
            .env("OPENCODE_SERVER_PASSWORD", &password)
            .env("XDG_DATA_HOME", dir.path().join("data"))
            .env("XDG_CONFIG_HOME", dir.path().join("config"))
            .env("XDG_STATE_HOME", dir.path().join("state"))
            .env("XDG_CACHE_HOME", dir.path().join("cache"))
            .current_dir(dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let mut child = command.spawn().map_err(|_| "opencode_cli_failed")?;
        #[cfg(windows)]
        let job = match OwnedJob::attach(&child) {
            Ok(job) => job,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        };
        let mut server = Self {
            child,
            url: format!("http://127.0.0.1:{port}"),
            password,
            _dir: dir,
            #[cfg(windows)]
            _job: job,
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if server
                .child
                .try_wait()
                .map_err(|_| "opencode_cli_failed")?
                .is_some()
            {
                return Err("opencode_cli_failed".into());
            }
            if let Ok(info) = server.request("get", "/api/info", None, Duration::from_millis(500)) {
                #[cfg(target_os = "linux")]
                let owned = crate::process::family(&crate::process::list_processes(), &[server.child.id()])
                    .iter().any(|p| Some(u64::from(p.pid)) == info["pid"].as_u64());
                #[cfg(not(target_os = "linux"))]
                let owned = false;
                if info["pid"].as_u64() == Some(u64::from(server.child.id()))
                    || owned
                    || cfg!(target_os = "macos")
                        && info["version"]
                            .as_str()
                            .is_some_and(|v| v.starts_with("2."))
                {
                    return Ok(server);
                }
                return Err("opencode_client_service_mismatch".into());
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        Err("opencode_cli_timeout".into())
    }
}

// Kill-on-close also applies if the GUI crashes: Windows closes this handle.
#[cfg(windows)]
struct OwnedJob(isize);
#[cfg(windows)]
impl OwnedJob {
    fn close(&mut self) {
        #[link(name = "kernel32")]
        extern "system" {
            fn CloseHandle(handle: isize) -> i32;
        }
        if self.0 != 0 {
            unsafe {
                CloseHandle(self.0);
            }
            self.0 = 0;
        }
    }
    fn attach(child: &Child) -> Result<Self, String> {
        use std::os::windows::io::AsRawHandle;
        #[repr(C)]
        #[derive(Default)]
        struct Basic {
            process_time: i64,
            job_time: i64,
            flags: u32,
            min: usize,
            max: usize,
            count: u32,
            affinity: usize,
            priority: u32,
            scheduling: u32,
        }
        #[repr(C)]
        #[derive(Default)]
        struct Extended {
            basic: Basic,
            io: [u64; 6],
            process_memory: usize,
            job_memory: usize,
            peak_process: usize,
            peak_job: usize,
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn CreateJobObjectW(attributes: *const std::ffi::c_void, name: *const u16) -> isize;
            fn SetInformationJobObject(
                job: isize,
                class: i32,
                info: *const std::ffi::c_void,
                len: u32,
            ) -> i32;
            fn AssignProcessToJobObject(job: isize, process: *mut std::ffi::c_void) -> i32;
        }
        let job = Self(unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) });
        if job.0 == 0 {
            return Err("opencode_helper_lifetime_failed".into());
        }
        let mut limits = Extended::default();
        limits.basic.flags = 0x2000;
        let configured = unsafe {
            SetInformationJobObject(
                job.0,
                9,
                &limits as *const _ as *const _,
                std::mem::size_of::<Extended>() as u32,
            )
        };
        if configured == 0 || unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle()) } == 0
        {
            return Err("opencode_helper_lifetime_failed".into());
        }
        Ok(job)
    }
}
#[cfg(windows)]
impl Drop for OwnedJob {
    fn drop(&mut self) {
        self.close();
    }
}
fn unwrap_data(value: Value) -> Value {
    value.get("data").cloned().unwrap_or(value)
}
struct Target {
    exe: PathBuf,
    db: PathBuf,
    labels: Vec<String>,
    server: Option<NativeServer>,
    before: Option<Attempt>,
}
impl Target {
    fn api(&mut self, method: &str, path: &str, data: Option<Value>) -> Result<Value, String> {
        self.api_with_timeout(method, path, data, Duration::from_secs(45))
    }
    fn api_with_timeout(
        &mut self,
        method: &str,
        path: &str,
        data: Option<Value>,
        timeout: Duration,
    ) -> Result<Value, String> {
        #[cfg(test)]
        {
            let body = data.as_ref().map(Value::to_string);
            let mut args = vec!["api", method, path];
            if let Some(body) = body.as_deref() {
                args.extend(["--data", body]);
            }
            if let Some(result) = local::tests::run_fixture(&args) {
                let text = result?;
                return if text.trim().is_empty() {
                    Ok(Value::Null)
                } else {
                    serde_json::from_str(&text)
                        .map(unwrap_data)
                        .map_err(|_| "opencode_cli_invalid_response".into())
                };
            }
        }
        if self.server.is_none() {
            self.server = Some(NativeServer::start(&self.exe, &self.db)?);
        }
        self.server
            .as_ref()
            .ok_or("opencode_cli_failed")?
            .request(method, path, data, timeout)
    }
    fn active(&self) -> Result<Option<String>, String> {
        use rusqlite::OptionalExtension;
        let db = rusqlite::Connection::open_with_flags(
            &self.db,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .map_err(|_| "opencode_database_unavailable")?;
        db.query_row("SELECT id FROM credential WHERE integration_id='opencode' AND active=1 ORDER BY time_created DESC LIMIT 1",[],|r|r.get(0)).optional().map_err(|_|"opencode_database_unavailable".into())
    }
    fn credentials(&mut self) -> Result<Vec<local::LocalIdentity>, String> {
        let body = self.api("get", "/api/credential", None)?;
        Ok(body
            .as_array()
            .ok_or("opencode_cli_invalid_response")?
            .iter()
            .filter(|v| v["integrationID"] == "opencode")
            .filter_map(|v| local::identity(opencode::text(v, "id"), &v["value"]))
            .collect())
    }
    fn install_login(&mut self, login: &VerifiedLogin, before: &mut Attempt) -> Result<(), String> {
        let mut random = [0u8; 13];
        getrandom::getrandom(&mut random).map_err(|_| "random_failed")?;
        let id = format!(
            "cred_{}",
            random
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        let auth = &login.auth;
        // Choose the ID before writing so a lost response can be reconciled without
        // replaying the POST or deleting a credential created by another client.
        before.created = Some(id.clone());
        let result = self.api("post", "/api/credential", Some(json!({
            "id": id,
            "integrationID": "opencode",
            "activate": true,
            "label": opencode::default_note(&auth.email, &auth.workspace_name, &auth.workspace_id),
            "value": {
                "type": "oauth", "methodID": "device",
                "access": auth.access, "refresh": auth.refresh, "expires": auth.expires_at,
                "metadata": {
                    "server": opencode::SERVER, "accountID": login.account_id,
                    "orgID": auth.workspace_id, "orgName": auth.workspace_name, "email": auth.email
                }
            }
        })));
        if self.active()?.as_deref() == Some(&id)
            && self
                .credentials()?
                .iter()
                .any(|c| c.credential_id == id && c.workspace_id == auth.workspace_id)
        {
            return Ok(());
        }
        Err(result
            .err()
            .unwrap_or_else(|| "opencode_switch_not_confirmed".into()))
    }
    fn begin_device_oauth(&mut self, ready_timeout: Duration) -> Result<Value, String> {
        // On cold start, /api/credential works before the device method is registered.
        // Only poll the read-only integration endpoint. A POST may create an attempt.
        let deadline = Instant::now() + ready_timeout;
        let mut delay = Duration::from_millis(150);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("opencode_cli_timeout".into());
            }
            match self.api_with_timeout("get", "/api/integration/opencode", None, remaining) {
                Ok(integration) => {
                    let methods = integration["methods"]
                        .as_array()
                        .ok_or("opencode_cli_invalid_response")?;
                    if methods
                        .iter()
                        .any(|m| m["type"] == "oauth" && m["id"] == "device")
                    {
                        break;
                    }
                }
                // Some versions briefly return 404 before listing key and env methods.
                Err(error) if error == "opencode_client_http_404" => {}
                Err(error) => return Err(error),
            }
            std::thread::sleep(delay.min(deadline.saturating_duration_since(Instant::now())));
            delay = (delay * 2).min(Duration::from_secs(1));
        }
        self.api(
            "post",
            "/api/integration/opencode/connect/oauth",
            Some(json!({"methodID":"device"})),
        )
    }
    fn activate(&mut self, id: &str) -> Result<(), String> {
        if !opencode::valid_workspace(id) {
            return Err("opencode_cli_invalid_response".into());
        }
        self.api("post", &format!("/api/credential/{id}/activate"), None)?;
        if self.active()?.as_deref() != Some(id) {
            return Err("opencode_switch_not_confirmed".into());
        }
        Ok(())
    }
}
#[derive(Clone)]
struct Attempt {
    id: String,
    previous: Option<String>,
    known: Vec<String>,
    created: Option<String>,
    deadline: i64,
}
enum LoginSource {
    Native,
    Assistant(tauri::AppHandle),
}

struct VerifiedLogin {
    auth: opencode::Credential,
    account_id: String,
}

// The Console account ID comes from /api/user, not the workspace membership ID.
// Check both before sharing a saved session with the selected local installation.
async fn verified_login(
    app: &tauri::AppHandle,
    id: &str,
    workspace: &str,
) -> Result<VerifiedLogin, String> {
    let (mut auth, context) =
        opencode::account_get_with_credential(app, id, "/api/orgs/current").await?;
    if auth.workspace_id != workspace
        || context.pointer("/org/id").and_then(Value::as_str) != Some(workspace)
        || (!auth.user_id.is_empty() && opencode::text(&context, "userId") != auth.user_id)
    {
        return Err("opencode_workspace_mismatch".into());
    }
    let user = opencode::get(&auth, "/api/user").await?;
    let account_id = opencode::text(&user, "id");
    if !opencode::valid_workspace(account_id)
        || auth.expires_at <= chrono::Utc::now().timestamp_millis()
    {
        return Err("opencode_auth_required".into());
    }
    let current = accounts::account_snapshot(id)?;
    if current.kind != "opencode"
        || opencode::account_credential(&current).ok().as_ref() != Some(&auth)
    {
        return Err("account_changed".into());
    }
    auth.email = opencode::text(&user, "email").into();
    if let Some(name) = context.pointer("/org/name").and_then(Value::as_str) {
        auth.workspace_name = name.into();
    }
    Ok(VerifiedLogin {
        auth,
        account_id: account_id.into(),
    })
}

struct Job {
    account: String,
    workspace: String,
    source: LoginSource,
    targets: Vec<Target>,
    index: usize,
    clients: Vec<Value>,
    attempt: Option<Attempt>,
    desktop: Option<PathBuf>,
    was_running: bool,
    launch_finalized: bool,
    _operation: crate::operations::Operation<'static>,
}
fn jobs() -> &'static Mutex<HashMap<String, Job>> {
    static JOBS: OnceLock<Mutex<HashMap<String, Job>>> = OnceLock::new();
    JOBS.get_or_init(|| Mutex::new(HashMap::new()))
}
pub fn ensure_idle() -> Result<(), String> {
    if jobs().lock().map_err(|_| "state_lock_poisoned")?.is_empty() {
        Ok(())
    } else {
        Err("opencode_client_auth_pending".into())
    }
}

fn add_target(targets: &mut Vec<Target>, exe: PathBuf, db: PathBuf, label: &str) {
    if let Some(existing) = targets.iter_mut().find(|t| common::same_path(&t.db, &db)) {
        existing.labels.push(label.into());
    } else {
        targets.push(Target {
            exe,
            db,
            labels: vec![label.into()],
            server: None,
            before: None,
        });
    }
}
fn resolve_targets(selection: Option<common::SwitchTarget>) -> Result<(Vec<Target>, Option<PathBuf>), String> {
    let cfg = local::config();
    let mut targets = Vec::new();
    #[cfg(test)]
    if local::tests::run_fixture(&["--version"]).is_some() {
        common::selected_clients(selection,true,false)?;
        add_target(
            &mut targets,
            PathBuf::from("fixture-cli"),
            PathBuf::from(&cfg.db_path),
            "cli",
        );
        return Ok((targets, None));
    }
    let desktop = if selection==Some(common::SwitchTarget::Cli) {None} else {local::desktop_executable()?};
    let cli = if selection==Some(common::SwitchTarget::Desktop) {None} else {local::standalone_cli()?};
    common::selected_clients(selection,cli.is_some(),desktop.is_some())?;
    // Prefer the bundled engine when a shared database is encountered.
    if let Some(app) = &desktop {
        let cli = local::desktop_engine(app)?;
        let db = local::database_for(&cli, &cfg.desktop_db_path)?;
        add_target(&mut targets, cli, db, "desktop");
    }
    if let Some(cli) = cli {
        let db = local::database_for(&cli, &cfg.db_path)?;
        add_target(&mut targets, cli, db, "cli");
    }
    if targets.is_empty() {
        return Err("client_not_installed".into());
    }
    Ok((targets, desktop))
}
fn restore(target: &mut Target, attempt: &Attempt) -> Result<(), String> {
    if let Some(created) = &attempt.created {
        if target.active()?.as_ref() == Some(created) {
            if let Some(previous) = &attempt.previous {
                target.activate(previous)?;
            }
        }
        if target
            .credentials()?
            .iter()
            .any(|c| &c.credential_id == created)
        {
            target.api("delete", &format!("/api/credential/{created}"), None)?;
        }
        if target.active()? != attempt.previous {
            return Err("opencode_switch_restore_failed".into());
        }
        return Ok(());
    }
    if let Some(previous) = &attempt.previous {
        return target.activate(previous);
    }
    if let Some(active) = target.active()? {
        // With no previous login, remove only the newly-created native credential.
        if attempt.known.contains(&active) {
            return Err("opencode_switch_restore_failed".into());
        }
        target.api("delete", &format!("/api/credential/{active}"), None)?;
        if target.active()?.is_some() {
            return Err("opencode_switch_restore_failed".into());
        }
    }
    Ok(())
}
fn finish_target(job: &mut Job, result: Result<(), String>) {
    for label in &job.targets[job.index].labels {
        job.clients
            .push(common::client_result(label, result.clone()));
    }
    job.index += 1;
    job.attempt = None;
}
fn completed(job: &mut Job, key: &str) -> Value {
    // A cancellation may leave later independent targets untouched.
    for target in &job.targets {
        for label in &target.labels {
            if !job.clients.iter().any(|v| v["target"] == label.as_str()) {
                job.clients.push(common::client_result(
                    label,
                    Err("client_switch_cancelled".into()),
                ));
            }
        }
    }
    if !job.launch_finalized {
        job.launch_finalized = true;
        if let Some(app) = &job.desktop {
            let should_launch = job.was_running
                || job
                    .clients
                    .iter()
                    .any(|v| v["target"] == "desktop" && v["status"] == "success");
            if should_launch && !local::launch_desktop(app) {
                if let Some(index) = job
                    .targets
                    .iter()
                    .position(|t| t.labels.iter().any(|v| v == "desktop"))
                {
                    let target = &mut job.targets[index];
                    if let Some(before) = target.before.clone() {
                        if restore(target, &before).is_err() {
                            job.index = index;
                            job.attempt = Some(before);
                            return json!({"state":"pending","id":key,"error":"opencode_switch_restore_failed",
                            "instructionsKey":"clients.cancelAfterStartFailure","clients":job.clients});
                        }
                        for label in &target.labels {
                            if let Some(client) = job
                                .clients
                                .iter_mut()
                                .find(|v| v["target"] == label.as_str())
                            {
                                *client = common::client_result(
                                    label,
                                    Err("client_launch_failed_rolled_back".into()),
                                );
                            }
                        }
                        if job.was_running {
                            let _ = local::launch_desktop(app);
                        }
                    } else if let Some(client) =
                        job.clients.iter_mut().find(|v| v["target"] == "desktop")
                    {
                        *client =
                            common::client_result("desktop", Err("client_launch_failed".into()));
                    }
                }
            }
        }
    }
    crate::audit::log(
        "client_switch_result",
        "OpenCode 本机客户端切换结果".into(),
        Some(json!({"id":job.account,"kind":"opencode","clients":job.clients})),
    );
    common::switch_result(std::mem::take(&mut job.clients), None)
}
fn validate_account(job: &Job) -> Result<(), String> {
    let account = accounts::account_snapshot(&job.account)?;
    if account.kind != "opencode" || account.token != job.workspace {
        return Err("account_changed".into());
    }
    Ok(())
}
fn advance(job: &mut Job, key: &str) -> Result<Value, String> {
    while job.index < job.targets.len() {
        validate_account(job)?;
        let target = &mut job.targets[job.index];
        let credentials = match target.credentials() {
            Ok(v) => v,
            Err(e) => {
                finish_target(job, Err(e));
                continue;
            }
        };
        let previous = match target.active() {
            Ok(v) => v,
            Err(error) => {
                finish_target(job, Err(error));
                continue;
            }
        };
        let known: Vec<String> = credentials
            .iter()
            .map(|c| c.credential_id.clone())
            .collect();
        let mut before = Attempt {
            id: String::new(),
            previous: previous.clone(),
            known: known.clone(),
            created: None,
            deadline: chrono::Utc::now().timestamp_millis() + 15 * 60_000,
        };
        target.before = Some(before.clone());
        if let Some(login) = credentials
            .iter()
            .rev()
            .filter(|c| c.workspace_id == job.workspace)
            .max_by_key(|c| previous.as_ref() == Some(&c.credential_id))
        {
            let result = target.activate(&login.credential_id);
            if result.is_err() {
                job.attempt = Some(before.clone());
                restore(target, &before)?;
            }
            finish_target(job, result);
            continue;
        }
        if let LoginSource::Assistant(app) = &job.source {
            // advance runs in spawn_blocking. Reuse the normal serialized refresh path
            // only for a missing login; local activation must also work offline.
            let login = tokio::runtime::Handle::current().block_on(verified_login(
                app,
                &job.account,
                &job.workspace,
            ));
            let result = login.and_then(|login| target.install_login(&login, &mut before));
            if before.created.is_some() {
                target.before = Some(before.clone());
                if result.is_err() {
                    job.attempt = Some(before.clone());
                    restore(target, &before)?;
                }
            }
            finish_target(job, result);
            continue;
        }
        let response = match target.begin_device_oauth(Duration::from_secs(30)) {
            Ok(v) => v,
            Err(error) => {
                finish_target(job, Err(error));
                continue;
            }
        };
        let id = opencode::text(&response, "attemptID").to_string();
        if !opencode::valid_workspace(&id) {
            return Err("opencode_cli_invalid_response".into());
        }
        job.attempt = Some(Attempt {
            id,
            previous,
            known,
            created: None,
            deadline: response
                .pointer("/time/expires")
                .and_then(Value::as_i64)
                .unwrap_or_else(|| chrono::Utc::now().timestamp_millis() + 15 * 60_000),
        });
        let url = opencode::authorization_url(opencode::text(&response, "url"))?;
        let opened = opencode::open_browser(&url);
        return Ok(
            json!({"state":"pending","id":key,"url":url,"instructions":response["instructions"],"opened":opened,"clients":job.clients}),
        );
    }
    Ok(completed(job, key))
}
pub async fn start(
    app: tauri::AppHandle,
    id: String,
    close_desktop: bool,
    selection: Option<common::SwitchTarget>,
) -> Result<Value, String> {
    ensure_idle()?;
    let result = tauri::async_runtime::spawn_blocking(move||{
        let account=accounts::account_snapshot(&id)?;
        if account.kind!="opencode"{return Err("not_opencode_account".into());}
        let (targets,desktop)=resolve_targets(selection)?;
        let running=desktop.as_ref().is_some_and(|p|local::desktop_running(p));
        if running&&!close_desktop{return Err("client_close_required".into());}
        let operation = crate::operations::begin()?;
        if let Some(app)=&desktop {if running&&!local::close_desktop(app){return Err("client_close_failed".into());}}
        let source = if account.opencode_auth.is_some() {
            LoginSource::Assistant(app)
        } else {
            LoginSource::Native
        };
        let mut job = Job {
            account: id,
            workspace: account.token,
            source,
            targets,
            index: 0,
            clients: Vec::new(),
            attempt: None,
            desktop,
            was_running: running,
            launch_finalized: false,
            _operation: operation,
        };
        let key=accounts::new_id();
        let mut result=advance(&mut job,&key);
        if result.is_err() && job.attempt.is_some() {
            let attempt=job.attempt.as_ref().ok_or("opencode_oauth_expired")?;
            let target=&mut job.targets[job.index];
            let restored=cancel_attempt(target,attempt).and_then(|_|restore(target,attempt));
            if restored.is_ok(){job.attempt=None;}
            else {result=Ok(json!({"state":"pending","id":key,"error":"opencode_switch_restore_failed","instructionsKey":"clients.cancelAfterAuthFailure"}));}
        }
        if result.is_err() && job.attempt.is_none() {
            let error=result.as_ref().err().cloned().unwrap_or_default();
            for target in job.targets.iter().skip(job.index) {for label in &target.labels {
                job.clients.push(common::client_result(label,Err(error.clone())));
            }}
            result=Ok(completed(&mut job,&key));
        }
        if job.attempt.is_some(){jobs().lock().map_err(|_|"state_lock_poisoned")?.insert(key,job);}
        result
    }).await.map_err(|_|"opencode_cli_failed")??;
    if let Some(id) = result["id"]
        .as_str()
        .filter(|_| result["state"] == "pending")
    {
        let id = id.to_string();
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(5)).await;
                let expired = jobs().lock().ok().and_then(|all| {
                    all.get(&id).map(|job| {
                        job.attempt
                            .as_ref()
                            .is_some_and(|a| chrono::Utc::now().timestamp_millis() >= a.deadline)
                            || accounts::account_snapshot(&job.account).is_err()
                    })
                });
                match expired {
                    None => break,
                    Some(true) => {
                        let _ = local::opencode_client_oauth_poll(id.clone(), true).await;
                    }
                    Some(false) => {}
                }
            }
        });
    }
    Ok(result)
}
pub async fn poll(id: String, cancel: bool) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let Some(mut job) = jobs()
            .lock()
            .map_err(|_| "state_lock_poisoned")?
            .remove(&id)
        else {
            return if cancel {
                Ok(json!({"state":"cancelled"}))
            } else {
                Err("opencode_oauth_expired".into())
            };
        };
        let result = (|| {
            let attempt = job.attempt.as_ref().ok_or("opencode_oauth_expired")?;
            let expired = chrono::Utc::now().timestamp_millis() >= attempt.deadline;
            let changed = validate_account(&job).is_err();
            let target = &mut job.targets[job.index];
            if attempt.id.is_empty() {
                // No OAuth remains: only a failed native activation/launch rollback.
                restore(target, attempt)?;
                for label in &target.labels {
                    if let Some(client) = job
                        .clients
                        .iter_mut()
                        .find(|v| v["target"] == label.as_str())
                    {
                        *client =
                            common::client_result(label, Err("client_switch_cancelled".into()));
                    } else {
                        job.clients.push(common::client_result(
                            label,
                            Err("client_switch_cancelled".into()),
                        ));
                    }
                }
                job.attempt = None;
                if job.was_running {
                    if let Some(app) = &job.desktop {
                        let _ = local::launch_desktop(app);
                    }
                }
                let mut result = completed(&mut job, &id);
                if result["state"] == "complete" {
                    result["state"] = json!("cancelled");
                }
                return Ok(result);
            }
            let response = target.api(
                if cancel || expired || changed {
                    "delete"
                } else {
                    "get"
                },
                &format!("/api/integration/opencode/connect/oauth/{}", attempt.id),
                None,
            )?;
            if !cancel && !expired && !changed && response["status"] == "pending" {
                return Ok(json!({"state":"pending","id":id}));
            }
            let switched = if !cancel && !expired && !changed && response["status"] == "complete" {
                target.credentials().and_then(|all| {
                    let login = all
                        .iter()
                        .find(|c| c.workspace_id == job.workspace)
                        .ok_or("opencode_workspace_mismatch")?;
                    target.activate(&login.credential_id)
                })
            } else {
                Err(if changed {
                    "account_changed"
                } else if expired {
                    "opencode_oauth_expired"
                } else {
                    "opencode_client_auth_failed"
                }
                .into())
            };
            if switched.is_err() {
                restore(target, attempt)?;
            }
            finish_target(&mut job, switched);
            if cancel || expired || changed {
                let mut result = completed(&mut job, &id);
                if result["state"] == "complete" {
                    result["state"] = json!("cancelled");
                }
                return Ok(result);
            }
            advance(&mut job, &id)
        })();
        let result = if result.is_err() && job.attempt.is_none() {
            Ok(completed(&mut job, &id))
        } else {
            result
        };
        if job.attempt.is_some() {
            jobs()
                .lock()
                .map_err(|_| "state_lock_poisoned")?
                .insert(id, job);
        }
        result
    })
    .await
    .map_err(|_| "opencode_cli_failed")?
}

fn cancel_attempt(target: &mut Target, attempt: &Attempt) -> Result<(), String> {
    if !attempt.id.is_empty() {
        target.api(
            "delete",
            &format!("/api/integration/opencode/connect/oauth/{}", attempt.id),
            None,
        )?;
    }
    Ok(())
}

/// Normal application exit: cancel outstanding native authorization, restore the
/// previous activation where available, then drop every owned helper process.
pub fn shutdown() {
    let Ok(mut all) = jobs().lock() else { return };
    for (_, mut job) in all.drain() {
        if let Some(attempt) = job.attempt.take() {
            if let Some(server) = job.targets[job.index].server.as_ref() {
                let timeout = Duration::from_secs(1);
                if !attempt.id.is_empty() {
                    let _ = server.request(
                        "delete",
                        &format!("/api/integration/opencode/connect/oauth/{}", attempt.id),
                        None,
                        timeout,
                    );
                }
                if let Some(previous) = &attempt.previous {
                    let _ = server.request(
                        "post",
                        &format!("/api/credential/{previous}/activate"),
                        None,
                        timeout,
                    );
                }
                if let Ok(active) = job.targets[job.index].active() {
                    let remove = match (attempt.created, attempt.previous) {
                        (Some(id), previous) if previous.is_none() || active == previous => {
                            Some(id)
                        }
                        (None, None) => active.filter(|id| !attempt.known.contains(id)),
                        _ => None,
                    };
                    if let Some(id) = remove {
                        let _ = server.request(
                            "delete",
                            &format!("/api/credential/{id}"),
                            None,
                            timeout,
                        );
                    }
                }
            }
        }
        if job.was_running {
            if let Some(app) = &job.desktop {
                let _ = local::launch_desktop(app);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn shared_database_has_one_activation_target() {
        let mut targets = Vec::new();
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join("opencode.db");
        fs::write(&db, []).unwrap();
        add_target(&mut targets, "desktop-cli".into(), db.clone(), "desktop");
        add_target(&mut targets, "cli".into(), db, "cli");
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].labels, vec!["desktop", "cli"]);
    }
    #[test]
    fn native_api_envelopes_are_normalized() {
        assert_eq!(
            unwrap_data(json!({"data":[{"id":"cred"}]})),
            json!([{"id":"cred"}])
        );
        assert_eq!(
            unwrap_data(json!({"location":{},"data":{"status":"complete"}}))["status"],
            "complete"
        );
    }
    #[tokio::test]
    async fn device_oauth_stops_on_timeout_and_never_replays_a_failed_post() {
        let _fixture = local::tests::native_fixture_lock().lock().await;
        let mut targets = Vec::new();
        add_target(&mut targets, "fixture".into(), "fixture.db".into(), "cli");
        let target = &mut targets[0];
        local::tests::set_runner(Some(std::sync::Arc::new(|args| {
            assert_eq!(args, ["api", "get", "/api/integration/opencode"]);
            let unrelated = json!({"id":"opencode","methods":[
                {"type":"command","id":"device"}, {"type":"oauth","id":"other"}
            ]});
            Ok(unrelated.to_string())
        })));
        let result = target.begin_device_oauth(Duration::from_millis(20));
        assert_eq!(result.unwrap_err(), "opencode_cli_timeout");

        let ready = json!({"id":"opencode","methods":[{"type":"oauth","id":"device"}]});
        let steps = [
            ("get", Err("opencode_client_http_401".into())),
            ("get", Ok(ready.to_string())),
            ("post", Err("opencode_client_http_500".into())),
        ];
        let steps = Mutex::new(steps.into_iter());
        local::tests::set_runner(Some(std::sync::Arc::new(move |args| {
            let (method, result) = steps.lock().unwrap().next().expect("unexpected retry");
            assert_eq!(args[1], method);
            result
        })));
        for error in ["opencode_client_http_401", "opencode_client_http_500"] {
            let result = target.begin_device_oauth(Duration::from_secs(1));
            assert_eq!(result.unwrap_err(), error);
        }
        local::tests::set_runner(None);
    }
    #[tokio::test]
    async fn failed_desktop_launch_restores_only_the_affected_database() {
        let _fixture = local::tests::native_fixture_lock().lock().await;
        for (shared, created) in [(true, false), (false, false), (true, true), (false, true)] {
            let root = tempfile::tempdir().unwrap();
            let db_path = root.path().join("desktop.db");
            let db = rusqlite::Connection::open(&db_path).unwrap();
            db.execute_batch("CREATE TABLE credential(id TEXT,integration_id TEXT,active INTEGER,time_created INTEGER); INSERT INTO credential VALUES('previous','opencode',0,1),('target','opencode',1,2);").unwrap();
            let file = db_path.clone();
            local::tests::set_runner(Some(std::sync::Arc::new(move |args| {
                let db = rusqlite::Connection::open(&file).unwrap();
                match (args[1], args[2]) {
                    ("post", "/api/credential/previous/activate") => {
                        db.execute("UPDATE credential SET active=(id='previous')", [])
                            .unwrap();
                    }
                    ("get", "/api/credential") if created => {
                        return Ok(json!([{"id":"target","integrationID":"opencode",
                            "value":{"type":"oauth","metadata":{"server":opencode::SERVER,
                            "orgID":"wrk_target"}}}])
                        .to_string());
                    }
                    ("delete", "/api/credential/target") if created => {
                        assert_eq!(
                            db.execute("DELETE FROM credential WHERE id='target' AND active=0", [])
                                .unwrap(),
                            1
                        );
                    }
                    _ => panic!("unexpected rollback request"),
                }
                Ok("null".into())
            })));
            local::tests::set_launch_fixture(Some(false));
            let mut targets = Vec::new();
            add_target(&mut targets, "fixture".into(), db_path.clone(), "desktop");
            add_target(
                &mut targets,
                "fixture".into(),
                if shared {
                    db_path
                } else {
                    root.path().join("cli.db")
                },
                "cli",
            );
            targets[0].before = Some(Attempt {
                id: String::new(),
                previous: Some("previous".into()),
                known: if created {
                    vec!["previous".into()]
                } else {
                    vec!["previous".into(), "target".into()]
                },
                created: created.then(|| "target".into()),
                deadline: 0,
            });
            let mut job = Job {
                account: "fixture".into(),
                workspace: "wrk_target".into(),
                source: LoginSource::Native,
                index: targets.len(),
                targets,
                clients: vec![
                    common::client_result("cli", Ok(())),
                    common::client_result("desktop", Ok(())),
                ],
                attempt: None,
                desktop: Some(root.path().join("Desktop.exe")),
                was_running: false,
                launch_finalized: false,
                _operation: crate::operations::begin().unwrap(),
            };
            let result = completed(&mut job, "operation");
            assert_eq!(result["switched"], false);
            assert_eq!(
                db.query_row("SELECT COUNT(*) FROM credential", [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                if created { 1 } else { 2 }
            );
            assert_eq!(
                result["clients"][0]["status"],
                if shared { "failed" } else { "success" }
            );
            assert_eq!(
                result["clients"][1]["error"],
                "client_launch_failed_rolled_back"
            );
            assert_eq!(
                db.query_row("SELECT id FROM credential WHERE active=1", [], |r| r
                    .get::<_, String>(0))
                    .unwrap(),
                "previous"
            );
            local::tests::set_runner(None);
            local::tests::set_launch_fixture(None);
        }
    }
}
