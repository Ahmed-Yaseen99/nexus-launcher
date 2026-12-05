//! Open a Microsoft authorization URL in a user-selected system browser.
//! The portal reports dispatch only, never authentication or Store access.
#![allow(dead_code)] // The Store authorization provider is not wired yet.

use ashpd::desktop::{open_uri::OpenFileRequest, ResponseError};
use ashpd::{PortalError, WindowIdentifier};
use url::Url;

const OPEN_URI: &str = "org.freedesktop.portal.OpenURI";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Choice {
    Default,
    Ask,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Outcome {
    Dispatched,
    Cancelled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Error {
    InvalidAuthorizationUrl,
    ChooserUnavailable,
    PortalUnavailable,
}

pub(super) fn microsoft_authorization_url(raw: &str) -> Result<Url, Error> {
    const ENDPOINTS: [&str; 2] = [
        "https://login.microsoftonline.com/consumers/oauth2/v2.0/authorize?",
        "https://login.live.com/oauth20_authorize.srf?",
    ];
    if raw.len() > 8 * 1024
        || !raw.bytes().all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'\\' | b'#'))
        || !ENDPOINTS.iter().any(|endpoint| raw.starts_with(endpoint))
    {
        return Err(Error::InvalidAuthorizationUrl);
    }
    let uri = Url::parse(raw).map_err(|_| Error::InvalidAuthorizationUrl)?;
    if uri.query().is_none_or(str::is_empty) { return Err(Error::InvalidAuthorizationUrl); }
    Ok(uri)
}

/// Call with a URL supplied by the launcher's authorization provider, not a
/// URL entered by the user. This function neither constructs such a URL nor
/// implies that Microsoft grants the provider access to Store licenses.
pub(crate) async fn open(
    authorization_url: &str,
    choice: Choice,
    parent: Option<WindowIdentifier>,
) -> Result<Outcome, Error> {
    let uri = microsoft_authorization_url(authorization_url)?;
    if choice == Choice::Ask {
        // Before v3 a backend may ignore `ask`, silently opening a browser.
        let connection = zbus::Connection::session().await.map_err(|_| Error::PortalUnavailable)?;
        let portal = zbus::Proxy::new(&connection, "org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop", OPEN_URI)
            .await.map_err(|_| Error::PortalUnavailable)?;
        let version: u32 = portal.get_property("version").await.map_err(|_| Error::PortalUnavailable)?;
        if version < 3 { return Err(Error::ChooserUnavailable); }
    }
    let result = OpenFileRequest::default()
        .identifier(parent)
        .ask(choice == Choice::Ask)
        .send_uri(&uri)
        .await
        .and_then(|request| request.response());
    match result {
        Ok(()) => Ok(Outcome::Dispatched),
        Err(ashpd::Error::Response(ResponseError::Cancelled) | ashpd::Error::Portal(PortalError::Cancelled(_))) => Ok(Outcome::Cancelled),
        Err(_) => Err(Error::PortalUnavailable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/authorize?client_id=fixture";

    #[test]
    fn accepts_only_exact_https_authorization_routes() {
        assert!(microsoft_authorization_url(URL).is_ok());
        assert!(microsoft_authorization_url("https://login.live.com/oauth20_authorize.srf?client_id=fixture").is_ok());
        for bad in [
            "https://login.live.com.evil.invalid/oauth20_authorize.srf?x=1",
            "https://login.live.com:443/oauth20_authorize.srf?x=1",
            "https://example.invalid@login.live.com/oauth20_authorize.srf?x=1",
            "https://login.live.com/oauth20_authorize.srf?",
            "https://login.live.com/oauth20_authorize.srf?x=1#fragment",
            "https://login.live.com/ppsecure/InlineLogin.srf?x=1",
        ] {
            assert_eq!(microsoft_authorization_url(bad), Err(Error::InvalidAuthorizationUrl));
        }
    }

    #[test]
    #[ignore = "requires a private portal fixture; never opens an actual browser"]
    fn portal_fixture_exercises_choice_and_cancellation() {
        let expected = match std::env::var("NEXUS_TEST_BROWSER_PORTAL").as_deref() {
            Ok("ask") => (Choice::Ask, Ok(Outcome::Cancelled)),
            Ok("default") => (Choice::Default, Ok(Outcome::Dispatched)),
            Ok("old") => (Choice::Ask, Err(Error::ChooserUnavailable)),
            _ => panic!("expected private fixture mode"),
        };
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        assert_eq!(rt.block_on(open(URL, expected.0, None)), expected.1);
    }
}
