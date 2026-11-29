//! Stockage chiffré du compte Microsoft (équivalent de `safeStorage` d'Electron).
//!
//! Windows / macOS : le fichier `<nom>.sec` est chiffré en AES-256-GCM ; la clé vit dans le
//! trousseau du système (Gestionnaire d'identification Windows / Keychain), jamais sur le disque.
//! Linux, ou trousseau indisponible : repli sur `<nom>.json` en clair, droits 0600 (comme avant).
use aes_gcm::aead::{Aead, AeadCore, KeyInit, OsRng};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use anyhow::{anyhow, bail, Result};
use std::fs;
use std::path::PathBuf;

use crate::paths;

const MAGIC: &[u8; 3] = b"VB1";

pub fn encrypt(key: &[u8; 32], plain: &[u8]) -> Result<Vec<u8>> {
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key));
    let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
    let ct = cipher.encrypt(&nonce, plain).map_err(|_| anyhow!("chiffrement impossible"))?;
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

pub fn decrypt(key: &[u8; 32], blob: &[u8]) -> Result<Vec<u8>> {
    if blob.len() < 3 + 12 + 16 || &blob[..3] != MAGIC {
        bail!("format chiffré inconnu");
    }
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key));
    cipher
        .decrypt(Nonce::from_slice(&blob[3..15]), &blob[15..])
        .map_err(|_| anyhow!("déchiffrement impossible (clé différente ?)"))
}

#[cfg(any(windows, target_os = "macos"))]
fn system_key(create: bool) -> Option<[u8; 32]> {
    let entry = keyring::Entry::new("VibeLauncher", "account-key").ok()?;
    match entry.get_password() {
        Ok(hexkey) => hex::decode(hexkey).ok()?.try_into().ok(),
        Err(keyring::Error::NoEntry) if create => {
            let k: [u8; 32] = Aes256Gcm::generate_key(OsRng).into();
            entry.set_password(&hex::encode(k)).ok()?;
            Some(k)
        }
        Err(_) => None,
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn system_key(_create: bool) -> Option<[u8; 32]> {
    None
}

fn path(name: &str, ext: &str) -> PathBuf {
    paths::user_data_dir().join(format!("{name}.{ext}"))
}

fn write_private(p: &PathBuf, data: &[u8]) -> Result<()> {
    if let Some(d) = p.parent() {
        fs::create_dir_all(d)?;
    }
    fs::write(p, data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Renvoie `true` si le contenu a pu être chiffré.
pub fn save(name: &str, json: &str) -> Result<bool> {
    if let Some(key) = system_key(true) {
        write_private(&path(name, "sec"), &encrypt(&key, json.as_bytes())?)?;
        let _ = fs::remove_file(path(name, "json")); // plus de copie en clair
        return Ok(true);
    }
    write_private(&path(name, "json"), json.as_bytes())?;
    Ok(false)
}

pub fn load(name: &str) -> Option<String> {
    if let (Ok(blob), Some(key)) = (fs::read(path(name, "sec")), system_key(false)) {
        if let Ok(plain) = decrypt(&key, &blob) {
            return String::from_utf8(plain).ok();
        }
    }
    // Ancien format : JSON en clair, ou base64 (repli de safeStorage dans la v2 Electron).
    let raw = fs::read_to_string(path(name, "json")).ok()?;
    if raw.trim_start().starts_with('{') {
        return Some(raw);
    }
    decode_base64(raw.trim()).and_then(|b| String::from_utf8(b).ok())
}

pub fn delete(name: &str) {
    for ext in ["sec", "enc", "json"] {
        let _ = fs::remove_file(path(name, ext));
    }
}

fn decode_base64(s: &str) -> Option<Vec<u8>> {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = vec![];
    let (mut buf, mut bits) = (0u32, 0u32);
    for c in s.bytes().filter(|c| *c != b'=' && !c.is_ascii_whitespace()) {
        let v = T.iter().position(|t| *t == c)? as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aller_retour() {
        let key = [7u8; 32];
        let blob = encrypt(&key, b"{\"name\":\"Steve\"}").unwrap();
        assert!(!blob.windows(5).any(|w| w == b"Steve"));
        assert_eq!(decrypt(&key, &blob).unwrap(), b"{\"name\":\"Steve\"}");
        assert!(decrypt(&[8u8; 32], &blob).is_err());
        let mut abime = blob.clone();
        *abime.last_mut().unwrap() ^= 1;
        assert!(decrypt(&key, &abime).is_err());
    }

    #[test]
    fn base64_ancien_format() {
        assert_eq!(decode_base64("eyJhIjoxfQ==").unwrap(), b"{\"a\":1}");
    }
}
