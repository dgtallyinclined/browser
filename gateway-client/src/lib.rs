//! gateway-client: how Kushilov's apps ask Gateway for keys, tokens and logins.
//!
//! One private pipe on this laptop (`\\.\pipe\gateway-<windows user>`), one line of JSON per
//! message. Gateway checks which program is calling; the app only says its name.
//!
//! Rules every app gets for free:
//! - never waits long: 300 ms to connect, 2 s per call (20 s for a token, 5 min for a sign-in
//!   that waits on you), never on the window's thread;
//! - if Gateway is not running it is started once in the tray (path from HKCU\Software\Gateway);
//! - every failure carries a plain sentence (`GwError::banner`) to show the person;
//! - events (locked, unlocked, approved, changed, closing) are pushed by Gateway, never polled.
//!
//! The same copy lives in each app's repo (vendored) because the repos are private;
//! the master copy is `client/` in the Gateway repo. Keep them identical.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, oneshot, Mutex};

pub const PROTOCOL: u32 = 1;
const CALL_WAIT: Duration = Duration::from_secs(2);

/// Why a call did not return a value. `banner()` is the sentence to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Code { NotInstalled, NotRunning, Locked, NeedsApproval, Denied, NotFound, Expired, Other }
#[derive(Clone, Debug)]
pub struct GwError { pub code: Code, pub message: String }
impl GwError {
    fn new(code: Code, message: impl Into<String>) -> Self { GwError { code, message: message.into() } }
    /// Gateway is missing or closed: an app may use its own old copy during the 7-day move.
    pub fn gateway_absent(&self) -> bool { matches!(self.code, Code::NotInstalled | Code::NotRunning) }
    pub fn banner(&self) -> String { self.message.clone() }
}
impl std::fmt::Display for GwError { fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { f.write_str(&self.message) } }

/// A key, token or login as Gateway hands it out.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Secret { #[serde(default)] pub username: String, #[serde(default)] pub secret: String, #[serde(default)] pub website: String }

/// Something an app saves into Gateway. `key` is a fixed id such as "fireflies.key"; `name` is what you see.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PutItem {
    pub key: String,
    pub name: String,
    /// "keys" (App keys and tokens) or "logins" (Passwords and logins).
    pub group: String,
    #[serde(default)] pub username: String,
    pub secret: String,
    #[serde(default)] pub website: String,
    #[serde(default)] pub notes: String,
    /// Add it if new, but never change a saved one (a plain sign-in form: a typo must not
    /// overwrite the right password). Gateway 0.9 and later.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")] pub only_new: bool,
}

/// What Gateway did with one handed-over item: "added", "same", "kept" (Gateway already had a
/// different value and kept its own) or "refused".
#[derive(Clone, Debug, Deserialize)]
pub struct Moved { pub key: String, pub result: String }

/// Pushed by Gateway.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event { Locked, Unlocked, Approved, Changed(String), Closing, Disconnected,
    /// A mailbox or calendar was signed in inside Gateway: (provider, email, scope).
    AccountAdded(String, String, String) }

/// A signed-in account Gateway holds, with the permissions (scope) it was signed in for.
#[derive(Clone, Debug, Deserialize)]
pub struct Account { pub email: String, #[serde(default)] pub scope: String }

/// An app's own old sign-in, moved once into Gateway. Gateway tests it with one refresh first.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct OldSignIn { pub provider: String, pub email: String, pub scope: String, pub refresh: String }

/// What Gateway did with one old sign-in: "added", "same", "failed" or "refused".
#[derive(Clone, Debug, Deserialize)]
pub struct MovedSignIn { pub provider: String, pub email: String, pub scope: String, pub result: String, #[serde(default)] pub message: String }

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>;

struct Conn { tx: tokio::sync::mpsc::UnboundedSender<String>, alive: Arc<std::sync::atomic::AtomicBool> }

/// One per app. Cheap to clone.
#[derive(Clone)]
pub struct Gateway { inner: Arc<Inner> }
struct Inner {
    app: String,
    conn: Mutex<Option<Conn>>,
    pending: Pending,
    next: AtomicU64,
    events: broadcast::Sender<Event>,
    last_launch: AtomicU64,
}

impl Gateway {
    /// `app` must match the name in Gateway's Apps list (e.g. "Exchange").
    pub fn new(app: &str) -> Self {
        let (events, _) = broadcast::channel(32);
        Gateway { inner: Arc::new(Inner { app: app.into(), conn: Mutex::new(None), pending: Default::default(), next: AtomicU64::new(1), events, last_launch: AtomicU64::new(0) }) }
    }
    pub fn app(&self) -> &str { &self.inner.app }
    /// Events pushed by Gateway. Opening the connection (any call, or `connect`) starts them.
    pub fn events(&self) -> broadcast::Receiver<Event> { self.inner.events.subscribe() }

