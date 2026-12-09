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
    #[test]
    fn base32_aller_retour() {
        for len in 0usize..48 {
            let bytes: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            let s = base32_encode(&bytes);
            assert_eq!(s.len(), (len * 8).div_ceil(5));
            assert!(s.bytes().all(|b| ALPHABET.contains(&b)));
            assert_eq!(base32_decode(&s).unwrap(), bytes, "longueur {len}");
        }
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(base32_decode(&base32_encode(&all)).unwrap(), all);
    }

    #[test]
    fn base32_saisie_tolerante() {
        let s = base32_encode(b"SendDirect");
        let messy = format!(" {}-{} ", s[..5].to_lowercase(), &s[5..]);
        assert_eq!(base32_decode(&messy).unwrap(), b"SendDirect");
        // Caractères ambigus absents de l'alphabet : refusés
        for bad in ["0", "O", "1", "I", "AB0C"] {
            assert!(base32_decode(bad).is_none(), "{bad}");
        }
        // Ponctuation ignorée
        assert_eq!(base32_decode("Z!Z"), base32_decode("ZZ"));
        assert_eq!(base32_decode("").unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn codes_normalises_et_groupes() {
        assert_eq!(normalize_code(" ab-cd ef_1 "), "ABCDEF1");
        assert_eq!(normalize_code("é-à"), "");
        assert_eq!(group("ABCDEFGH", 4, '-'), "ABCD-EFGH");
        assert_eq!(group("ABCDEFGHI", 4, '-'), "ABCD-EFGH-I");
        assert_eq!(group("ABC", 4, '-'), "ABC");
        assert_eq!(group("", 4, '-'), "");
        assert_eq!(group("12345", 1, ' '), "1 2 3 4 5");
    }

    #[test]
    fn hasard() {
        let c = random_code(40);
        assert_eq!(c.len(), 40);
        assert!(c.bytes().all(|b| ALPHABET.contains(&b)));
        assert_eq!(random_code(0), "");
        assert_ne!(random_bytes::<16>(), random_bytes::<16>());
        assert_ne!(random_code(20), random_code(20));
    }

    #[test]
    fn cle_de_32_octets() {
        assert_eq!(to32(&[3; 32]).unwrap(), [3; 32]);
        assert!(to32(&[3; 31]).is_err());
        assert!(to32(&[3; 33]).is_err());
        assert!(to32(&[]).is_err());
    }

    #[test]
    fn empreintes() {
        let (a, b) = ([1u8; 32], [2u8; 32]);
        assert_eq!(fingerprint(&a), fingerprint(&a));
        assert_ne!(fingerprint(&a), fingerprint(&b));
        assert!(fingerprint(&a).bytes().all(|c| ALPHABET.contains(&c)));
        // Un seul bit change tout
        let mut a2 = a;
        a2[31] ^= 1;
        assert_ne!(fingerprint(&a), fingerprint(&a2));
    }

    #[test]
    fn numero_de_securite_lisible() {
        let (a, b, c) = ([1u8; 32], [2u8; 32], [3u8; 32]);
        let n = safety_number(&a, &b);
        let groups: Vec<&str> = n.split(' ').collect();
        assert_eq!(groups.len(), 6);
        assert!(groups.iter().all(|g| g.len() == 5 && g.bytes().all(|d| d.is_ascii_digit())));
        assert_ne!(safety_number(&a, &b), safety_number(&a, &c));
        assert_eq!(safety_number(&c, &c), safety_number(&c, &c));
    }

    #[test]
    fn comparaison_constante() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(ct_eq(b"", b""));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
        assert!(!ct_eq(b"", b"a"));
    }

    #[test]
    fn hachage_a_cle() {
        let (k1, k2) = ([1u8; 32], [2u8; 32]);
        assert_eq!(keyed_hash(&k1, &[b"ab"]), keyed_hash(&k1, &[b"a", b"b"]));
        assert_ne!(keyed_hash(&k1, &[b"ab"]), keyed_hash(&k2, &[b"ab"]));
        assert_ne!(keyed_hash(&k1, &[b"ab"]), keyed_hash(&k1, &[b"ac"]));
        assert_ne!(keyed_hash(&k1, &[]), [0u8; 32]);
    }

    #[test]
    fn mot_de_passe_derive() {
        let salt = [4u8; 16];
        let (a1, e1) = derive_password("secret", &salt).unwrap();
        let (a2, e2) = derive_password("secret", &salt).unwrap();
        assert_eq!((a1, e1), (a2, e2), "même mot de passe, même sel : mêmes clés");
        let (_, e3) = derive_password("secret", &[5u8; 16]).unwrap();
        assert_ne!(e1, e3, "le sel change les clés");
        let (_, e4) = derive_password("Secret", &salt).unwrap();
        assert_ne!(e1, e4, "la casse compte");
        assert!(derive_password("", &salt).is_ok());
    }

    #[test]
    fn identite_scellee_robuste() {
        let key = [8u8; 32];
        let b1 = seal_identity(&key, "Alice", &[7; 32]).unwrap();
        let b2 = seal_identity(&key, "Alice", &[7; 32]).unwrap();
        assert_ne!(b1, b2, "nonce différent à chaque fois");
        assert_eq!(open_identity(&key, "ALICE", &b2).unwrap(), [7; 32]);
        // Un octet modifié, ou tronqué : refusé
        let mut bad = b1.clone();
        let last = bad.len() - 1;
        bad[last] ^= 1;
        assert!(open_identity(&key, "alice", &bad).is_err());
        assert!(open_identity(&key, "alice", &b1[..20]).is_err());
        assert!(open_identity(&key, "alice", &b1[..30]).is_err());
        assert!(open_identity(&key, "alice", &[]).is_err());
    }
}
