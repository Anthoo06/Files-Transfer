//! Outils cryptographiques : dérivation du mot de passe, clé d'identité chiffrée,
//! empreintes et numéros de sécurité.

use anyhow::{anyhow, Result};
use argon2::{Algorithm, Argon2, Params, Version};
use blake2::digest::{KeyInit, Mac};
use blake2::{Blake2s256, Blake2sMac256, Digest};
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand::{rngs::OsRng, Rng, RngCore};

/// Alphabet sans caractères ambigus (pas de 0/O, 1/I).
const ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    OsRng.fill_bytes(&mut b);
    b
}

pub fn random_code(len: usize) -> String {
    (0..len).map(|_| ALPHABET[OsRng.gen_range(0..32)] as char).collect()
}

pub fn to32(b: &[u8]) -> Result<[u8; 32]> {
    b.try_into().map_err(|_| anyhow!("clé de taille invalide"))
}

pub fn base32_encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for &b in bytes {
        acc = (acc << 8) | b as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((acc >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((acc << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// Décode le base32 de l'application (insensible à la casse, ignore tirets et espaces).
pub fn base32_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in normalize_code(s).bytes() {
        let v = ALPHABET.iter().position(|&a| a == c)? as u32;
        acc = (acc << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}
/// Normalise un code saisi (majuscules, sans tirets ni espaces).
pub fn normalize_code(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_uppercase()).collect()
}

/// Ajoute des séparateurs tous les `n` caractères pour la lisibilité.
pub fn group(s: &str, n: usize, sep: char) -> String {
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && i % n == 0 {
            out.push(sep);
        }
        out.push(c);
    }
    out
}

/// Empreinte courte d'une clé publique (16 caractères, 80 bits).
pub fn fingerprint(public: &[u8; 32]) -> String {
    let mut h = Blake2s256::new();
    h.update(b"tf-empreinte-v1");
    h.update(public);
    base32_encode(&h.finalize()[..10])
}

/// Numéro de sécurité commun à deux amis : identique des deux côtés,
/// à comparer de vive voix pour exclure toute interception.
pub fn safety_number(a: &[u8; 32], b: &[u8; 32]) -> String {
    let (x, y) = if a <= b { (a, b) } else { (b, a) };
    let mut h = Blake2s256::new();
    h.update(b"tf-securite-v1");
    h.update(x);
    h.update(y);
    let d = h.finalize();
    d.chunks(5)
        .take(6)
        .map(|c| {
            let mut v = 0u64;
            for &b in c {
                v = (v << 8) | b as u64;
            }
            format!("{:05}", v % 100_000)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Comparaison en temps constant.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Hachage à clé (BLAKE2s-MAC).
pub fn keyed_hash(key: &[u8; 32], parts: &[&[u8]]) -> [u8; 32] {
    let mut m = <Blake2sMac256 as KeyInit>::new_from_slice(key).expect("clé 32 octets");
    for p in parts {
        Mac::update(&mut m, p);
    }
    m.finalize().into_bytes().into()
}

/// Dérive du mot de passe (Argon2id) deux clés indépendantes. Seule `enc` sert :
/// elle ne quitte jamais le PC et chiffre la clé d'identité privée.
pub fn derive_password(password: &str, salt: &[u8; 16]) -> Result<([u8; 32], [u8; 32])> {
    let params = Params::new(64 * 1024, 3, 1, Some(64)).map_err(|e| anyhow!("{e}"))?;
    let mut out = [0u8; 64];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), salt, &mut out)
        .map_err(|e| anyhow!("{e}"))?;
    let auth = to32(&out[..32])?;
    let enc = to32(&out[32..])?;
    out.fill(0);
    Ok((auth, enc))
}

fn aad(user: &str) -> Vec<u8> {
    [b"tf-identite-v1:".as_slice(), user.to_lowercase().as_bytes()].concat()
}

/// Chiffre la clé d'identité privée (XChaCha20-Poly1305).
pub fn seal_identity(enc_key: &[u8; 32], user: &str, secret: &[u8; 32]) -> Result<Vec<u8>> {
    let cipher = XChaCha20Poly1305::new(enc_key.into());
    let nonce = random_bytes::<24>();
    let ct = cipher
        .encrypt(XNonce::from_slice(&nonce), Payload { msg: secret, aad: &aad(user) })
        .map_err(|_| anyhow!("chiffrement impossible"))?;
    Ok([nonce.as_slice(), &ct].concat())
}

pub fn open_identity(enc_key: &[u8; 32], user: &str, blob: &[u8]) -> Result<[u8; 32]> {
    if blob.len() < 24 {
        return Err(anyhow!("clé d'identité corrompue"));
    }
    let cipher = XChaCha20Poly1305::new(enc_key.into());
    let pt = cipher
        .decrypt(XNonce::from_slice(&blob[..24]), Payload { msg: &blob[24..], aad: &aad(user) })
        .map_err(|_| anyhow!("impossible de déchiffrer la clé d'identité"))?;
    to32(&pt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_roundtrip() {
        let (auth, enc) = derive_password("motdepasse", &[1; 16]).unwrap();
        assert_ne!(auth, enc);
        let blob = seal_identity(&enc, "Alice", &[7; 32]).unwrap();
        assert_eq!(open_identity(&enc, "alice", &blob).unwrap(), [7; 32]);
        assert!(open_identity(&enc, "bob", &blob).is_err());
        let (_, enc2) = derive_password("autre", &[1; 16]).unwrap();
        assert!(open_identity(&enc2, "alice", &blob).is_err());
    }

    #[test]
    fn safety_number_symmetric() {
        let a = [1u8; 32];
        let b = [2u8; 32];
        assert_eq!(safety_number(&a, &b), safety_number(&b, &a));
        assert_eq!(fingerprint(&a).len(), 16);
    }
}