    /// Open the line now (also starts Gateway if needed) so events arrive. Safe to call often.
    pub async fn connect(&self) -> Result<(), GwError> { self.ensure().await.map(|_| ()) }

    /// A key, token or login the app is allowed to read.
    pub async fn get(&self, key: &str) -> Result<Secret, GwError> {
        let v = self.call(json!({"call": "get", "key": key})).await?;
        serde_json::from_value(v["item"].clone()).map_err(|e| GwError::new(Code::Other, format!("Gateway answered something unexpected: {e}")))
    }
    /// Save (or update) something the app created or was given. No question is asked.
    pub async fn put(&self, item: &PutItem) -> Result<String, GwError> {
        let v = self.call(json!({"call": "put", "item": item})).await?;
        Ok(v["result"].as_str().unwrap_or("saved").to_string())
    }
    /// Like `put`, also returning the saved item's id so the app can offer Undo.
    pub async fn put_undoable(&self, item: &PutItem) -> Result<(String, String), GwError> {
        let v = self.call(json!({"call": "put", "item": item})).await?;
        Ok((v["result"].as_str().unwrap_or("saved").to_string(), v["item"].as_str().unwrap_or("").to_string()))
    }
    /// Take back this app's last save of that item (within 10 minutes).
    pub async fn undo(&self, item_id: &str) -> Result<(), GwError> { self.call(json!({"call": "undo", "item": item_id})).await.map(|_| ()) }
    /// Website logins saved for this page's website (matched on its main address), newest first.
    pub async fn logins(&self, url: &str) -> Result<Vec<Secret>, GwError> {
        let v = self.call(json!({"call": "logins", "url": url})).await?;
        serde_json::from_value(v["logins"].clone()).map_err(|e| GwError::new(Code::Other, format!("Gateway answered something unexpected: {e}")))
    }
    /// One-time move of the app's own stored keys into Gateway.
    pub async fn handover(&self, items: &[PutItem]) -> Result<Vec<Moved>, GwError> {
        let v = self.call(json!({"call": "handover", "items": items})).await?;
        serde_json::from_value(v["moved"].clone()).map_err(|e| GwError::new(Code::Other, format!("Gateway answered something unexpected: {e}")))
    }

    /// A 1-hour access key for `email`'s mailbox or calendar. Gateway holds the long-lived sign-in
    /// and refreshes it; the app never sees it. `provider` is "google" or "microsoft".
    /// Returns (access token, expiry as Unix seconds).
    pub async fn token(&self, provider: &str, email: &str, scope: &str) -> Result<(String, u64), GwError> {
        let v = self.call_wait(json!({"call": "token", "provider": provider, "email": email, "scope": scope}), Duration::from_secs(20)).await?;
        Ok((v["access"].as_str().unwrap_or("").to_string(), v["expires"].as_u64().unwrap_or(0)))
    }
    /// Accounts signed in inside Gateway for this provider.
    pub async fn accounts(&self, provider: &str) -> Result<Vec<Account>, GwError> {
        let v = self.call(json!({"call": "accounts", "provider": provider})).await?;
        serde_json::from_value(v["accounts"].clone()).map_err(|e| GwError::new(Code::Other, format!("Gateway answered something unexpected: {e}")))
    }
    /// Ask Gateway to sign a new account in (opens the browser; waits up to 5 minutes for you).
    /// Returns (email, name). The sign-in stays in Gateway.
    pub async fn sign_in(&self, provider: &str, scope: &str) -> Result<(String, String), GwError> {
        let v = self.call_wait(json!({"call": "sign_in", "provider": provider, "scope": scope}), Duration::from_secs(310)).await?;
        Ok((v["email"].as_str().unwrap_or("").to_string(), v["name"].as_str().unwrap_or("").to_string()))
    }
    /// One-time move of the app's own old sign-ins into Gateway (each is tested first).
    pub async fn handover_tokens(&self, items: &[OldSignIn]) -> Result<Vec<MovedSignIn>, GwError> {
        let v = self.call_wait(json!({"call": "handover_tokens", "items": items}), Duration::from_secs(60)).await?;
        serde_json::from_value(v["moved"].clone()).map_err(|e| GwError::new(Code::Other, format!("Gateway answered something unexpected: {e}")))
    }

    async fn call(&self, req: Value) -> Result<Value, GwError> { self.call_wait(req, CALL_WAIT).await }

