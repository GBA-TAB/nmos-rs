//! Who may write (C-CTL-6, mxl-orchestrator PROPOSAL-2026-10-23-IS12-DEVICE-PROFILE: writes are refused from anyone
//! but the configured controllers and admins). Reads stay open to every session; a method that is not a read
//! (any but `Get*` / `Find*` by its class's descriptor) needs a writer.
//!
//! A writer is a principal with a bearer token. The device holds only each token's SHA-256, from the environment
//! the operator sets for every function (`NCP_WRITERS=router:<sha256 hex>,mxlctl:<sha256 hex>`), so the pod spec
//! carries no secret. The session presents the token as `Authorization: Bearer <token>`, or, for a browser's
//! WebSocket, as the `access_token` query parameter (IS-10 style). An IS-10 authorization server's JWTs replace the
//! static tokens later (the user 2026-12-15, U-4: one central issuer); the check here stays where it is.
//!
//! `NCP_WRITERS` unset or empty: every session may write, as before (one warning at start), so a pod built with this
//! code changes nothing until its configuration names the writers.
use axum::http::{HeaderMap, Uri, header};
use sha2::{Digest, Sha256};

use crate::matrix::Caller;

/// The environment variable naming the writers.
pub const ENV: &str = "NCP_WRITERS";

/// The writers a device accepts; `open` when none are configured.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WriterPolicy {
    writers: Vec<(String, [u8; 32])>,
}

/// A session's standing under a [`WriterPolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// Who the session is: the writer's principal, or anonymous.
    pub caller: Caller,
    /// Whether the session may call methods that are not reads.
    pub may_write: bool,
}

impl WriterPolicy {
    /// Every session may write (no writers configured).
    pub fn open() -> Self {
        Self::default()
    }

    /// `principal:<sha256 hex>` entries, comma separated (spaces ignored). An entry that does not parse is an error:
    /// a typo must not silently open or close the device.
    pub fn parse(spec: &str) -> Result<Self, String> {
        let mut writers = Vec::new();
        for entry in spec.split(',').map(str::trim).filter(|e| !e.is_empty()) {
            let (principal, hex) = entry.split_once(':').ok_or_else(|| format!("{ENV}: `{entry}` is not principal:<sha256 hex>"))?;
            let principal = principal.trim();
            if principal.is_empty() {
                return Err(format!("{ENV}: `{entry}` has no principal"));
            }
            writers.push((principal.to_string(), parse_hex32(hex.trim()).ok_or_else(|| format!("{ENV}: `{principal}`'s hash is not 64 hex digits"))?));
        }
        Ok(Self { writers })
    }

    /// From [`ENV`]. A bad value refuses every write (and says so) rather than opening the device.
    pub fn from_env() -> Self {
        match std::env::var(ENV) {
            Err(_) => {
                tracing::warn!("{ENV} is not set: every IS-12 session may write (C-CTL-6 needs the configured writers)");
                Self::open()
            }
            Ok(v) if v.trim().is_empty() => {
                tracing::warn!("{ENV} is empty: every IS-12 session may write (C-CTL-6 needs the configured writers)");
                Self::open()
            }
            Ok(v) => match Self::parse(&v) {
                Ok(p) => {
                    tracing::info!(writers = ?p.principals(), "IS-12 writes only from the configured writers (C-CTL-6)");
                    p
                }
                Err(e) => {
                    tracing::error!("{e}: no IS-12 session may write");
                    Self { writers: vec![(String::new(), [0; 32])] }
                }
            },
        }
    }

    /// True when no writers are configured: every session may write.
    pub fn is_open(&self) -> bool {
        self.writers.is_empty()
    }

    /// The configured writers' principals.
    pub fn principals(&self) -> Vec<&str> {
        self.writers.iter().map(|(p, _)| p.as_str()).filter(|p| !p.is_empty()).collect()
    }

