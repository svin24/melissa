//! VAPID (RFC 8292): this Melissa's P-256 key, made at first use, and the short-lived ES256
//! token that tells a push service which server sends.

use std::path::Path;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ring::{
    rand::SystemRandom,
    signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING},
};

use crate::PushError;

/// How long a token is valid (push services accept at most 24 hours).
pub const TOKEN_SECS: u64 = 12 * 3600;
const MAX_KEY_BYTES: u64 = 4096;

/// The signing key. Its private half lives only in the file (0600) and in memory.
pub struct Vapid {
    pair: EcdsaKeyPair,
    rng: SystemRandom,
}

impl std::fmt::Debug for Vapid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vapid")
            .field("public", &self.public_key())
            .finish_non_exhaustive()
    }
}

impl Vapid {
    /// Read the key at `path` (PKCS#8), or make one and save it there (0600) when there is
    /// none. A file that is there but not a key is an error, never replaced.
    pub fn load_or_create(path: &Path) -> Result<Self, PushError> {
        let rng = SystemRandom::new();
        let pkcs8 = match read_key(path)? {
            Some(bytes) => bytes,
            None => {
                let doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
                    .map_err(|_| PushError::Crypto("new VAPID key"))?;
                melissa_statefile::write_private(path, doc.as_ref())
                    .map_err(|e| PushError::Io(format!("saving the VAPID key: {}", e.kind())))?;
                doc.as_ref().to_vec()
            }
        };
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &pkcs8, &rng)
            .map_err(|_| PushError::Crypto("the VAPID key file is not a P-256 key"))?;
        Ok(Self { pair, rng })
    }

    /// The public key as the browser wants it (`applicationServerKey`): base64url, no padding.
    pub fn public_key(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.pair.public_key().as_ref())
    }

    /// The `Authorization` value for a request to `audience` (the endpoint's origin,
    /// `https://host`): `vapid t=<ES256 JWT>, k=<public key>`.
    pub fn authorization(
        &self,
        audience: &str,
        subject: &str,
        now: u64,
    ) -> Result<String, PushError> {
        let head = URL_SAFE_NO_PAD.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
        let claims = serde_json::json!({
            "aud": audience,
            "exp": now + TOKEN_SECS,
            "sub": subject,
        });
        let claims = URL_SAFE_NO_PAD.encode(claims.to_string());
        let input = format!("{head}.{claims}");
        let sig = self
            .pair
            .sign(&self.rng, input.as_bytes())
            .map_err(|_| PushError::Crypto("signing"))?;
        Ok(format!(
            "vapid t={input}.{}, k={}",
            URL_SAFE_NO_PAD.encode(sig.as_ref()),
            self.public_key()
        ))
    }
}

fn read_key(path: &Path) -> Result<Option<Vec<u8>>, PushError> {
    use std::io::Read;
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(PushError::Io(format!(
                "reading the VAPID key: {}",
                e.kind()
            )))
        }
    };
    let mut bytes = Vec::new();
    file.take(MAX_KEY_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|e| PushError::Io(format!("reading the VAPID key: {}", e.kind())))?;
    Ok(Some(bytes))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use ring::signature::{UnparsedPublicKey, ECDSA_P256_SHA256_FIXED};

    use super::*;

    #[test]
    fn the_key_is_made_once_kept_private_and_signs_tokens() {
        let dir = std::env::temp_dir().join(format!("melissa-vapid-{}", std::process::id()));
        let path = dir.join("push/vapid.pk8");
        let a = Vapid::load_or_create(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let b = Vapid::load_or_create(&path).unwrap();
        assert_eq!(
            a.public_key(),
            b.public_key(),
            "the same key after a restart"
        );
        assert_eq!(URL_SAFE_NO_PAD.decode(a.public_key()).unwrap().len(), 65);

        let auth = a
            .authorization("https://push.example.com", "https://example.com", 1000)
            .unwrap();
        let rest = auth.strip_prefix("vapid t=").unwrap();
        let (token, k) = rest.split_once(", k=").unwrap();
        assert_eq!(k, a.public_key());
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        let claims: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["aud"], "https://push.example.com");
        assert_eq!(claims["exp"], 1000 + TOKEN_SECS);
        assert_eq!(claims["sub"], "https://example.com");
        let public = URL_SAFE_NO_PAD.decode(k).unwrap();
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, public)
            .verify(
                format!("{}.{}", parts[0], parts[1]).as_bytes(),
                &URL_SAFE_NO_PAD.decode(parts[2]).unwrap(),
            )
            .expect("a valid ES256 signature");

        // A broken key file is an error, never replaced.
        std::fs::write(&path, b"junk").unwrap();
        assert!(Vapid::load_or_create(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"junk");
        std::fs::remove_dir_all(&dir).ok();
    }
}
