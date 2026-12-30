//! The ScreenShark API: a [`Client`], and a file per resource with a function per call, as
//! the console has them (`auth`, `recordings`). The app's own calls (devices, updates) are in
//! the shell's `api` folder, on the same client.

pub mod auth;
pub mod recordings;

use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;

/// Why a call failed: the API's message (its `detail`) and status, or why it wasn't reached
/// (no status).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub status: Option<u16>,
    pub message: String,
}

impl Error {
    /// The token was refused: signed out elsewhere, revoked, or the account disabled.
    pub fn is_signed_out(&self) -> bool {
        matches!(self.status, Some(401 | 403))
    }

    pub fn is_not_found(&self) -> bool {
        self.status == Some(404)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<Error> for String {
    fn from(e: Error) -> Self {
        e.message
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// How long a call may take, unless [`Client::timeout`] says otherwise.
const TIMEOUT: Duration = Duration::from_secs(15);

/// The API at a base URL, signed in with a token or not.
#[derive(Debug, Clone)]
pub struct Client {
    base: String,
    token: Option<String>,
    agent: ureq::Agent,
}

impl Client {
    /// The API at `base`, signed out.
    pub fn new(base: impl Into<String>) -> Self {
        Self {
            base: base.into().trim_end_matches('/').to_string(),
            token: None,
            agent: agent(TIMEOUT),
        }
    }

    /// This app's API ([`crate::account::api_url`]), signed in as the stored account if
    /// there is one. Reads the keychain.
    pub fn current() -> Self {
        let client = Self::new(crate::account::api_url());
        match crate::account::token() {
            Some(token) => client.token(token),
            None => client,
        }
    }

    /// Signed in with `token`.
    pub fn token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    /// Calls taking up to `timeout` (an upload's, say).
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.agent = agent(timeout);
        self
    }

    pub fn is_signed_in(&self) -> bool {
        self.token.is_some()
    }

    /// The full URL of `path` (which starts with `/`).
    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    pub fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let request = self.authorized(self.agent.get(self.url(path)));
        read(request.call())
    }

    pub fn post<T: DeserializeOwned>(&self, path: &str, body: &impl Serialize) -> Result<T> {
        let request = self.authorized(self.agent.post(self.url(path)));
        read(request.send_json(body))
    }

    /// POSTs with no body, and no reply wanted.
    pub fn post_empty(&self, path: &str) -> Result<()> {
        let request = self.authorized(self.agent.post(self.url(path)));
        succeeded(request.send_empty())
    }

    pub fn delete(&self, path: &str) -> Result<()> {
        let request = self.authorized(self.agent.delete(self.url(path)));
        succeeded(request.call())
    }

    fn authorized<B>(&self, request: ureq::RequestBuilder<B>) -> ureq::RequestBuilder<B> {
        match &self.token {
            Some(token) => request.header("Authorization", &format!("Bearer {token}")),
            None => request,
        }
    }
}

/// An agent for the API: statuses are looked at, not turned into errors; IPv4 first (see
/// [`crate::net`]).
fn agent(timeout: Duration) -> ureq::Agent {
    crate::net::agent(
        ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .user_agent(concat!("ScreenShark/", env!("CARGO_PKG_VERSION"))),
    )
}

type Response = std::result::Result<ureq::http::Response<ureq::Body>, ureq::Error>;

/// The reply as `T`, or why not.
fn read<T: DeserializeOwned>(response: Response) -> Result<T> {
    let mut response = checked(response)?;
    response.body_mut().read_json().map_err(|e| Error {
        status: Some(response.status().as_u16()),
        message: format!("Unexpected reply from ScreenShark: {e}"),
    })
}

fn succeeded(response: Response) -> Result<()> {
    checked(response).map(drop)
}

/// The response if it's a success, else the API's message.
fn checked(response: Response) -> Result<ureq::http::Response<ureq::Body>> {
    let mut response = response.map_err(|e| Error {
        status: None,
        message: format!("Couldn't reach ScreenShark: {e}"),
    })?;
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    #[derive(serde::Deserialize)]
    struct Detail {
        detail: String,
    }
    let message = match response.body_mut().read_json::<Detail>() {
        Ok(d) => d.detail,
        Err(_) => format!("ScreenShark answered {status}"),
    };
    Err(Error {
        status: Some(status.as_u16()),
        message,
    })
}