    /// The session an upgrade request opens: a writer when its token's hash is configured, else anonymous (reads only).
    /// Open policy: anonymous, and may write.
    pub fn session(&self, headers: &HeaderMap, uri: &Uri) -> Session {
        if self.is_open() {
            return Session { caller: Caller::default(), may_write: true };
        }
        let Some(token) = token(headers, uri) else {
            return Session { caller: Caller::default(), may_write: false };
        };
        let hash: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        // compare every entry, without stopping early
        let mut found: Option<&str> = None;
        for (principal, h) in &self.writers {
            if eq32(h, &hash) && !principal.is_empty() {
                found = found.or(Some(principal));
            }
        }
        match found {
            Some(p) => Session { caller: Caller { principal: Some(p.to_string()) }, may_write: true },
            None => Session { caller: Caller::default(), may_write: false },
        }
    }
}

/// The bearer token of an upgrade request: `Authorization: Bearer`, else the `access_token` query parameter.
pub fn token(headers: &HeaderMap, uri: &Uri) -> Option<String> {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")))
        .map(|t| t.trim().to_string());
    bearer.filter(|t| !t.is_empty()).or_else(|| {
        uri.query()?.split('&').find_map(|kv| kv.strip_prefix("access_token=")).map(percent_decode).filter(|t| !t.is_empty())
    })
}

/// The SHA-256 of a token as the hex `NCP_WRITERS` wants (for the tools that write the configuration).
pub fn token_hash_hex(token: &str) -> String {
    Sha256::digest(token.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

fn eq32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn parse_hex32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        // `+` stays `+` (RFC 3986 gives it no meaning in a query; a raw base64 token keeps it)
        if b[i] == b'%' {
            if let Some(v) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(auth: Option<&str>, query: &str) -> (HeaderMap, Uri) {
        let mut h = HeaderMap::new();
        if let Some(a) = auth {
            h.insert(header::AUTHORIZATION, a.parse().unwrap());
        }
        (h, format!("/x-nmos/ncp/v1.0/connect{query}").parse().unwrap())
    }

    #[test]
    fn open_when_unset_writer_by_token_else_reads_only() {
        let (h, u) = req(None, "");
        assert!(WriterPolicy::open().session(&h, &u).may_write);

        let p = WriterPolicy::parse(&format!("router:{}, mxlctl:{}", token_hash_hex("r-secret"), token_hash_hex("m-secret"))).unwrap();
        assert_eq!(p.principals(), vec!["router", "mxlctl"]);
        let (h, u) = req(Some("Bearer r-secret"), "");
        assert_eq!(p.session(&h, &u), Session { caller: Caller { principal: Some("router".into()) }, may_write: true });
        let (h, u) = req(None, "?x=1&access_token=m-secret");
        assert_eq!(p.session(&h, &u).caller.principal.as_deref(), Some("mxlctl"));
        let (h, u) = req(Some("Bearer wrong"), "");
        assert_eq!(p.session(&h, &u), Session { caller: Caller::default(), may_write: false });
        let (h, u) = req(None, "");
        assert!(!p.session(&h, &u).may_write);
    }

    #[test]
    fn a_bad_entry_is_an_error_not_an_open_device() {
        assert!(WriterPolicy::parse("router").is_err());
        assert!(WriterPolicy::parse("router:abc").is_err());
        assert!(WriterPolicy::parse(&format!(":{}", token_hash_hex("x"))).is_err());
        assert!(WriterPolicy::parse(" , ").unwrap().is_open());
    }

    #[test]
    fn query_tokens_are_percent_decoded() {
        let p = WriterPolicy::parse(&format!("ui:{}", token_hash_hex("a+b/c="))).unwrap();
        let (h, u) = req(None, "?access_token=a%2Bb%2Fc%3D");
        assert!(p.session(&h, &u).may_write);
        let (h, u) = req(None, "?access_token=a+b/c%3D");
        assert!(p.session(&h, &u).may_write);
    }
}
