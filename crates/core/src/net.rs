//! Réseau pair-à-pair : chaque application parle directement à celles de ses amis.
//!
//! Connexions QUIC chiffrées (TLS 1.3) et authentifiées par la clé de chaque
//! appareil (bibliothèque iroh). La connexion passe en direct quand c'est
//! possible (perçage de NAT) ; sinon elle transite par un relais qui ne voit que
//! des données chiffrées.
//!
//! Protocole : le premier flux bidirectionnel de la connexion est le flux de
//! contrôle (messages [`Msg`] préfixés par leur longueur). Chaque transfert de
//! fichier utilise ensuite son propre flux unidirectionnel, ouvert seulement
//! après l'acceptation du destinataire.

use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use iroh::endpoint::presets;
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, RelayUrl, SecretKey, TransportAddr};
use proto::link::PeerAddr;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Identifiant du protocole de l'application (négocié à la connexion).
/// Version 4 : dossiers et vérification de bout en bout.
pub const ALPN: &[u8] = b"transfert-fichier/4";
/// Taille maximale d'un nom de fichier ou d'un nom affiché transmis.
pub const MAX_NAME: usize = 255;
/// Délai pour la poignée de main applicative.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    /// Premier message d'un ami (ou d'un ami en attente de confirmation)
    Hello { name: String, addr: PeerAddr },
    /// Premier message de quelqu'un qui a reçu notre lien d'ami
    FriendRequest { token: [u8; 16], name: String, addr: PeerAddr },
    /// Réponse : vous êtes ami, la connexion reste ouverte
    Welcome { name: String, addr: PeerAddr },
    /// Réponse : demande enregistrée, en attente d'acceptation
    Pending,
    /// Réponse : demande refusée, ou amitié retirée
    Declined,
    /// Réponse : lien d'ami invalide, expiré ou révoqué
    Invalid,
    /// L'ami nous retire de sa liste
    Removed,
    /// Proposition d'envoi : rien n'est transmis avant `Accept`.
    /// `folder` : nombre de fichiers et de dossiers si c'est un dossier.
    /// `manifest` : empreinte BLAKE3 de la liste des fichiers envoyée avec les données
    /// (`manifest_len` octets) ; la liste reçue doit lui correspondre exactement.
    Offer { id: u64, name: String, size: u64, resume: bool, folder: Option<(u64, u64)>, manifest: [u8; 32], manifest_len: u32 },
    /// Pause (`paused`) ou fin de la pause demandée par l'un des deux
    Pause { id: u64, paused: bool },
    /// Acceptation : envoyer à partir de `offset`
    Accept { id: u64, offset: u64 },
    Decline { id: u64 },
    Cancel { id: u64 },
    /// Fichier entièrement reçu, vérifié et enregistré
    Done { id: u64 },
    /// Échec côté destinataire (vérification de bout en bout, disque…)
    Failed { id: u64, reason: String },
}

/// En-tête d'un flux de données : identifiant du transfert et position de départ.
pub const DATA_HEADER: usize = 16;

pub fn data_header(id: u64, offset: u64) -> [u8; DATA_HEADER] {
    let mut h = [0u8; DATA_HEADER];
    h[..8].copy_from_slice(&id.to_be_bytes());
    h[8..].copy_from_slice(&offset.to_be_bytes());
    h
}

pub fn parse_header(h: &[u8; DATA_HEADER]) -> (u64, u64) {
    (u64::from_be_bytes(h[..8].try_into().unwrap()), u64::from_be_bytes(h[8..].try_into().unwrap()))
}

pub async fn write_msg<W: AsyncWrite + Unpin>(w: &mut W, m: &Msg) -> Result<()> {
    let b = proto::encode(m)?;
    if b.len() > proto::MAX_MSG {
        bail!("message trop long");
    }
    w.write_all(&(b.len() as u32).to_be_bytes()).await?;
    w.write_all(&b).await?;
    Ok(())
}

