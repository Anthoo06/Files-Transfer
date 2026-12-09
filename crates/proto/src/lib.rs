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

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq)]
    struct Exemple {
        n: u64,
        texte: String,
        liste: Vec<u8>,
    }

    #[test]
    fn encodage_aller_retour() {
        let e = Exemple { n: 42, texte: "éàü 中文".into(), liste: vec![1, 2, 3] };
        let b = encode(&e).unwrap();
        assert_eq!(decode::<Exemple>(&b).unwrap(), e);
        // Octets en trop à la fin : tolérés
        let mut b2 = b.clone();
        b2.extend_from_slice(&[9, 9]);
        assert_eq!(decode::<Exemple>(&b2).unwrap(), e);
    }

    #[test]
    fn donnees_abimees_ou_trop_grandes() {
        let e = Exemple { n: 1, texte: "x".repeat(1000), liste: vec![] };
        let b = encode(&e).unwrap();
        assert!(decode::<Exemple>(&b[..b.len() / 2]).is_err());
        assert!(decode::<Exemple>(&[]).is_err());
        assert!(decode_limit::<Exemple>(&b, b.len() as u64).is_ok());
        // Texte annoncé plus long que les données reçues : refusé
        let mut short = b.clone();
        short.truncate(b.len() - 1);
        assert!(decode::<Exemple>(&short).is_err());
        let mut liar = vec![0u8; 8];
        liar.extend_from_slice(&1_000_000_000u64.to_le_bytes());
        liar.extend_from_slice(b"abc");
        assert!(decode::<Exemple>(&liar).is_err());
        // Longueur annoncée énorme : refusée sans réserver la mémoire
        let mut huge = vec![0u8; 8];
        huge.extend_from_slice(&u64::MAX.to_le_bytes());
        assert!(decode::<Exemple>(&huge).is_err());
    }
}
