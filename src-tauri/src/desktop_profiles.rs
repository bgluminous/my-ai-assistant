//! Linux Electron profiles stay in place. The vendor client handles login and
//! keeps its own settings and sessions. Only the selected profile ID is switched.
use crate::{accounts, claude_local, cursor_local, local_client, paths};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    io::ErrorKind,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Duration,
};

const STATE_ERROR: &str = "client_profile_state_failed";
const TIMEOUT_MS: i64 = 15 * 60_000;

#[derive(Clone, Copy, PartialEq)]
pub enum Client {
    Claude,
    Cursor,
}

#[derive(Default, Serialize, Deserialize)]
struct Selection {
    selected: Option<String>,
    #[serde(default)]
    bound: BTreeSet<String>,
    pending: Option<Pending>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Pending {
    id: String,
    account: String,
    was_running: bool,
    previous_dir: Option<PathBuf>,
    deadline: i64,
}

struct Interactive {
    id: String,
    _operation: crate::operations::Operation<'static>,
    _cancel_timeout: tokio::sync::oneshot::Sender<()>,
}
fn interactive() -> &'static Mutex<HashMap<&'static str, Interactive>> {
    static SESSIONS: OnceLock<Mutex<HashMap<&'static str, Interactive>>> = OnceLock::new();
    SESSIONS.get_or_init(Default::default)
}

impl Client {
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Cursor => "cursor",
        }
    }
    fn root(self) -> Result<PathBuf, String> {
        Ok(paths::app_dir()
            .ok_or("home_dir_unavailable")?
            .join("desktop-profiles")
            .join(self.name()))
    }
    fn profile(self, account: &str) -> Result<PathBuf, String> {
        Ok(self
            .root()?
            .join(format!("{:x}", Sha256::digest(account.as_bytes()))))
    }
    fn state(self) -> Result<Selection, String> {
        match fs::read(self.root()?.join("selection.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| STATE_ERROR.into()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Selection::default()),
            Err(_) => Err(STATE_ERROR.into()),
        }
    }
    fn save(self, state: &Selection) -> Result<(), String> {
        let root = self.root()?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)
            .map_err(|_| STATE_ERROR)?;
        let bytes = serde_json::to_vec(state).map_err(|_| STATE_ERROR)?;
        crate::codex_auth_store::atomic_write(&root.join("selection.json"), &bytes)
            .map_err(|_| STATE_ERROR.into())
    }
    fn executable(self) -> Result<PathBuf, String> {
        match self {
            Self::Claude => claude_local::resolve_exe_path(),
            Self::Cursor => cursor_local::resolve_exe_path(),
        }
    }
    fn names(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &["Claude", "claude", "claude-desktop"],
            Self::Cursor => &["Cursor", "cursor"],
        }
    }
    fn close(self) -> bool {
        match self {
            Self::Claude => claude_local::close_desktop(),
            Self::Cursor => cursor_local::close_cursor(),
        }
    }
    fn launch(self, exe: &Path, account: Option<&str>) -> bool {
        let directory = match account {
            Some(id) => {
                let Ok(dir) = self.profile(id) else {
                    return false;
                };
                if fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&dir)
                    .is_err()
                {
                    return false;
                }
                Some(dir)
            }
            None if self == Self::Claude => {
                let custom = claude_local::desktop_data_path();
                (!custom.is_empty()).then(|| PathBuf::from(custom))
            }
            None => None,
        };
        self.launch_directory(exe, directory.as_deref())
    }
    fn launch_directory(self, exe: &Path, directory: Option<&Path>) -> bool {
        local_client::linux::launch(exe, directory)
            && local_client::wait_exit(
                || {
                    let Ok(Some(open)) = local_client::linux::current_profile(exe, self.names())
                    else {
                        return true;
                    };
                    directory.is_some() && open.as_deref() != directory
                },
                Duration::from_secs(15),
            )
    }
    pub fn launch_selected(self, exe: &Path) -> bool {
        self.state()
            .is_ok_and(|s| s.pending.is_none() && self.launch(exe, s.selected.as_deref()))
    }
    fn identity(self, id: &str) -> Result<String, String> {
        let account = accounts::account_snapshot(id)?;
        if account.kind != self.name() {
            return Err("account_kind_mismatch".into());
        }
        if self == Self::Cursor && !account.status.as_ref().is_some_and(|s| s["alive"] == true) {
            return Err("account_not_verified".into());
        }
        let key = if self == Self::Claude {
            "accountUuid"
        } else {
            "email"
        };
        account
            .status
            .as_ref()
            .and_then(|s| s[key].as_str())
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| "account_not_verified".into())
    }
    fn matches(self, id: &str) -> Result<bool, String> {
        self.matches_identity(&self.profile(id)?, &self.identity(id)?)
    }
    fn matches_identity(self, dir: &Path, expected: &str) -> Result<bool, String> {
        match self {
            Self::Claude => {
                #[derive(Deserialize)]
                struct Identity {
                    #[serde(rename = "lastKnownAccountUuid")]
                    uuid: Option<String>,
                }
                let file = match fs::File::open(dir.join("config.json")) {
                    Ok(file) => file,
                    Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
                    Err(_) => return Err(STATE_ERROR.into()),
                };
                let identity: Identity = serde_json::from_reader(file).map_err(|_| STATE_ERROR)?;
                Ok(identity.uuid.as_deref() == Some(expected))
            }
            Self::Cursor => {
                use rusqlite::{Connection, OpenFlags, OptionalExtension};
                let db = dir.join("User/globalStorage/state.vscdb");
                if !db.is_file() {
                    return Ok(false);
                }
                let db = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .map_err(|_| STATE_ERROR)?;
                let email: Option<String> = db
                    .query_row(
                        "SELECT value FROM ItemTable WHERE key = 'cursorAuth/cachedEmail'",
                        [],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(|_| STATE_ERROR)?;
                Ok(email.is_some_and(|email| email.eq_ignore_ascii_case(expected)))
            }
        }
    }
    pub fn status(self, id: Option<&str>) -> Result<Value, String> {
        let state = self.state()?;
        if let Some(p) = state.pending {
            let live = interactive()
                .lock()
                .map_err(|_| STATE_ERROR)?
                .get(self.name())
                .is_some_and(|session| session.id == p.id);
            return Ok(
                json!({"state":"pending","operationId":p.id,"accountId":p.account,"recoveryRequired":!live}),
            );
        }
        let bound = match id {
            Some(id) if state.bound.contains(id) => self.matches(id)?,
            _ => false,
        };
        Ok(json!({"state":if bound {"bound"} else {"unbound"}}))
    }
    pub fn ensure_idle(self) -> Result<(), String> {
        if self.state()?.pending.is_some() {
            Err("client_operation_busy".into())
        } else {
            Ok(())
        }
    }
    fn restore(self, state: &mut Selection, was_running: bool) -> Result<(), String> {
        // A failed restoration leaves the durable record available for an immediate retry.
        interactive()
            .lock()
            .map_err(|_| STATE_ERROR)?
            .remove(self.name());
        let pending = state.pending.as_ref().ok_or(STATE_ERROR)?;
        let previous = pending.previous_dir.as_deref();
        let exe = self.executable()?;
        let open = local_client::linux::current_profile(&exe, self.names())?;
        let original_open =
            was_running && open.as_ref().is_some_and(|dir| dir.as_deref() == previous);
        if !original_open {
            if let Some(dir) = open {
                if dir.as_deref() != Some(self.profile(&pending.account)?.as_path())
                    || !self.close()
                {
                    return Err("client_profile_restore_failed".into());
                }
            }
            if was_running && !self.launch_directory(&exe, previous) {
                return Err("client_profile_restore_failed".into());
            }
        }
        state.pending = None;
        self.save(state)?;
        Ok(())
    }
    /// Save the recovery record before closing a window. A crashed operation
    /// can be resumed from the next user-initiated switch or binding dialog.
    pub fn begin(self, account: String, allow_close: bool) -> Result<Value, String> {
        let mut state = self.state()?;
        if state.pending.is_some() {
            return Err("client_operation_busy".into());
        }
        self.identity(&account)?;
        let exe = self.executable()?;
        let previous = local_client::linux::current_profile(&exe, self.names())?;
        let running = previous.is_some();
        if running && !allow_close {
            return Err("client_close_required".into());
        }
        let pending = Pending {
            id: crate::codex_store::random_id()?,
            account: account.clone(),
            was_running: running,
            previous_dir: previous.flatten(),
            deadline: chrono::Utc::now().timestamp_millis() + TIMEOUT_MS,
        };
        state.pending = Some(pending.clone());
        self.save(&state)?;
        if running && !self.close() {
            state.pending = None;
            self.save(&state)?;
            return Err("client_close_failed".into());
        }
        if !self.launch(&exe, Some(&account)) {
            self.restore(&mut state, pending.was_running)?;
            return Err("client_launch_failed_rolled_back".into());
        }
        Ok(
            json!({"state":"pending","id":pending.id,"instructionsKey":if self == Self::Claude {
            "clients.finishClaudeBinding"
        } else { "clients.finishCursorBinding" }}),
        )
    }
    pub fn finish(self, operation: &str, select: bool) -> Result<Value, String> {
        let mut state = self.state()?;
        let p = state
            .pending
            .clone()
            .filter(|p| p.id == operation)
            .ok_or("claude_desktop_operation_stale")?;
        let verified = if chrono::Utc::now().timestamp_millis() >= p.deadline {
            Err("claude_desktop_binding_expired".into())
        } else {
            self.matches(&p.account).and_then(|ok| {
                if ok {
                    Ok(())
                } else {
                    Err("client_profile_login_mismatch".into())
                }
            })
        };
        if verified.is_err() || !select {
            if verified.is_ok() {
                state.bound.insert(p.account.clone());
            }
            self.restore(&mut state, p.was_running)?;
            verified?;
        } else {
            let directory = self.profile(&p.account)?;
            let exe = self.executable()?;
            if local_client::linux::current_profile(&exe, self.names())?
                .flatten()
                .as_deref()
                != Some(directory.as_path())
            {
                self.restore(&mut state, p.was_running)?;
                return Err("client_launch_failed_rolled_back".into());
            }
            state.bound.insert(p.account.clone());
            state.selected = Some(p.account);
            state.pending = None;
            if let Err(e) = self.save(&state) {
                self.restore(&mut self.state()?, p.was_running)?;
                return Err(e);
            }
            interactive()
                .lock()
                .map_err(|_| STATE_ERROR)?
                .remove(self.name());
        }
        Ok(json!({"state":"complete","switched":select}))
    }
    pub fn cancel(self, id: &str) -> Result<Value, String> {
        let mut state = self.state()?;
        if let Some(p) = state.pending.clone() {
            if p.id != id {
                return Err("claude_desktop_operation_stale".into());
            }
            self.restore(&mut state, p.was_running)?;
        }
        Ok(json!({"state":"cancelled"}))
    }
    pub fn expire_later(
        self,
        operation: String,
        guard: crate::operations::Operation<'static>,
    ) -> Result<(), String> {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        interactive().lock().map_err(|_| STATE_ERROR)?.insert(
            self.name(),
            Interactive {
                id: operation.clone(),
                _operation: guard,
                _cancel_timeout: sender,
            },
        );
        tauri::async_runtime::spawn(async move {
            if tokio::time::timeout(Duration::from_millis(TIMEOUT_MS as u64), receiver)
                .await
                .is_ok()
            {
                return;
            }
            loop {
                if let Ok(_lease) = crate::linked_clients::lease(self.name()) {
                    let id = operation.clone();
                    let _ = tauri::async_runtime::spawn_blocking(move || self.cancel(&id)).await;
                    if let Ok(mut active) = interactive().lock() {
                        if active.get(self.name()).is_some_and(|s| s.id == operation) {
                            active.remove(self.name());
                        }
                    }
                    return;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_binding_checks_the_identity_in_the_selected_profile() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!Client::Claude
            .matches_identity(dir.path(), "account-a")
            .unwrap());
        fs::write(
            dir.path().join("config.json"),
            br#"{"lastKnownAccountUuid":"account-a"}"#,
        )
        .unwrap();
        assert!(Client::Claude
            .matches_identity(dir.path(), "account-a")
            .unwrap());
        assert!(!Client::Claude
            .matches_identity(dir.path(), "account-b")
            .unwrap());

        let storage = dir.path().join("User/globalStorage");
        fs::create_dir_all(&storage).unwrap();
        rusqlite::Connection::open(storage.join("state.vscdb"))
            .unwrap()
            .execute_batch(
                "CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value TEXT);
             INSERT INTO ItemTable VALUES ('cursorAuth/cachedEmail', 'one@example.invalid');",
            )
            .unwrap();
        assert!(Client::Cursor
            .matches_identity(dir.path(), "ONE@example.invalid")
            .unwrap());
        assert!(!Client::Cursor
            .matches_identity(dir.path(), "two@example.invalid")
            .unwrap());
    }
}
