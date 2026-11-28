//! Web Push payload encryption (RFC 8291) in the `aes128gcm` content coding (RFC 8188): one
//! record, a fresh P-256 key and salt per message.
//!
//! The key schedule ([`derive`]) and the record ([`seal`]) are pure functions of their inputs,
//! so they are tested against RFC 8291 Appendix A; [`encrypt`] adds the fresh sender key, the
//! ECDH with the browser's key and the random salt.

use ring::{
    aead, agreement,
    hmac::{self, HMAC_SHA256},
    rand::{SecureRandom, SystemRandom},
};

use crate::PushError;

/// The record size written into the header (RFC 8188); one record holds the whole message.
pub const RECORD_SIZE: u32 = 4096;
/// The largest plaintext that fits one record (delimiter and tag included).
pub const MAX_PLAINTEXT: usize = RECORD_SIZE as usize - 1 - 16;
/// An uncompressed P-256 point.
const PUBLIC_LEN: usize = 65;

/// HKDF-Extract (RFC 5869) with SHA-256.
fn extract(salt: &[u8], ikm: &[u8]) -> [u8; 32] {
    let tag = hmac::sign(&hmac::Key::new(HMAC_SHA256, salt), ikm);
    let mut out = [0u8; 32];
    out.copy_from_slice(tag.as_ref());
    out
}

/// HKDF-Expand with SHA-256 for at most 32 bytes (one block).
fn expand(prk: &[u8; 32], info: &[u8], len: usize) -> Vec<u8> {
    let mut ctx = hmac::Context::with_key(&hmac::Key::new(HMAC_SHA256, prk));
    ctx.update(info);
    ctx.update(&[1]);
    ctx.sign().as_ref()[..len.min(32)].to_vec()
}

/// The content encryption key and nonce, with the intermediate values RFC 8291 lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keys {
    pub prk_key: [u8; 32],
    pub ikm: Vec<u8>,
    pub prk: [u8; 32],
    pub cek: Vec<u8>,
    pub nonce: Vec<u8>,
}

/// RFC 8291 section 3.4: from the ECDH secret, the subscription's auth secret, both public
/// keys and the salt to the content encryption key and nonce.
pub fn derive(
    ecdh_secret: &[u8],
    auth_secret: &[u8],
    ua_public: &[u8],
    as_public: &[u8],
    salt: &[u8],
) -> Keys {
    let prk_key = extract(auth_secret, ecdh_secret);
    let mut key_info = b"WebPush: info\0".to_vec();
    key_info.extend_from_slice(ua_public);
    key_info.extend_from_slice(as_public);
    let ikm = expand(&prk_key, &key_info, 32);
    let prk = extract(salt, &ikm);
    let cek = expand(&prk, b"Content-Encoding: aes128gcm\0", 16);
    let nonce = expand(&prk, b"Content-Encoding: nonce\0", 12);
    Keys {
        prk_key,
        ikm,
        prk,
        cek,
        nonce,
    }
}

/// The RFC 8188 header: salt, record size, the sender's public key as key id.
pub fn header(salt: &[u8; 16], as_public: &[u8]) -> Vec<u8> {
    let mut h = Vec::with_capacity(16 + 4 + 1 + as_public.len());
    h.extend_from_slice(salt);
    h.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    // A P-256 point is 65 bytes: fits the one-byte length.
    h.push(as_public.len() as u8);
    h.extend_from_slice(as_public);
    h
}

/// The one (last) record: plaintext, the 0x02 delimiter, sealed with AES-128-GCM.
pub fn seal(keys: &Keys, plaintext: &[u8]) -> Result<Vec<u8>, PushError> {
    if plaintext.len() > MAX_PLAINTEXT {
        return Err(PushError::TooLarge);
    }
    let key = aead::UnboundKey::new(&aead::AES_128_GCM, &keys.cek)
        .map_err(|_| PushError::Crypto("content key"))?;
    let key = aead::LessSafeKey::new(key);
    let nonce = aead::Nonce::try_assume_unique_for_key(&keys.nonce)
        .map_err(|_| PushError::Crypto("nonce"))?;
    let mut buf = plaintext.to_vec();
    buf.push(2);
    key.seal_in_place_append_tag(nonce, aead::Aad::empty(), &mut buf)
        .map_err(|_| PushError::Crypto("seal"))?;
    Ok(buf)
}

