//! HTTP Signatures (draft-cavage, rsa-sha256) as Mastodon and most of the fediverse use them.

use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs1v15::{Signature, SigningKey, VerifyingKey};
use rsa::pkcs8::{DecodePrivateKey, DecodePublicKey, EncodePrivateKey, EncodePublicKey, LineEnding};
use rsa::signature::{SignatureEncoding, Signer, Verifier};
use rsa::{RsaPrivateKey, RsaPublicKey};
use sha2::{Digest, Sha256};

pub fn generate_key() -> Result<String> {
    let key = RsaPrivateKey::new(&mut rand::thread_rng(), 2048)?;
    Ok(key.to_pkcs8_pem(LineEnding::LF)?.to_string())
}

/// Accepts PKCS#8 ("BEGIN PRIVATE KEY") and PKCS#1 ("BEGIN RSA PRIVATE KEY", what Mastodon stores).
pub fn parse_private(pem: &str) -> Result<RsaPrivateKey> {
    RsaPrivateKey::from_pkcs8_pem(pem)
        .or_else(|_| RsaPrivateKey::from_pkcs1_pem(pem))
        .map_err(|e| anyhow!("not an RSA private key in PEM form: {e}"))
}

pub fn public_pem(private_pem: &str) -> Result<String> {
    Ok(parse_private(private_pem)?.to_public_key().to_public_key_pem(LineEnding::LF)?)
}

pub fn digest_header(body: &[u8]) -> String {
    format!("SHA-256={}", B64.encode(Sha256::digest(body)))
}

pub fn http_date() -> String {
    chrono::Utc::now().format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

/// Headers to add to an outgoing request so the receiver can verify it came from `key_id`'s owner.
pub fn sign_request(
    private_pem: &str,
    key_id: &str,
    method: &str,
    url: &reqwest::Url,
    body: Option<&[u8]>,
) -> Result<Vec<(&'static str, String)>> {
    let host = match url.port() {
        Some(p) => format!("{}:{p}", url.host_str().context("url has no host")?),
        None => url.host_str().context("url has no host")?.to_string(),
    };
    let target = match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_string(),
    };
    let date = http_date();
    let mut signed = format!("(request-target): {} {target}\nhost: {host}\ndate: {date}", method.to_lowercase());
    let mut names = "(request-target) host date".to_string();
    let mut out = vec![("host", host), ("date", date)];
    if let Some(body) = body {
        let digest = digest_header(body);
        signed.push_str(&format!("\ndigest: {digest}\ncontent-type: application/activity+json"));
        names.push_str(" digest content-type");
        out.push(("digest", digest));
        out.push(("content-type", "application/activity+json".into()));
    }
    let signer = SigningKey::<Sha256>::new(parse_private(private_pem)?);
    let signature = B64.encode(signer.sign(signed.as_bytes()).to_bytes());
    out.push((
        "signature",
        format!(r#"keyId="{key_id}",algorithm="rsa-sha256",headers="{names}",signature="{signature}""#),
    ));
    Ok(out)
}

pub struct ParsedSignature {
    pub key_id: String,
    pub headers: Vec<String>,
    pub signature: Vec<u8>,
}

pub fn parse_signature_header(value: &str) -> Result<ParsedSignature> {
    let (mut key_id, mut headers, mut signature) = (None, None, None);
    for part in value.split(',') {
        let Some((k, v)) = part.trim().split_once('=') else { continue };
        let v = v.trim_matches('"');
        match k {
            "keyId" => key_id = Some(v.to_string()),
            "headers" => headers = Some(v.split(' ').map(str::to_lowercase).collect()),
            "signature" => signature = Some(B64.decode(v).context("signature is not base64")?),
            _ => {}
        }
    }
    Ok(ParsedSignature {
        key_id: key_id.context("signature has no keyId")?,
        headers: headers.unwrap_or_else(|| vec!["date".into()]),
        signature: signature.context("signature has no signature value")?,
    })
}

/// Checks an incoming request against the sender's public key. `header` looks up a request
/// header by lowercase name.
pub fn verify_request(
    parsed: &ParsedSignature,
    public_pem: &str,
    method: &str,
    path_and_query: &str,
    header: impl Fn(&str) -> Option<String>,
    body: &[u8],
) -> Result<()> {
    for required in ["(request-target)", "host", "date", "digest"] {
        if !parsed.headers.iter().any(|h| h == required) {
            bail!("signature does not cover {required}");
        }
    }
    if header("digest").as_deref() != Some(digest_header(body).as_str()) {
        bail!("digest does not match the body");
    }
    let date = header("date").context("no date header")?;
    let sent = chrono::DateTime::parse_from_rfc2822(&date).context("unreadable date header")?;
    if (chrono::Utc::now() - sent.with_timezone(&chrono::Utc)).num_hours().abs() >= 12 {
        bail!("request is more than 12 hours old");
    }
    let mut lines = Vec::new();
    for name in &parsed.headers {
        if name == "(request-target)" {
            lines.push(format!("(request-target): {} {path_and_query}", method.to_lowercase()));
        } else {
            lines.push(format!("{name}: {}", header(name).with_context(|| format!("signed header {name} is missing"))?));
        }
    }
    let key = RsaPublicKey::from_public_key_pem(public_pem).context("sender's public key is unreadable")?;
    let signature = Signature::try_from(parsed.signature.as_slice()).context("malformed signature")?;
    VerifyingKey::<Sha256>::new(key)
        .verify(lines.join("\n").as_bytes(), &signature)
        .map_err(|_| anyhow!("signature does not verify"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_request_verifies_and_tampering_fails() {
        let private = generate_key().unwrap();
        let public = public_pem(&private).unwrap();
        let url = reqwest::Url::parse("https://example.test/users/a/inbox").unwrap();
        let body = br#"{"type":"Follow"}"#;
        let headers = sign_request(&private, "https://me.test/users/b#main-key", "POST", &url, Some(body)).unwrap();
        let get = |name: &str| headers.iter().find(|(k, _)| *k == name).map(|(_, v)| v.clone());
        let parsed = parse_signature_header(&get("signature").unwrap()).unwrap();
        assert_eq!(parsed.key_id, "https://me.test/users/b#main-key");
        verify_request(&parsed, &public, "POST", "/users/a/inbox", get, body).unwrap();
        assert!(verify_request(&parsed, &public, "POST", "/users/a/inbox", get, b"{}").is_err());
        assert!(verify_request(&parsed, &public, "POST", "/users/other/inbox", get, body).is_err());
        let other = public_pem(&generate_key().unwrap()).unwrap();
        assert!(verify_request(&parsed, &other, "POST", "/users/a/inbox", get, body).is_err());
    }

    #[test]
    fn reads_mastodon_style_pkcs1_keys() {
        use rsa::pkcs1::EncodeRsaPrivateKey;
        let key = RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap();
        let pkcs1 = key.to_pkcs1_pem(LineEnding::LF).unwrap();
        assert!(pkcs1.starts_with("-----BEGIN RSA PRIVATE KEY-----"));
        assert!(public_pem(&pkcs1).unwrap().starts_with("-----BEGIN PUBLIC KEY-----"));
    }
}