pub async fn read_msg<R: AsyncRead + Unpin>(r: &mut R) -> Result<Msg> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).await?;
    let len = u32::from_be_bytes(len) as usize;
    if len > proto::MAX_MSG {
        bail!("message trop long");
    }
    let mut b = vec![0u8; len];
    r.read_exact(&mut b).await?;
    let mut m: Msg = proto::decode(&b)?;
    if !valid(&m) {
        bail!("message invalide");
    }
    // Noms de personnes : toujours nettoyés avant d'être utilisés ou affichés
    match &mut m {
        Msg::Hello { name, .. } | Msg::FriendRequest { name, .. } | Msg::Welcome { name, .. } => *name = clean_name(name),
        Msg::Failed { reason, .. } => *reason = reason.chars().filter(|c| !is_hidden_char(*c)).take(200).collect(),
        _ => {}
    }
    Ok(m)
}

fn valid(m: &Msg) -> bool {
    match m {
        Msg::Hello { name, addr } | Msg::FriendRequest { name, addr, .. } | Msg::Welcome { name, addr } => {
            name.len() <= MAX_NAME && !clean_name(name).is_empty() && addr.is_valid()
        }
        Msg::Offer { name, manifest_len, .. } => !name.is_empty() && name.len() <= MAX_NAME && (*manifest_len as usize) <= crate::files::MAX_MANIFEST,
        Msg::Failed { reason, .. } => reason.len() <= 300,
        _ => true,
    }
}

/// Caractère invisible ou de mise en forme (contrôle, inversion de sens d'écriture,
/// espace de largeur nulle…) : peut servir à déguiser un nom.
pub fn is_hidden_char(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}' | '\u{180E}' | '\u{3164}' | '\u{FEFF}' | '\u{FFA0}')
        || ('\u{200B}'..='\u{200F}').contains(&c)
        || ('\u{2028}'..='\u{202E}').contains(&c)
        || ('\u{2060}'..='\u{206F}').contains(&c)
        || ('\u{FFF0}'..='\u{FFFB}').contains(&c)
        || ('\u{E0000}'..='\u{E0FFF}').contains(&c)
}

/// Nom affiché d'une personne : sans caractère invisible, espaces réduits, 32 caractères au plus.
pub fn clean_name(raw: &str) -> String {
    let visible: String = raw.chars().map(|c| if is_hidden_char(c) { ' ' } else { c }).collect();
    visible.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(32).collect()
}

/// Forme « squelette » d'un nom : deux noms qui se ressemblent à l'œil
/// (casse, accents, lettres cyrilliques ou grecques identiques aux latines,
/// 0/O, 1/l/I, « rn »/« m », espaces et tirets) ont le même squelette.
pub fn skeleton(name: &str) -> String {
    let mut s = String::with_capacity(name.len());
    for c in name.chars().flat_map(char::to_lowercase) {
        // Pleine largeur (ＬＵＣＡＳ) vers ASCII
        let c = if ('\u{FF01}'..='\u{FF5E}').contains(&c) { char::from_u32(c as u32 - 0xFEE0).unwrap_or(c) } else { c };
        let mapped: &str = match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ą' | 'а' | 'α' | '@' | '4' => "a",
            'ç' | 'ć' | 'č' | 'с' | 'ϲ' => "c",
            'ď' | 'đ' | 'ԁ' => "d",
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ę' | 'ě' | 'е' | 'ё' | 'ε' | '3' => "e",
            'ğ' | 'ģ' => "g",
            'һ' => "h",
            'i' | 'ì' | 'í' | 'î' | 'ï' | 'ī' | 'ı' | 'і' | 'ї' | 'ι' | '1' | '!' | '|' | 'ł' | 'ӏ' | 'l' => "l",
            'ј' => "j",
            'κ' | 'к' => "k",
            'ñ' | 'ń' | 'ň' | 'η' => "n",
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'о' | 'ο' | 'σ' | '0' => "o",
            'р' | 'ρ' => "p",
            'ř' | 'г' => "r",
            'ś' | 'š' | 'ş' | 'ѕ' | '5' | '$' => "s",
            'ť' | 'т' | 'τ' | '7' => "t",
            'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'υ' | 'μ' => "u",
            'ν' | 'ѵ' => "v",
            'ω' | 'ш' => "w",
            'х' | 'χ' => "x",
            'ý' | 'ÿ' | 'у' | 'γ' => "y",
            'ź' | 'ż' | 'ž' | '2' => "z",
            'œ' => "oe",
            'æ' => "ae",
            'ß' => "ss",
            'b' | 'ь' | 'в' | 'β' | '6' | '8' => "b",
            '9' | 'q' => "q",
            c if c.is_alphanumeric() => {
                s.push(c);
                continue;
            }
            // Espaces, tirets, points, soulignés… ignorés
            _ => continue,
        };
        s.push_str(mapped);
    }
    // Nom sans lettre ni chiffre (émojis, symboles) : comparé tel quel, sinon tous
    // ces noms auraient le même squelette vide et seraient signalés comme proches
    if s.is_empty() {
        return name.split_whitespace().collect::<String>().to_lowercase();
    }
    // Groupes de lettres qui imitent une autre lettre (i, I et l sont déjà confondus)
    s.replace("rn", "m").replace("vv", "w").replace("cl", "d")
}

