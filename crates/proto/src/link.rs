//! Lien d'ami : tout ce qu'il faut pour devenir ami, en un seul lien.
//!
//! Il contient l'identité de l'appareil (sa clé publique), le nom affiché, un
//! jeton d'invitation et des indications pour joindre le PC. Le tout est chiffré
//! et scellé : le lien est illisible et toute modification le rend invalide.
//!
//! Ce qui le rend impossible à falsifier :
//! - la connexion est authentifiée par la clé contenue dans le lien : personne
//!   d'autre que son propriétaire ne peut répondre à sa place ;
//! - le jeton est un secret aléatoire de 128 bits que seule l'application qui
//!   a créé le lien connaît : un lien inventé est refusé ;
//! - le lien expire, peut être révoqué, et la demande d'ami doit être acceptée.

use std::net::SocketAddr;

use anyhow::{anyhow, bail, Result};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};

pub const PREFIX: &str = "tf://ami/";
const VERSION: u8 = 3;

/// Où joindre un appareil (indications : l'adresse est aussi retrouvée par sa clé).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct PeerAddr {
    /// Serveur relais de l'appareil (adresse web)
    pub relay: Option<String>,
    /// Adresses IP directes
    pub ips: Vec<SocketAddr>,
}

impl PeerAddr {
    pub fn is_valid(&self) -> bool {
        self.ips.len() <= 16 && self.relay.as_ref().is_none_or(|r| r.len() <= 256)
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct FriendLink {
    /// Clé publique de l'appareil qui invite (son identité)
    pub id: [u8; 32],
    /// Nom affiché de la personne qui invite
    pub name: String,
    /// Jeton d'invitation (secret)
    pub token: [u8; 16],
    pub addr: PeerAddr,
}

fn cipher() -> XChaCha20Poly1305 {
    use blake2::{Blake2s256, Digest};
    let k = Blake2s256::digest(b"transfert-fichier/lien-ami/v3");
    XChaCha20Poly1305::new(&k)
}

impl FriendLink {
    pub fn encode(&self) -> Result<String> {
        let plain = crate::encode(self)?;
        let nonce = crate::crypto::random_bytes::<24>();
        let ct = cipher()
            .encrypt(XNonce::from_slice(&nonce), Payload { msg: &plain, aad: &[VERSION] })
            .map_err(|_| anyhow!("chiffrement impossible"))?;
        let mut raw = vec![VERSION];
        raw.extend_from_slice(&nonce);
        raw.extend_from_slice(&ct);
        Ok(format!("{PREFIX}{}", crate::crypto::base32_encode(&raw)))
    }

    pub fn decode(link: &str) -> Result<FriendLink> {
        // Le lien peut être collé avec le message autour (« Voici mon lien : tf://ami/… . »,
        // <tf://ami/…> sur Discord) : on le retrouve dans le texte
        let start = link
            .to_ascii_lowercase()
            .find(PREFIX)
            .ok_or_else(|| anyhow!("ce n'est pas un lien d'ami DirectSend (il commence par {PREFIX})"))?;
        let body: String = link[start + PREFIX.len()..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
        let raw = crate::crypto::base32_decode(&body).ok_or_else(|| anyhow!("lien d'ami abîmé"))?;
        if raw.len() < 1 + 24 + 16 || raw[0] != VERSION {
            bail!("lien d'ami abîmé ou d'une ancienne version");
        }
        let plain = cipher()
            .decrypt(XNonce::from_slice(&raw[1..25]), Payload { msg: &raw[25..], aad: &[VERSION] })
            .map_err(|_| anyhow!("lien d'ami abîmé ou modifié"))?;
        let l: FriendLink = crate::decode(&plain)?;
        if l.name.is_empty() || l.name.len() > 64 || !l.addr.is_valid() {
            bail!("lien d'ami invalide");
        }
        Ok(l)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_tamper() {
        let l = FriendLink {
            id: [9; 32],
            name: "Alice".into(),
            token: [5; 16],
            addr: PeerAddr { relay: Some("https://relais.exemple/".into()), ips: vec!["203.0.113.5:4242".parse().unwrap()] },
        };
        let s = l.encode().unwrap();
        assert!(s.starts_with(PREFIX));
        assert!(!s.contains("203") && !s.to_lowercase().contains("alice"), "le lien ne doit rien laisser lire : {s}");
        assert_eq!(FriendLink::decode(&s).unwrap(), l);
        assert_eq!(FriendLink::decode(&format!("  {}/  ", s.to_lowercase())).unwrap(), l);
        // Collé avec le message autour
        assert_eq!(FriendLink::decode(&format!("Voici mon lien : {s}. À plus !")).unwrap(), l);
        assert_eq!(FriendLink::decode(&format!("<{s}>")).unwrap(), l);

        // Un seul caractère modifié : refusé
        let mut chars: Vec<char> = s.chars().collect();
        let i = chars.len() - 5;
        chars[i] = if chars[i] == 'A' { 'B' } else { 'A' };
        assert!(FriendLink::decode(&chars.into_iter().collect::<String>()).is_err());
        assert!(FriendLink::decode("tf://ami/ABCD").is_err());
        assert!(FriendLink::decode("https://exemple.fr").is_err());
    }

    fn sample() -> FriendLink {
        FriendLink { id: [1; 32], name: "Bob".into(), token: [2; 16], addr: PeerAddr::default() }
    }

    #[test]
    fn adresse_valide() {
        assert!(PeerAddr::default().is_valid());
        let ip: SocketAddr = "192.0.2.1:1".parse().unwrap();
        assert!(PeerAddr { relay: None, ips: vec![ip; 16] }.is_valid());
        assert!(!PeerAddr { relay: None, ips: vec![ip; 17] }.is_valid());
        assert!(PeerAddr { relay: Some("x".repeat(256)), ips: vec![] }.is_valid());
        assert!(!PeerAddr { relay: Some("x".repeat(257)), ips: vec![] }.is_valid());
    }

    #[test]
    fn deux_liens_differents_pour_la_meme_invitation() {
        let l = sample();
        let (a, b) = (l.encode().unwrap(), l.encode().unwrap());
        assert_ne!(a, b);
        assert_eq!(FriendLink::decode(&a).unwrap(), l);
        assert_eq!(FriendLink::decode(&b).unwrap(), l);
        assert_eq!(FriendLink::decode(&a.to_uppercase()).unwrap(), l);
    }

    #[test]
    fn liens_refuses() {
        let err = FriendLink::decode("bonjour").unwrap_err().to_string();
        assert!(err.contains(PREFIX), "{err}");
        assert!(FriendLink::decode("").is_err());
        assert!(FriendLink::decode(PREFIX).is_err());
        assert!(FriendLink::decode(&format!("{PREFIX}00000")).is_err());
        // Mauvaise version
        let s = sample().encode().unwrap();
        let mut raw = crate::crypto::base32_decode(&s[PREFIX.len()..]).unwrap();
        raw[0] = VERSION - 1;
        assert!(FriendLink::decode(&format!("{PREFIX}{}", crate::crypto::base32_encode(&raw))).is_err());
        // Tronqué
        assert!(FriendLink::decode(&s[..s.len() - 10]).is_err());
    }

    #[test]
    fn contenu_invalide_refuse() {
        for name in ["", &"n".repeat(65)] {
            let l = FriendLink { name: name.to_string(), ..sample() };
            assert!(FriendLink::decode(&l.encode().unwrap()).is_err(), "nom {:?}", name.len());
        }
        let l = FriendLink { name: "n".repeat(64), ..sample() };
        assert!(FriendLink::decode(&l.encode().unwrap()).is_ok());
        let ip: SocketAddr = "192.0.2.1:1".parse().unwrap();
        let l = FriendLink { addr: PeerAddr { relay: None, ips: vec![ip; 17] }, ..sample() };
        assert!(FriendLink::decode(&l.encode().unwrap()).is_err());
    }
}
