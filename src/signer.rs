//! Request signing (`X-Hmac`) and the secure module a [`Client`](crate::Client) shares.
//!
//! Every gateway request carries an `X-Hmac` signature over its exact path and
//! body, keyed by the access token. LINE only accepts signatures computed by its
//! own `ltsm.wasm`, which [`Client::new`](crate::Client::new) signs with.
//! [`Client::with_signer`](crate::Client::with_signer) takes any [`Signer`], so tests
//! against a mock gateway can run without the wasm file ([`FakeSigner`]).

use std::fmt;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use sha2::{Digest, Sha256};

use crate::error::Result;
use crate::ltsm::{self, Ltsm};

/// Computes the `X-Hmac` header of a gateway request.
pub trait Signer: Send + Sync {
    /// The signature over `path` (exactly as sent, with the query string for GETs) and
    /// `body` (exactly as sent, `""` when there is none), keyed by `access_token`
    /// (`""` before login).
    fn sign(&self, access_token: &str, path: &str, body: &str) -> Result<String>;
}

/// The one `ltsm.wasm` instance of a client, loaded when first needed.
///
/// It signs requests ([`LtsmSigner`]) and holds every Letter Sealing key and channel,
/// whose handles are only valid in the instance that issued them.
pub(crate) struct SharedLtsm {
    module: Mutex<Option<Ltsm>>,
}

impl SharedLtsm {
    /// Holding an instance that is already running.
    pub(crate) fn loaded(module: Ltsm) -> Self {
        SharedLtsm {
            module: Mutex::new(Some(module)),
        }
    }

    /// Loading the module (`Ltsm::new`) on first use.
    pub(crate) fn unloaded() -> Self {
        SharedLtsm {
            module: Mutex::new(None),
        }
    }

    /// Run `f` against the module, loading it first if needed.
    pub(crate) fn with<R>(&self, f: impl FnOnce(&mut Ltsm) -> R) -> ltsm::Result<R> {
        let mut slot = self
            .module
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if slot.is_none() {
            *slot = Some(Ltsm::new()?);
        }
        Ok(f(slot.as_mut().expect("loaded above")))
    }
}

impl fmt::Debug for SharedLtsm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let loaded = self.module.lock().map(|slot| slot.is_some()).unwrap_or(false);
        f.debug_struct("SharedLtsm").field("loaded", &loaded).finish()
    }
}

/// Signs with LINE's `ltsm.wasm`, the only signatures the gateway accepts.
pub(crate) struct LtsmSigner(pub(crate) Arc<SharedLtsm>);

impl Signer for LtsmSigner {
    fn sign(&self, access_token: &str, path: &str, body: &str) -> Result<String> {
        Ok(self.0.with(|module| module.hmac(access_token, path, body))??)
    }
}

/// A deterministic stand-in signature, for tests against a mock gateway.
///
/// LINE rejects it. It needs no `ltsm.wasm`: the signature is
/// `fake-` + base64(SHA-256(token, NUL, path, NUL, body)), which
/// [`FakeSigner::signature`] computes for a mock to compare with.
#[derive(Debug, Clone, Copy, Default)]
pub struct FakeSigner;

impl FakeSigner {
    /// The `X-Hmac` this signer sends for a request.
    pub fn signature(access_token: &str, path: &str, body: &str) -> String {
        let mut hasher = Sha256::new();
        for (index, part) in [access_token, path, body].into_iter().enumerate() {
            if index > 0 {
                hasher.update([0]);
            }
            hasher.update(part.as_bytes());
        }
        format!("fake-{}", B64.encode(hasher.finalize()))
    }
}

impl Signer for FakeSigner {
    fn sign(&self, access_token: &str, path: &str, body: &str) -> Result<String> {
        Ok(Self::signature(access_token, path, body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_signatures_depend_on_token_path_and_body() {
        let signature = FakeSigner::signature("A", "/p", "[]");
        assert_eq!(signature, FakeSigner.sign("A", "/p", "[]").unwrap());
        assert!(signature.starts_with("fake-"));
        // A header value: base64 only.
        assert!(signature.bytes().all(|b| b.is_ascii_graphic()));
        for other in [
            FakeSigner::signature("B", "/p", "[]"),
            FakeSigner::signature("A", "/q", "[]"),
            FakeSigner::signature("A", "/p", "[1]"),
            // The separators keep the parts apart.
            FakeSigner::signature("A/", "p", "[]"),
        ] {
            assert_ne!(signature, other);
        }
    }
}
