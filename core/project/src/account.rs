//! The ScreenShark account this computer is signed in to: the app and the command line
//! share it (sharing recordings with a link needs one).
//!
//! Signing in happens in the browser, on the console's own sign-in page, so the app never sees
//! a password or a Google sign-in:
//!
//! 1. The app (or `screenshark-cli login`) makes a random verifier, listens on a port on `127.0.0.1`, and opens
//!    `{console}/desktop?port=…&state=…&challenge=sha256(verifier)`.
//! 2. The console (signed in, or after signing in) asks the API for a one-time code for that
//!    challenge and sends the browser to `http://127.0.0.1:{port}/callback?code=…&state=…`.
//! 3. The app turns the code and its verifier into a token (`POST /auth/desktop/token`), keeps
//!    it in the system's keychain, and sends the browser on to a "You're signed in" page.
//!
//! At launch the stored account is used straight away and checked with the API in the
//! background (`GET /auth/me`). Only a definite no (the token was revoked, or the account was
//! disabled) signs the app out: offline, it keeps working.
//!
//! The app also keeps whether the account had a license when last asked (`licensed`, see
//! [`Session`]); checking licenses is the app's own business.
//!
//! `SCREENSHARK_API_BASE_URL` and `SCREENSHARK_CONSOLE_URL` point a development build at a
//! local API and console.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::api::auth::DesktopToken;
use crate::api::{self, Client};

const API_URL: &str = "https://api.getscreenshark.com";
const CONSOLE_URL: &str = "https://getscreenshark.com/console";

/// The keychain item: the service and account names it's filed under.
const KEYCHAIN_SERVICE: &str = "com.getscreenshark";
const KEYCHAIN_ACCOUNT: &str = "account";

/// How long the browser has to come back before the sign-in gives up.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Who the app is signed in as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: i64,
    pub email: String,
    pub name: Option<String>,
}

impl Account {
    /// The name, or the email when there's no name.
    pub fn display_name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.email)
    }
}

/// What's kept in the keychain: the token, the account it belongs to (shown offline), and
/// whether the account had a license when last asked (the app's to set).
#[derive(Clone, Serialize, Deserialize)]
pub struct Session {
    pub token: String,
    pub account: Account,
    /// Not known yet for accounts stored before licenses: not licensed until asked.
    #[serde(default)]
    pub licensed: bool,
}

/// The account signed in now, for screens that show it (Settings).
static CURRENT: Mutex<Option<Account>> = Mutex::new(None);

pub fn current() -> Option<Account> {
    CURRENT.lock().ok().and_then(|c| c.clone())
}

pub fn set_current(account: Option<Account>) {
    if let Ok(mut c) = CURRENT.lock() {
        *c = account;
    }
}

pub fn api_url() -> String {
    std::env::var("SCREENSHARK_API_BASE_URL")
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| API_URL.into())
        .trim_end_matches('/')
        .to_string()
}

pub fn console_url() -> String {
    std::env::var("SCREENSHARK_CONSOLE_URL")
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| CONSOLE_URL.into())
        .trim_end_matches('/')
        .to_string()
}

/// The account stored on this computer, if the app is signed in. Reads the keychain.
pub fn stored() -> Option<Account> {
    let account = load().map(|s| s.account);
    set_current(account.clone());
    account
}

/// The stored sign-in's token, for the API.
pub fn token() -> Option<String> {
    load().map(|s| s.token)
}

/// The sign-in to share recordings with.
pub fn share_account() -> Option<crate::share::Account> {
    Some(crate::share::Account {
        api: api_url(),
        token: token()?,
    })
}

/// Signs the app out: forgets the stored account now, and returns the call that ends its
/// session with the API, to [`Revoke::send`] off the UI thread.
pub fn sign_out() -> Option<Revoke> {
    let stored = load();
    forget();
    stored.map(|s| Revoke(s.token))
}

/// Ending a signed-out session with the API, so its token stops working.
pub struct Revoke(String);

