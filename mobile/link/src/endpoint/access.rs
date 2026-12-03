use super::invalid;
use crate::identity::{Secret, valid_id};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::io;

/// Explicit bootstrap exported by the native service over verified SSH. Never
/// Debug this value and never publish desktopToken in the mobile invitation.
#[derive(Serialize, Deserialize, zeroize::Zeroize, zeroize::ZeroizeOnDrop)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RelayAccess {
    pub version: u32,
    pub url: String,
    pub room: String,
    pub tls_pin: String,
    pub desktop_token: String,
    pub mobile_token: String,
}

pub(super) enum InvitationEndpoint {
    Pinned(RelayAccess),
    Proxy(ProxyAccess),
}

impl From<RelayAccess> for InvitationEndpoint {
    fn from(access: RelayAccess) -> Self {
        Self::Pinned(access)
    }
}

pub struct ProxyAccess {
    pub(super) url: String,
    pub(super) token: Secret,
}

impl ProxyAccess {
    /// The public edge must use ordinary Web PKI on a named HTTPS endpoint.
    pub fn new(url: &str, stored_token: Option<&str>) -> io::Result<Self> {
        let uri: axum::http::Uri = url.parse().map_err(|_| invalid())?;
        let authority = uri.authority().ok_or_else(invalid)?;
        let host = authority.host();
        if uri.scheme_str() != Some("wss")
            || !matches!(uri.path_and_query().map(|part| part.as_str()), None | Some("/"))
            || url.contains('#')
            || !(authority.as_str() == host || authority.as_str() == format!("{host}:443"))
            || !host.contains('.')
            || !host
                .rsplit('.')
                .next()
                .is_some_and(|label| label.bytes().any(|b| b.is_ascii_alphabetic()))
            || host.len() > 253
            || !host.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        {
            return Err(invalid());
        }
        let token = match stored_token {
            Some(token) => Secret::decode(token).map_err(|_| invalid())?,
            None => Secret::generate().map_err(io::Error::other)?,
        };
        Ok(Self { url: format!("wss://{}", host.to_ascii_lowercase()), token })
    }

    pub fn saved_token(&self) -> zeroize::Zeroizing<String> {
        self.token.expose_encoded()
    }
}

impl RelayAccess {
    pub fn parse(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() > 8192 {
            return Err(invalid());
        }
        let value: Self = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        value.validate()?;
        Ok(value)
    }

    pub fn validate(&self) -> io::Result<()> {
        let uri: axum::http::Uri = self.url.parse().map_err(|_| invalid())?;
        let authority = uri.authority().ok_or_else(invalid)?;
        if self.version != 2
            || uri.scheme_str() != Some("wss")
            || authority.as_str().contains('@')
            || authority.host().is_empty()
            || !matches!(uri.path_and_query().map(|v| v.as_str()), None | Some("") | Some("/"))
            || self.url.contains('#')
            || !valid_id(&self.room)
            || self.desktop_token == self.mobile_token
            || Secret::decode(&self.desktop_token).is_err()
            || Secret::decode(&self.mobile_token).is_err()
        {
            return Err(invalid());
        }
        self.pin_bytes()?;
        Ok(())
    }

    pub(crate) fn pin_bytes(&self) -> io::Result<[u8; 32]> {
        let encoded = self.tls_pin.strip_prefix("sha256/").ok_or_else(invalid)?;
        let bytes: [u8; 32] =
            STANDARD.decode(encoded).map_err(|_| invalid())?.try_into().map_err(|_| invalid())?;
        if STANDARD.encode(bytes) != encoded {
            return Err(invalid());
        }
        Ok(bytes)
    }
}