pub fn id_hex(id: &EndpointId) -> String {
    hex::encode(id.as_bytes())
}

pub fn parse_id(s: &str) -> Result<EndpointId> {
    let b: [u8; 32] = hex::decode(s)?.try_into().map_err(|_| anyhow!("identifiant invalide"))?;
    Ok(EndpointId::from_bytes(&b)?)
}

pub fn to_peer_addr(a: &EndpointAddr) -> PeerAddr {
    PeerAddr { relay: a.relay_urls().next().map(|u| u.to_string()), ips: a.ip_addrs().copied().take(16).collect() }
}

pub fn endpoint_addr(id: EndpointId, a: &PeerAddr) -> EndpointAddr {
    let relay = a.relay.as_deref().and_then(|r| r.parse::<RelayUrl>().ok()).map(TransportAddr::Relay);
    EndpointAddr::from_parts(id, a.ips.iter().copied().map(TransportAddr::Ip).chain(relay))
}

/// Ouvre le point d'accès réseau de l'appareil, si possible sur le même port
/// que la dernière fois (`port`, 0 = au hasard) : les amis le retrouvent plus vite.
/// `local_only` : sans relais ni annuaire (tests, réseau local).
pub async fn bind(secret: SecretKey, local_only: bool, port: u16) -> Result<Endpoint> {
    let builder = || {
        let b = if local_only {
            Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled)
        } else {
            Endpoint::builder(presets::N0)
        };
        b.secret_key(secret.clone()).alpns(vec![ALPN.to_vec()])
    };
    if port != 0 {
        let addr = std::net::SocketAddr::from(([0, 0, 0, 0], port));
        if let Ok(b) = builder().bind_addr(addr) {
            if let Ok(ep) = b.bind().await {
                return Ok(ep);
            }
        }
    }
    builder().bind().await.map_err(|e| anyhow!("impossible d'ouvrir la connexion réseau : {e}"))
}

/// Port IPv4 sur lequel l'appareil écoute.
pub fn bound_port(ep: &Endpoint) -> u16 {
    ep.bound_sockets().iter().find(|a| a.is_ipv4()).map(|a| a.port()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noms_nettoyes() {
        assert_eq!(clean_name("  Lucas  "), "Lucas");
        assert_eq!(clean_name("bo\u{202E}b"), "bo b");
        assert_eq!(clean_name("a\u{200B}\u{200B}b\nc"), "a b c");
        assert_eq!(clean_name("\u{2066}\u{FEFF}"), "");
        assert_eq!(clean_name(&"x".repeat(80)).chars().count(), 32);
    }

    #[test]
    fn noms_qui_se_ressemblent() {
        let same = |a: &str, b: &str| skeleton(a) == skeleton(b);
        assert!(same("Lucas", "lucas"));
        assert!(same("Lucas", "Lucаs")); // « а » cyrillique
        assert!(same("Lucas", "Lu cas"));
        assert!(same("Lucas", "1ucas"));
        assert!(same("Lucas", "Ｌｕｃａｓ"));
        assert!(same("Élodie", "elodie"));
        assert!(same("Emma", "Ernma"));
        assert!(same("Bob", "B0b"));
        assert!(same("Paul", "PauI")); // I majuscule pour l
        assert!(same("léa_02", "Lea-O2"));
        assert!(!same("Lucas", "Lucie"));
        assert!(!same("Tom", "Tim"));
        assert!(!same("Anna", "Hanna"));
        assert!(!same("😀", "🎉"), "deux noms en émojis différents ne se ressemblent pas");
        assert!(same("😀", " 😀 "));
    }
}