    async fn call_wait(&self, mut req: Value, wait: Duration) -> Result<Value, GwError> {
        let tx = self.ensure().await?;
        let id = self.inner.next.fetch_add(1, SeqCst);
        req["id"] = json!(id);
        let (otx, orx) = oneshot::channel();
        self.inner.pending.lock().await.insert(id, otx);
        if tx.send(req.to_string()).is_err() {
            self.inner.pending.lock().await.remove(&id);
            *self.inner.conn.lock().await = None;
            return Err(GwError::new(Code::NotRunning, "Gateway closed. Open Gateway to continue."));
        }
        let v = match tokio::time::timeout(wait, orx).await {
            Ok(Ok(v)) => v,
            Ok(Err(_)) => return Err(GwError::new(Code::NotRunning, "Gateway closed. Open Gateway to continue.")),
            Err(_) => { self.inner.pending.lock().await.remove(&id); return Err(GwError::new(Code::Other, "Gateway did not answer in time. Try again in a moment.")); }
        };
        reply(v)
    }

    async fn ensure(&self) -> Result<tokio::sync::mpsc::UnboundedSender<String>, GwError> {
        let mut g = self.inner.conn.lock().await;
        if let Some(c) = g.as_ref() { if c.alive.load(SeqCst) { return Ok(c.tx.clone()); } }
        *g = None;
        let c = sys::open(&self.inner).await?;
        let tx = c.tx.clone();
        *g = Some(c);
        drop(g);
        // Say who we are. Locked or waiting for approval still keeps the line open, so the
        // "unlocked" / "approved" event arrives and the app can try again.
        let id = self.inner.next.fetch_add(1, SeqCst);
        let (otx, orx) = oneshot::channel();
        self.inner.pending.lock().await.insert(id, otx);
        let _ = tx.send(json!({"id": id, "call": "hello", "app": self.inner.app, "v": PROTOCOL}).to_string());
        match tokio::time::timeout(CALL_WAIT, orx).await {
            Ok(Ok(v)) => { reply(v)?; Ok(tx) }
            Ok(Err(_)) => Err(GwError::new(Code::NotRunning, "Gateway closed. Open Gateway to continue.")),
            Err(_) => Err(GwError::new(Code::Other, "Gateway did not answer in time. Try again in a moment.")),
        }
    }
}

fn reply(v: Value) -> Result<Value, GwError> {
    if v["ok"].as_bool() == Some(true) { return Ok(v); }
    let msg = v["message"].as_str().unwrap_or("Gateway refused.").to_string();
    let code = match v["code"].as_str().unwrap_or("") {
        "locked" => Code::Locked, "needs-approval" => Code::NeedsApproval, "denied" => Code::Denied,
        "not-found" => Code::NotFound, "expired" => Code::Expired, _ => Code::Other };
    Err(GwError::new(code, msg))
}

fn dispatch(inner: &Inner, pending: &Pending, line: &str) -> Option<(u64, Value)> {
    let v: Value = serde_json::from_str(line).ok()?;
    if let Some(ev) = v["event"].as_str() {
        let e = match ev {
            "locked" => Event::Locked, "unlocked" => Event::Unlocked, "approved" => Event::Approved,
            "closing" => Event::Closing, "changed" => Event::Changed(v["key"].as_str().unwrap_or("").into()),
            "account-added" => Event::AccountAdded(v["provider"].as_str().unwrap_or("").into(), v["email"].as_str().unwrap_or("").into(), v["scope"].as_str().unwrap_or("").into()),
            _ => return None };
        let _ = inner.events.send(e);
        let _ = pending; return None;
    }
    Some((v["id"].as_u64()?, v))
}

/// Is Gateway installed on this laptop (it records its path when it runs)?
pub fn installed() -> bool {
    #[cfg(windows)] { sys::installed_path().map(|p| std::path::Path::new(&p).is_file()).unwrap_or(false) }
    #[cfg(not(windows))] { false }
}

/// The pipe's name for this Windows user (same rule in Gateway).
pub fn pipe_name() -> String {
    let u: String = std::env::var("USERNAME").unwrap_or_else(|_| "user".into()).chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect();
    format!(r"\\.\pipe\gateway-{u}")
}

#[cfg(windows)]
mod sys {
    use super::*;
    use std::os::windows::io::AsRawHandle;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::windows::named_pipe::ClientOptions;

    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_PIPE_BUSY: i32 = 231;

    pub(super) fn installed_path() -> Option<String> { reg_get(r"Software\Gateway", "Path") }

