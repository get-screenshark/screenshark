//! Signing the desktop app in and out (`/auth`).

use serde::{Deserialize, Serialize};

use super::{Client, Result};
use crate::account::Account;

/// What signing in gives the app: its token, and the account it's for.
#[derive(Debug, Clone, Deserialize)]
pub struct DesktopToken {
    pub token: String,
    pub user: Account,
}

/// Turns the code the browser brought back into a token for this computer (`device_name`),
/// proving it started the sign-in with `verifier`.
pub fn desktop_token(
    client: &Client,
    code: &str,
    verifier: &str,
    device_name: &str,
) -> Result<DesktopToken> {
    #[derive(Serialize)]
    struct Request<'a> {
        code: &'a str,
        verifier: &'a str,
        device_name: &'a str,
    }
    client.post(
        "/auth/desktop/token",
        &Request {
            code,
            verifier,
            device_name,
        },
    )
}

/// Ends the client's session: its token stops working.
pub fn desktop_logout(client: &Client) -> Result<()> {
    client.post_empty("/auth/desktop/logout")
}

/// The account the client is signed in as, as it is now.
pub fn me(client: &Client) -> Result<Account> {
    client.get("/auth/me")
}
