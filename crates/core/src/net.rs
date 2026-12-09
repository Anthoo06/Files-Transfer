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

/// Statut de l'ami (en ligne, absent…) : transmis comme une pause d'un transfert
/// réservé (`Pause { id: PRESENCE_BASE + code }`). Une version plus ancienne ne
/// connaît pas ce transfert et ignore simplement le message, alors qu'un nouveau
/// type de message couperait sa connexion. Les transferts n'utilisent jamais ces
/// identifiants.
pub const PRESENCE_BASE: u64 = u64::MAX - 15;

/// Texte (ou lien) envoyé à un ami : transmis comme l'échec d'un transfert réservé
/// (`Failed { id: TEXT_ID, reason: texte }`), ignoré lui aussi par une version plus
/// ancienne.
pub const TEXT_ID: u64 = PRESENCE_BASE - 1;
/// Identifiants réservés (statut, texte) : jamais utilisés par un transfert.
pub const RESERVED_BASE: u64 = PRESENCE_BASE - 16;
/// Longueur maximale de la description d'un message (octets).
pub const MAX_TEXT: usize = 8 * 1024;
/// Longueur maximale du titre d'un message (octets).
pub const MAX_TITLE: usize = 200;
/// Pièces jointes au plus par message.
pub const MAX_ITEMS: usize = 100;
/// Morceau de message : caractères hexadécimaux par morceau (le texte d'un `Failed`
/// est limité à 200 caractères à la lecture, et à 300 octets chez une version plus ancienne).
const CHUNK: usize = 160;
const MAX_CHUNKS: usize = 400;
const LETTER_TAG: &str = "SDM1:";

/// Message envoyé à un ami, comme un mail : titre, description et pièces jointes
/// (les identifiants des envois de fichiers ou dossiers qui l'accompagnent).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Letter {
    #[serde(rename = "t", default)]
    pub title: String,
    #[serde(rename = "b", default)]
    pub body: String,
    #[serde(rename = "i", default)]
    pub items: Vec<u64>,
}

impl Letter {
    /// Titre sur une ligne, description sans caractère invisible (retours à la ligne
    /// gardés), longueurs limitées, pièces jointes valides et sans doublon.
    pub fn cleaned(self) -> Letter {
        let title: String = self.title.chars().map(|c| if is_hidden_char(c) { ' ' } else { c }).collect();
        let title = crate::files::truncate_bytes(&title.split_whitespace().collect::<Vec<_>>().join(" "), MAX_TITLE);
        let body: String = self.body.replace("\r\n", "\n").chars().filter(|c| *c == '\n' || *c == '\t' || !is_hidden_char(*c)).collect();
        let body = crate::files::truncate_bytes(body.trim(), MAX_TEXT);
        let mut items = Vec::new();
        for id in self.items {
            if id < RESERVED_BASE && !items.contains(&id) && items.len() < MAX_ITEMS {
                items.push(id);
            }
        }
        Letter { title, body, items }
    }

    pub fn is_empty(&self) -> bool {
        self.title.is_empty() && self.body.is_empty() && self.items.is_empty()
    }
}

/// Message découpé en morceaux transmis comme l'échec d'un transfert réservé
/// (`Failed { id: TEXT_ID, … }`) : une version plus ancienne les ignore.
pub fn letter_msgs(l: &Letter) -> Vec<Msg> {
    let hex = hex::encode(serde_json::to_vec(l).unwrap_or_default());
    let parts: Vec<&[u8]> = hex.as_bytes().chunks(CHUNK).collect();
    let key: u64 = rand::random();
    let n = parts.len();
    parts
        .iter()
        .enumerate()
        .map(|(i, p)| Msg::Failed { id: TEXT_ID, reason: format!("{LETTER_TAG}{key:016x}:{i:x}/{n:x}:{}", String::from_utf8_lossy(p)) })
        .collect()
}

/// Message en cours de réception (les morceaux arrivent dans l'ordre).
#[derive(Debug)]
pub struct Partial {
    key: String,
    n: usize,
    next: usize,
    hex: String,
}