/// The whole message body for a subscription (`ua_public`: its `p256dh`, `auth_secret`: its
/// `auth`): a fresh sender key and salt, ECDH, [`derive`], [`header`] + [`seal`].
pub fn encrypt(
    ua_public: &[u8],
    auth_secret: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, PushError> {
    if ua_public.len() != PUBLIC_LEN || ua_public[0] != 4 || auth_secret.len() != 16 {
        return Err(PushError::BadSubscription("keys"));
    }
    let rng = SystemRandom::new();
    let mut salt = [0u8; 16];
    rng.fill(&mut salt)
        .map_err(|_| PushError::Crypto("random"))?;
    let mine = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng)
        .map_err(|_| PushError::Crypto("key"))?;
    let as_public = mine
        .compute_public_key()
        .map_err(|_| PushError::Crypto("key"))?
        .as_ref()
        .to_vec();
    let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, ua_public);
    let secret = agreement::agree_ephemeral(mine, &peer, |s| s.to_vec())
        .map_err(|_| PushError::BadSubscription("p256dh"))?;
    let keys = derive(&secret, auth_secret, ua_public, &as_public, &salt);
    let mut out = header(&salt, &as_public);
    out.extend_from_slice(&seal(&keys, plaintext)?);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

    use super::*;

    fn b(s: &str) -> Vec<u8> {
        URL_SAFE_NO_PAD.decode(s).unwrap()
    }

    // RFC 8291, Appendix A.
    const PLAINTEXT: &str = "V2hlbiBJIGdyb3cgdXAsIEkgd2FudCB0byBiZSBhIHdhdGVybWVsb24";
    const AS_PUBLIC: &str =
        "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8";
    const UA_PUBLIC: &str =
        "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4";
    const SALT: &str = "DGv6ra1nlYgDCS1FRnbzlw";
    const AUTH: &str = "BTBZMqHH6r4Tts7J_aSIgg";
    const ECDH: &str = "kyrL1jIIOHEzg3sM2ZWRHDRB62YACZhhSlknJ672kSs";
    const PRK_KEY: &str = "Snr3JMxaHVDXHWJn5wdC52WjpCtd2EIEGBykDcZW32k";
    const IKM: &str = "S4lYMb_L0FxCeq0WhDx813KgSYqU26kOyzWUdsXYyrg";
    const PRK: &str = "09_eUZGrsvxChDCGRCdkLiDXrReGOEVeSCdCcPBSJSc";
    const CEK: &str = "oIhVW04MRdy2XN9CiKLxTg";
    const NONCE: &str = "4h_95klXJ5E_qnoN";
    const HEADER: &str = "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8";
    const CIPHERTEXT: &str =
        "8pfeW0KbunFT06SuDKoJH9Ql87S1QUrdirN6GcG7sFz1y1sqLgVi1VhjVkHsUoEsbI_0LpXMuGvnzQ";

    #[test]
    fn the_rfc_8291_example_comes_out_byte_for_byte() {
        let keys = derive(&b(ECDH), &b(AUTH), &b(UA_PUBLIC), &b(AS_PUBLIC), &b(SALT));
        assert_eq!(keys.prk_key.to_vec(), b(PRK_KEY));
        assert_eq!(keys.ikm, b(IKM));
        assert_eq!(keys.prk.to_vec(), b(PRK));
        assert_eq!(keys.cek, b(CEK));
        assert_eq!(keys.nonce, b(NONCE));
        let salt: [u8; 16] = b(SALT).try_into().unwrap();
        assert_eq!(header(&salt, &b(AS_PUBLIC)), b(HEADER));
        assert_eq!(seal(&keys, &b(PLAINTEXT)).unwrap(), b(CIPHERTEXT));
    }

    /// The browser's side: read the header, ECDH with its own key, open the record.
    fn decrypt(
        ua: agreement::EphemeralPrivateKey,
        ua_public: &[u8],
        auth: &[u8],
        body: &[u8],
    ) -> Vec<u8> {
        let salt = &body[..16];
        assert_eq!(&body[16..20], &RECORD_SIZE.to_be_bytes());
        let idlen = body[20] as usize;
        let as_public = &body[21..21 + idlen];
        let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, as_public);
        let secret = agreement::agree_ephemeral(ua, &peer, |s| s.to_vec()).unwrap();
        let keys = derive(&secret, auth, ua_public, as_public, salt);
        let key =
            aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM, &keys.cek).unwrap());
        let nonce = aead::Nonce::try_assume_unique_for_key(&keys.nonce).unwrap();
        let mut rec = body[21 + idlen..].to_vec();
        let plain = key
            .open_in_place(nonce, aead::Aad::empty(), &mut rec)
            .unwrap();
        assert_eq!(plain.last(), Some(&2), "last record delimiter");
        plain[..plain.len() - 1].to_vec()
    }

    #[test]
    fn a_browser_can_read_what_is_sent() {
        let rng = SystemRandom::new();
        let ua = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng).unwrap();
        let ua_public = ua.compute_public_key().unwrap().as_ref().to_vec();
        let mut auth = [0u8; 16];
        rng.fill(&mut auth).unwrap();
        let msg = br#"{"title":"Photos stopped","body":"It didn't start again."}"#;
        let body = encrypt(&ua_public, &auth, msg).unwrap();
        assert_eq!(decrypt(ua, &ua_public, &auth, &body), msg);
        // Fresh salt and key every time.
        let again = encrypt(&ua_public, &auth, msg).unwrap();
        assert_ne!(body[..86], again[..86]);
    }

    #[test]
    fn bad_keys_and_big_messages_are_refused() {
        assert!(matches!(
            encrypt(&[4; 10], &[0; 16], b"x"),
            Err(PushError::BadSubscription(_))
        ));
        assert!(matches!(
            encrypt(&b(UA_PUBLIC), &[0; 5], b"x"),
            Err(PushError::BadSubscription(_))
        ));
        // A point not on the curve.
        let mut bad = vec![4u8];
        bad.extend_from_slice(&[1u8; 64]);
        assert!(encrypt(&bad, &[0; 16], b"x").is_err());
        assert!(matches!(
            encrypt(&b(UA_PUBLIC), &[0; 16], &vec![b'a'; MAX_PLAINTEXT + 1]),
            Err(PushError::TooLarge)
        ));
    }
}