    fn reg_get(key: &str, name: &str) -> Option<String> {
        use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
        let k: Vec<u16> = key.encode_utf16().chain([0]).collect();
        let n: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let mut buf = vec![0u16; 1024];
        let mut len = (buf.len() * 2) as u32;
        let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, k.as_ptr(), n.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr() as _, &mut len) };
        if r != 0 { return None; }
        let s = String::from_utf16_lossy(&buf[..(len as usize / 2)]);
        Some(s.trim_end_matches('\0').to_string()).filter(|s| !s.is_empty())
    }

    pub(super) fn process_path(pid: u32) -> Option<String> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() { return None; }
            let mut buf = vec![0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len);
            CloseHandle(h);
            if ok == 0 { return None; }
            Some(String::from_utf16_lossy(&buf[..len as usize]))
        }
    }

    async fn open_pipe(name: &str) -> std::io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
        // 300 ms in all for a busy pipe.
        for _ in 0..6 {
            match ClientOptions::new().open(name) {
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => tokio::time::sleep(Duration::from_millis(50)).await,
                r => return r,
            }
        }
        ClientOptions::new().open(name)
    }

    fn launch(inner: &Inner, exe: &str) -> bool {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        // Start Gateway at most once a minute, so a broken install never loops.
        if t.saturating_sub(inner.last_launch.swap(t, SeqCst)) < 60 { return false; }
        std::process::Command::new(exe).arg("--hidden").spawn().is_ok()
    }

    pub(super) async fn open(inner: &Arc<Inner>) -> Result<Conn, GwError> {
        let name = pipe_name();
        let pipe = match open_pipe(&name).await {
            Ok(p) => p,
            Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND) => {
                let exe = installed_path().ok_or_else(|| GwError::new(Code::NotInstalled, "Gateway is not installed on this laptop."))?;
                if !std::path::Path::new(&exe).is_file() { return Err(GwError::new(Code::NotInstalled, "Gateway is not installed on this laptop.")); }
                if !launch(inner, &exe) { return Err(GwError::new(Code::NotRunning, "Gateway isn't running. Open Gateway to continue.")); }
                // Wait up to 5 s for it to open its pipe.
                let mut got = None;
                for _ in 0..25 {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    if let Ok(p) = open_pipe(&name).await { got = Some(p); break; }
                }
                got.ok_or_else(|| GwError::new(Code::NotRunning, "Gateway isn't running. Open Gateway to continue."))?
            }
            Err(_) => return Err(GwError::new(Code::NotRunning, "Gateway isn't running. Open Gateway to continue.")),
        };
        // Check that the other end really is the installed Gateway before sending anything.
        let mut pid = 0u32;
        let ok = unsafe { windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId(pipe.as_raw_handle() as _, &mut pid) };
        let server = if ok != 0 { process_path(pid) } else { None };
        let want = installed_path();
        match (server, want) {
            (Some(s), Some(w)) if s.eq_ignore_ascii_case(&w) => {}
            _ => return Err(GwError::new(Code::Other, "Something other than Gateway answered on Gateway's channel. Nothing was sent.")),
        }
        let (rd, mut wr) = tokio::io::split(pipe);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
        tokio::spawn(async move {
            while let Some(mut line) = rx.recv().await {
                line.push('\n');
                if wr.write_all(line.as_bytes()).await.is_err() { break; }
            }
        });
        let (inn, a2) = (inner.clone(), alive.clone());
        tokio::spawn(async move {
            let mut lines = BufReader::new(rd).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                if let Some((id, v)) = dispatch(&inn, &inn.pending, &l) {
                    if let Some(s) = inn.pending.lock().await.remove(&id) { let _ = s.send(v); }
                }
            }
            a2.store(false, SeqCst);
            inn.pending.lock().await.clear();
            let _ = inn.events.send(Event::Disconnected);
        });
        Ok(Conn { tx, alive })
    }
}

#[cfg(not(windows))]
mod sys {
    use super::*;
    pub(super) async fn open(_: &Arc<Inner>) -> Result<Conn, GwError> { Err(GwError::new(Code::NotInstalled, "Gateway is only on Windows.")) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn errors_map() {
        let e = reply(json!({"ok": false, "code": "locked", "message": "Gateway is locked."})).unwrap_err();
        assert_eq!(e.code, Code::Locked);
        assert!(reply(json!({"ok": true})).is_ok());
        assert!(pipe_name().starts_with(r"\\.\pipe\gateway-"));
        assert_eq!(reply(json!({"ok": false, "code": "expired", "message": "x"})).unwrap_err().code, Code::Expired);
    }
    #[tokio::test]
    async fn absent_off_windows() {
        if cfg!(windows) { return; }
        let g = Gateway::new("Test");
        assert!(g.get("x").await.unwrap_err().gateway_absent());
    }
}