/// `None` : ce n'est pas un morceau de message. `Some(None)` : morceau gardé (ou
/// ignoré s'il est invalide). `Some(Some(l))` : dernier morceau, message complet.
pub fn letter_part(slot: &mut Option<Partial>, m: &Msg) -> Option<Option<Letter>> {
    let Msg::Failed { id: TEXT_ID, reason } = m else { return None };
    let parse = || -> Option<(String, usize, usize, String)> {
        let rest = reason.strip_prefix(LETTER_TAG)?;
        let mut it = rest.splitn(3, ':');
        let key = it.next()?.to_string();
        let (i, n) = it.next()?.split_once('/')?;
        let (i, n) = (usize::from_str_radix(i, 16).ok()?, usize::from_str_radix(n, 16).ok()?);
        let data = it.next()?.to_string();
        (i < n && n <= MAX_CHUNKS && data.len() <= CHUNK && data.bytes().all(|b| b.is_ascii_hexdigit())).then_some((key, i, n, data))
    };
    let Some((key, i, n, data)) = parse() else {
        return Some(None);
    };
    if i == 0 {
        *slot = Some(Partial { key: key.clone(), n, next: 0, hex: String::new() });
    }
    let Some(p) = slot.as_mut().filter(|p| p.key == key && p.n == n && p.next == i) else {
        *slot = None;
        return Some(None);
    };
    p.hex.push_str(&data);
    p.next += 1;
    if p.next < p.n {
        return Some(None);
    }
    let p = slot.take()?;
    let letter = hex::decode(&p.hex).ok().and_then(|b| serde_json::from_slice::<Letter>(&b).ok()).map(Letter::cleaned);
    Some(letter)
}

pub fn presence_msg(p: crate::store::Presence) -> Msg {
    Msg::Pause { id: PRESENCE_BASE + p.code(), paused: true }
}

