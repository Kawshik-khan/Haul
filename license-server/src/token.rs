//! Signed tokens: `base64url(json payload) "." base64url(ed25519 signature)`.
//! The app holds only the public key, so it can check a token offline but never make one.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde_json::Value;

pub fn sign(key: &SigningKey, payload: &Value) -> String {
    let body = B64.encode(serde_json::to_vec(payload).expect("json"));
    let sig = key.sign(body.as_bytes());
    format!("{body}.{}", B64.encode(sig.to_bytes()))
}

pub fn verify(key: &VerifyingKey, token: &str) -> Option<Value> {
    let (body, sig) = token.split_once('.')?;
    let sig: [u8; 64] = B64.decode(sig).ok()?.try_into().ok()?;
    key.verify(body.as_bytes(), &Signature::from_bytes(&sig)).ok()?;
    serde_json::from_slice(&B64.decode(body).ok()?).ok()
}