impl Revoke {
    /// Blocks; when the API can't be reached the token is simply forgotten.
    pub fn send(self) {
        let _ = api::auth::desktop_logout(&Client::new(api_url()).token(self.0));
    }
}

/// A sign-in waiting for the browser.
pub struct Pending {
    listener: TcpListener,
    state: String,
    verifier: String,
    /// The page the browser was sent to, to open again or copy.
    pub url: String,
}

/// Starts signing in: listens for the browser's return, and opens the console's sign-in page.
pub fn begin() -> Result<Pending, String> {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|e| format!("Couldn't start signing in: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("Couldn't start signing in: {e}"))?
        .port();
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("Couldn't start signing in: {e}"))?;
    let state = random_hex(16);
    let verifier = random_hex(32);
    let challenge = hex(&Sha256::digest(verifier.as_bytes()));
    let url = format!(
        "{}/desktop?port={port}&state={state}&challenge={challenge}",
        console_url()
    );
    open_in_browser(&url);
    Ok(Pending {
        listener,
        state,
        verifier,
        url,
    })
}

impl Pending {
    /// Waits for the browser to come back, then collects the token and stores it. Blocks
    /// until then, until `cancel` is set, or for 15 minutes; run it off the UI thread.
    pub fn wait(self, cancel: Arc<AtomicBool>) -> Result<Account, String> {
        let deadline = Instant::now() + SIGN_IN_TIMEOUT;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(String::new());
            }
            if Instant::now() > deadline {
                return Err("Signing in took too long. Try again.".into());
            }
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if let Some(result) = self.answer(stream) {
                        return result;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(e) => return Err(format!("Couldn't finish signing in: {e}")),
            }
        }
    }

    /// Answers one request to the port: `None` for anything but the sign-in coming back
    /// (a browser asking for a favicon, say).
    fn answer(&self, stream: TcpStream) -> Option<Result<Account, String>> {
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut reader = BufReader::new(&stream);
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        // The rest of the request isn't needed, but is read so the browser sees a clean reply.
        let mut header = String::new();
        while reader.read_line(&mut header).is_ok_and(|n| n > 2) {
            header.clear();
        }

        let target = line.split_whitespace().nth(1).unwrap_or("");
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        if path != "/callback" {
            respond(&stream, "404 Not Found", None);
            return None;
        }
        let param = |name: &str| {
            query
                .split('&')
                .filter_map(|pair| pair.split_once('='))
                .find(|(k, _)| *k == name)
                .map(|(_, v)| percent_decode(v))
        };
        let done = format!("{}/desktop/done", console_url());
        if param("state").as_deref() != Some(self.state.as_str()) {
            respond(
                &stream,
                "303 See Other",
                Some(&format!("{done}?error=state")),
            );
            return Some(Err("That sign-in didn't match this one. Try again.".into()));
        }
        let Some(code) = param("code") else {
            respond(
                &stream,
                "303 See Other",
                Some(&format!("{done}?error=code")),
            );
            return Some(Err("Sign-in didn't finish. Try again.".into()));
        };
        let result = self.collect(&code);
        let to = match &result {
            Ok(_) => done,
            Err(_) => format!("{done}?error=token"),
        };
        respond(&stream, "303 See Other", Some(&to));
        Some(result)
    }

    /// Turns the browser's code into a token, and stores it.
    fn collect(&self, code: &str) -> Result<Account, String> {
        let DesktopToken { token, user } = api::auth::desktop_token(
            &Client::new(api_url()),
            code,
            &self.verifier,
            &device_name(),
        )
        .map_err(|e| match e.status {
            Some(403) => "This account is disabled.".to_string(),
            Some(_) => "Sign-in didn't go through. Try again.".into(),
            None => "Couldn't finish signing in. Check your connection and try again.".into(),
        })?;
        save(&Session {
            token,
            account: user.clone(),
            licensed: false,
        });
        set_current(Some(user.clone()));
        Ok(user)
    }
}