/// Statut annoncé par ce message, s'il en est un.
pub fn presence_of(m: &Msg) -> Option<crate::store::Presence> {
    match m {
        Msg::Pause { id, .. } if *id >= PRESENCE_BASE => crate::store::Presence::from_code(id - PRESENCE_BASE),
        _ => None,
    }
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

    use crate::store::Presence;

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
    }

    /// Écrit des octets bruts puis lit un message.
    fn read_raw(bytes: Vec<u8>) -> Result<Msg> {
        rt().block_on(async move {
            let mut r: &[u8] = &bytes;
            read_msg(&mut r).await
        })
    }

    fn roundtrip(m: &Msg) -> Result<Msg> {
        rt().block_on(async {
            let mut buf = Vec::new();
            write_msg(&mut buf, m).await?;
            let mut r: &[u8] = &buf;
            read_msg(&mut r).await
        })
    }

    fn framed(m: &Msg) -> Vec<u8> {
        let b = proto::encode(m).unwrap();
        [(b.len() as u32).to_be_bytes().to_vec(), b].concat()
    }

    #[test]
    fn en_tete_de_flux() {
        for (id, off) in [(0, 0), (1, 2), (u64::MAX, u64::MAX), (RESERVED_BASE - 1, 123_456_789_012)] {
            assert_eq!(parse_header(&data_header(id, off)), (id, off));
        }
        assert_eq!(data_header(1, 0)[..8], [0, 0, 0, 0, 0, 0, 0, 1], "gros-boutiste");
    }

    #[test]
    fn statut_transmis() {
        for p in Presence::ALL {
            assert_eq!(presence_of(&presence_msg(p)), Some(p));
        }
        // Une vraie pause de transfert n'est pas un statut
        assert_eq!(presence_of(&Msg::Pause { id: 42, paused: true }), None);
        assert_eq!(presence_of(&Msg::Pause { id: RESERVED_BASE, paused: false }), None);
        // Code inconnu (version future) : ignoré
        assert_eq!(presence_of(&Msg::Pause { id: u64::MAX, paused: true }), None);
        assert_eq!(presence_of(&Msg::Cancel { id: PRESENCE_BASE }), None);
    }

    #[test]
    fn identifiants_reserves_distincts() {
        assert!(RESERVED_BASE < TEXT_ID && TEXT_ID < PRESENCE_BASE);
        assert!(PRESENCE_BASE.checked_add(Presence::ALL.len() as u64 - 1).is_some());
    }

    #[test]
    fn message_vide_et_nettoyage() {
        assert!(Letter::default().is_empty());
        assert!(!Letter { items: vec![1], ..Default::default() }.is_empty());
        let l = Letter { title: "é".repeat(300), body: "é".repeat(10_000), items: (0..300).collect() }.cleaned();
        assert!(l.title.len() <= MAX_TITLE && l.title.chars().all(|c| c == 'é'));
        assert!(l.body.len() <= MAX_TEXT && l.body.chars().all(|c| c == 'é'));
        assert_eq!(l.items.len(), MAX_ITEMS);
        let l = Letter { title: "  a \t b  ".into(), body: "\n\n  ligne 1\r\n\tligne 2  \n".into(), items: vec![] }.cleaned();
        assert_eq!(l.title, "a b");
        assert_eq!(l.body, "ligne 1\n\tligne 2");
    }

    #[test]
    fn message_maximal_en_morceaux() {
        let l = Letter { title: "\"".repeat(MAX_TITLE), body: "\"\n".repeat(MAX_TEXT / 2), items: (0..MAX_ITEMS as u64).map(|i| RESERVED_BASE - 1 - i).collect() }.cleaned();
        let msgs = letter_msgs(&l);
        assert!(msgs.len() <= MAX_CHUNKS, "{} morceaux", msgs.len());
        let mut slot = None;
        let mut out = None;
        for m in &msgs {
            assert!(valid(m), "chaque morceau passe le contrôle des messages");
            out = letter_part(&mut slot, m).unwrap();
        }
        assert_eq!(out, Some(l));
        assert!(slot.is_none(), "rien ne reste en mémoire");
    }

    #[test]
    fn morceaux_desordonnes_ou_abimes() {
        let a = letter_msgs(&Letter { body: "a".repeat(400), ..Default::default() });
        let b = letter_msgs(&Letter { body: "b".repeat(10), ..Default::default() });
        assert!(a.len() >= 3 && b.len() == 1);
        // Un nouveau message en commence un autre : le précédent, incomplet, est oublié
        let mut slot = None;
        assert_eq!(letter_part(&mut slot, &a[0]), Some(None));
        assert_eq!(letter_part(&mut slot, &b[0]), Some(Some(Letter { body: "b".repeat(10), ..Default::default() })));
        assert_eq!(letter_part(&mut slot, &a[1]), Some(None), "suite sans début : ignorée");
        // Dans le désordre : rien
        let mut slot = None;
        assert_eq!(letter_part(&mut slot, &a[0]), Some(None));
        assert_eq!(letter_part(&mut slot, &a[2]), Some(None));
        assert!(slot.is_none());
        // Morceaux mal formés : ignorés sans panique
        for reason in ["SDM1:", "SDM1:abc", "SDM1:abc:0/1", "SDM1:abc:2/1:00", "SDM1:abc:0/1:zz", "SDM1:abc:0/fffff:00", "SDM1:abc:x/1:00"] {
            let mut slot = None;
            assert_eq!(letter_part(&mut slot, &Msg::Failed { id: TEXT_ID, reason: reason.into() }), Some(None), "{reason}");
        }
        // Complet mais pas du JSON : rien
        let mut slot = None;
        assert_eq!(letter_part(&mut slot, &Msg::Failed { id: TEXT_ID, reason: "SDM1:k:0/1:41".into() }), Some(None));
        // Pas un morceau de message
        assert_eq!(letter_part(&mut None, &Msg::Cancel { id: 3 }), None);
        assert_eq!(letter_part(&mut None, &Msg::Failed { id: TEXT_ID - 1, reason: "SDM1:k:0/1:41".into() }), None);
    }

    #[test]
    fn messages_ecrits_puis_lus() {
        let addr = PeerAddr { relay: Some("https://relais.exemple/".into()), ips: vec!["192.0.2.7:4000".parse().unwrap()] };
        let all = [
            Msg::Hello { name: "Alice".into(), addr: addr.clone() },
            Msg::FriendRequest { token: [7; 16], name: "Bob".into(), addr: addr.clone() },
            Msg::Welcome { name: "Chloé".into(), addr: addr.clone() },
            Msg::Pending,
            Msg::Declined,
            Msg::Invalid,
            Msg::Removed,
            Msg::Offer { id: 9, name: "photo.jpg".into(), size: 1 << 40, resume: true, folder: Some((3, 1)), manifest: [1; 32], manifest_len: 99 },
            Msg::Pause { id: 9, paused: true },
            Msg::Accept { id: 9, offset: 77 },
            Msg::Decline { id: 9 },
            Msg::Cancel { id: 9 },
            Msg::Done { id: 9 },
            Msg::Failed { id: 9, reason: "disque plein".into() },
        ];
        for m in all {
            assert_eq!(format!("{:?}", roundtrip(&m).unwrap()), format!("{m:?}"));
        }
    }

    #[test]
    fn messages_refuses_a_la_lecture() {
        let addr = PeerAddr::default();
        // Nom vide, ou seulement invisible
        assert!(read_raw(framed(&Msg::Hello { name: "".into(), addr: addr.clone() })).is_err());
        assert!(read_raw(framed(&Msg::Hello { name: "\u{200B}\u{202E}".into(), addr: addr.clone() })).is_err());
        assert!(read_raw(framed(&Msg::Welcome { name: "x".repeat(MAX_NAME + 1), addr: addr.clone() })).is_err());
        // Adresse démesurée
        let big = PeerAddr { relay: None, ips: vec!["192.0.2.1:1".parse().unwrap(); 17] };
        assert!(read_raw(framed(&Msg::Hello { name: "a".into(), addr: big })).is_err());
        // Proposition sans nom, ou liste de fichiers trop longue
        assert!(read_raw(framed(&Msg::Offer { id: 1, name: "".into(), size: 1, resume: false, folder: None, manifest: [0; 32], manifest_len: 1 })).is_err());
        let too_long = crate::files::MAX_MANIFEST as u32 + 1;
        assert!(read_raw(framed(&Msg::Offer { id: 1, name: "a".into(), size: 1, resume: false, folder: None, manifest: [0; 32], manifest_len: too_long })).is_err());
        // Raison trop longue (une ancienne version refuse aussi au-delà de 300 octets)
        assert!(read_raw(framed(&Msg::Failed { id: 1, reason: "x".repeat(301) })).is_err());
        assert!(read_raw(framed(&Msg::Failed { id: 1, reason: "x".repeat(300) })).is_ok());
        // Longueur annoncée trop grande, message tronqué, octets au hasard
        assert!(read_raw((proto::MAX_MSG as u32 + 1).to_be_bytes().to_vec()).is_err());
        let mut cut = framed(&Msg::Done { id: 1 });
        cut.pop();
        assert!(read_raw(cut).is_err());
        assert!(read_raw(vec![0, 0, 0, 3, 0xFF, 0xFF, 0xFF]).is_err());
        assert!(read_raw(vec![]).is_err());
    }

    #[test]
    fn noms_et_raisons_nettoyes_a_la_lecture() {
        let m = read_raw(framed(&Msg::Hello { name: "  Bo\u{202E}b  ".into(), addr: PeerAddr::default() })).unwrap();
        assert!(matches!(m, Msg::Hello { name, .. } if name == "Bo b"));
        let m = read_raw(framed(&Msg::Failed { id: 1, reason: format!("a\u{202E}b\n{}", "c".repeat(250)) })).unwrap();
        let Msg::Failed { reason, .. } = m else { panic!() };
        assert!(reason.starts_with("abc") && reason.chars().count() == 200);
    }

    #[test]
    fn message_trop_long_pas_envoye() {
        let m = Msg::Failed { id: 1, reason: "x".repeat(proto::MAX_MSG + 10) };
        rt().block_on(async {
            let mut buf = Vec::new();
            assert!(write_msg(&mut buf, &m).await.is_err());
            assert!(buf.is_empty(), "rien d'écrit");
        });
    }

    #[test]
    fn caracteres_invisibles() {
        for c in ['\n', '\t', '\u{0}', '\u{00AD}', '\u{200B}', '\u{200F}', '\u{202E}', '\u{2066}', '\u{FEFF}', '\u{E0041}'] {
            assert!(is_hidden_char(c), "{:?}", c);
        }
        for c in ['a', 'é', ' ', '中', '😀', '-', '\u{00A0}'] {
            assert!(!is_hidden_char(c), "{:?}", c);
        }
    }

    #[test]
    fn identifiants_d_appareil() {
        let id = iroh::SecretKey::generate().public();
        let hex = id_hex(&id);
        assert_eq!(hex.len(), 64);
        assert_eq!(parse_id(&hex).unwrap(), id);
        assert!(parse_id("abc").is_err());
        assert!(parse_id(&"zz".repeat(32)).is_err());
        assert!(parse_id(&hex[..62]).is_err());
    }

    #[test]
    fn adresses_converties() {
        let id = iroh::SecretKey::generate().public();
        let a = PeerAddr { relay: Some("https://relais.exemple/".into()), ips: vec!["192.0.2.7:4000".parse().unwrap(), "[2001:db8::1]:5".parse().unwrap()] };
        let back = to_peer_addr(&endpoint_addr(id, &a));
        assert_eq!(back.relay.as_deref(), Some("https://relais.exemple/"));
        let mut ips = back.ips.clone();
        ips.sort();
        let mut want = a.ips.clone();
        want.sort();
        assert_eq!(ips, want);
        // Relais illisible : simplement ignoré
        let bad = PeerAddr { relay: Some("pas une adresse".into()), ips: vec![] };
        assert_eq!(to_peer_addr(&endpoint_addr(id, &bad)), PeerAddr::default());
    }
}
