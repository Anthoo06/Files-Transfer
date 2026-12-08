//! Outils partagés : cryptographie locale (mot de passe, identité, empreintes)
//! et lien d'ami chiffré.
//!
//! Les échanges réseau passent directement d'un PC à l'autre (QUIC + TLS 1.3,
//! authentifiés par la clé de chaque appareil) : voir `tf-core`.

pub mod crypto;
pub mod link;

use anyhow::Result;

/// Taille maximale d'un message de contrôle sérialisé.
pub const MAX_MSG: usize = 64 * 1024;

pub fn encode<T: serde::Serialize>(v: &T) -> Result<Vec<u8>> {
    Ok(bincode::serialize(v)?)
}

pub fn decode<'a, T: serde::Deserialize<'a>>(b: &'a [u8]) -> Result<T> {
    decode_limit(b, MAX_MSG as u64)
}

/// Décode avec une limite de taille choisie (la mémoire réservée ne peut jamais la dépasser).
pub fn decode_limit<'a, T: serde::Deserialize<'a>>(b: &'a [u8], limit: u64) -> Result<T> {
    use bincode::Options;
    Ok(bincode::DefaultOptions::new().with_fixint_encoding().allow_trailing_bytes().with_limit(limit).deserialize(b)?)
}