fn respond(mut stream: &TcpStream, status: &str, location: Option<&str>) {
    let location = location
        .map(|l| format!("Location: {l}\r\n"))
        .unwrap_or_default();
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\n{location}Content-Length: 0\r\nConnection: close\r\n\r\n"
    );
    let _ = stream.flush();
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let byte = std::str::from_utf8(&bytes[i + 1..i + 3])
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok());
                match byte {
                    Some(b) => {
                        out.push(b);
                        i += 3;
                        continue;
                    }
                    None => out.push(b'%'),
                }
            }
            b'+' => out.push(b' '),
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// This computer's name, so the account's devices can be told apart.
pub fn device_name() -> String {
    let host = std::env::var("COMPUTERNAME")
        .ok()
        .or_else(|| {
            std::process::Command::new("hostname")
                .output()
                .ok()
                .and_then(|o| String::from_utf8(o.stdout).ok())
        })
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty());
    let os = match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        other => other,
    };
    match host {
        Some(host) => format!("{host} ({os})"),
        None => os.to_string(),
    }
}

/// Opens `url` in the default browser.
pub fn open_in_browser(url: &str) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // No console window flashing up.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).expect("the system's random numbers");
    hex(&buf)
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// Storage: the system's keychain (the macOS Keychain, Windows' Credential Manager, the Secret
// Service on Linux). Where there's none (a Linux desktop without a keyring running), a file
// only this user can read, in the app's settings folder.

fn keychain() -> Option<keyring::Entry> {
    keyring::Entry::new(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT).ok()
}

fn fallback_file() -> std::path::PathBuf {
    crate::paths::config_dir().join("account.json")
}

/// The stored session (keychain, or the fallback file).
pub fn load() -> Option<Session> {
    let from_keychain = keychain().and_then(|k| k.get_password().ok());
    let json = from_keychain.or_else(|| std::fs::read_to_string(fallback_file()).ok())?;
    serde_json::from_str(&json).ok()
}

/// Stores `stored` (keychain, or the fallback file).
pub fn save(stored: &Session) {
    let Ok(json) = serde_json::to_string(stored) else {
        return;
    };
    if keychain().is_some_and(|k| k.set_password(&json).is_ok()) {
        let _ = std::fs::remove_file(fallback_file());
        return;
    }
    let path = fallback_file();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    if let Ok(mut file) = options.open(&path) {
        let _ = file.write_all(json.as_bytes());
    }
}

/// Forgets the stored account.
pub fn forget() {
    if let Some(k) = keychain() {
        let _ = k.delete_credential();
    }
    let _ = std::fs::remove_file(fallback_file());
    set_current(None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_query_values() {
        assert_eq!(percent_decode("a%2Db_c"), "a-b_c");
        assert_eq!(percent_decode("plain"), "plain");
        assert_eq!(percent_decode("bad%zz"), "bad%zz");
        assert_eq!(percent_decode("end%2"), "end%2");
    }

    #[test]
    fn challenge_is_the_verifiers_sha256() {
        assert_eq!(
            hex(&Sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(random_hex(32).len(), 64);
    }

    /// The browser coming back to the port: a stray request is turned away, and a sign-in
    /// that isn't this one is refused without asking the API.
    #[test]
    fn answers_the_browser() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let pending = Pending {
            listener,
            state: "s".repeat(32),
            verifier: random_hex(32),
            url: String::new(),
        };
        let ask = |path: &str| {
            let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
            write!(c, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
            c
        };
        let read = |c: TcpStream| {
            let mut s = String::new();
            let _ = std::io::Read::read_to_string(&mut &c, &mut s);
            s
        };

        let c = ask("/favicon.ico");
        let (s, _) = pending.listener.accept().unwrap();
        assert!(pending.answer(s).is_none());
        assert!(read(c).starts_with("HTTP/1.1 404"));

        let c = ask("/callback?code=x&state=wrong");
        let (s, _) = pending.listener.accept().unwrap();
        assert!(matches!(pending.answer(s), Some(Err(_))));
        let reply = read(c);
        assert!(reply.starts_with("HTTP/1.1 303"));
        assert!(reply.contains("/desktop/done?error=state"));
    }
}
