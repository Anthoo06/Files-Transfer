//! Noms de fichiers sûrs, liste des fichiers d'un envoi, envoi et réception.
//!
//! Un envoi (fichier seul ou dossier complet) est décrit par une liste
//! ([`Manifest`]) : arborescence, tailles, dates de modification et attributs.
//! Le flux de données contient cette liste, puis le contenu de tous les fichiers
//! bout à bout dans l'ordre de la liste, puis l'empreinte BLAKE3 de tout ce contenu,
//! calculée par l'expéditeur sur ses fichiers d'origine. Le destinataire calcule la
//! même empreinte sur ce qu'il a écrit : le résultat n'est accepté que s'ils sont
//! identiques (vérification de bout en bout, reprises comprises).

use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{anyhow, bail, Result};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use crate::net;

/// Rend un nom de fichier reçu inoffensif : pas de chemin, pas de caractère
/// interdit, pas de nom réservé Windows. Empêche d'écrire hors du dossier choisi.
pub fn sanitize_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    // Caractères invisibles retirés : un nom piégé par une inversion du sens d'écriture
    // (« facture[U+202E]fdp.exe » affiché « factureexe.pdf ») ne peut pas se faire passer pour un PDF
    let mut s: String = base
        .chars()
        .filter(|c| c.is_control() || !net::is_hidden_char(*c))
        .map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .collect();
    s = s.trim().trim_end_matches(['.', ' ']).to_string();
    if s.chars().count() > 180 {
        let ext = Path::new(&s).extension().map(|e| e.to_string_lossy().chars().take(20).collect::<String>());
        let stem: String = s.chars().take(150).collect();
        // La coupure peut tomber juste après un espace ou un point : Windows les retire
        // en fin de nom, le fichier écrit n'aurait plus le nom prévu
        let stem = stem.trim_end_matches(['.', ' ']);
        s = match ext {
            Some(e) => format!("{stem}.{e}"),
            None => stem.to_string(),
        };
    }
    // Noms réservés de Windows (« CON .txt » et « COM¹ » le sont aussi)
    let stem_upper = s.split('.').next().unwrap_or("").trim_end().to_uppercase();
    let digit = |c: char| c.is_ascii_digit() || matches!(c, '¹' | '²' | '³');
    let reserved = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem_upper.as_str())
        || ((stem_upper.starts_with("COM") || stem_upper.starts_with("LPT"))
            && stem_upper.chars().count() == 4
            && stem_upper.chars().nth(3).is_some_and(digit));
    if reserved {
        s = format!("_{s}");
    }
    if s.is_empty() || s == "." || s == ".." {
        s = "fichier".into();
    }
    if s.to_ascii_lowercase().ends_with(".tfpart") {
        s.push_str(".bin");
    }
    s
}

/// Coupe un nom à `max` octets au plus, sans couper un caractère.
pub fn truncate_bytes(s: &str, max: usize) -> String {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

/// « nom (k).ext » (fichier) ou « nom (k) » (dossier).
fn numbered(name: &str, dir: bool, k: u32) -> String {
    let p = Path::new(name);
    match (dir, p.file_stem(), p.extension()) {
        (false, Some(s), Some(e)) => format!("{} ({k}).{}", s.to_string_lossy(), e.to_string_lossy()),
        _ => format!("{name} ({k})"),
    }
}

/// Chemin libre dans `dir` : « nom.ext », sinon « nom (2).ext », etc.
pub fn unique_path(dir: &Path, name: &str) -> PathBuf {
    unique_path_of(dir, name, false)
}

/// Comme [`unique_path`] ; un dossier est numéroté à la fin (« v1.2 (2) », pas « v1 (2).2 »).
pub fn unique_path_of(dir: &Path, name: &str, is_dir: bool) -> PathBuf {
    let p = dir.join(name);
    if !p.exists() && !part_path(&p).exists() {
        return p;
    }
    for i in 2.. {
        let p = dir.join(numbered(name, is_dir, i));
        if !p.exists() && !part_path(&p).exists() {
            return p;
        }
    }
    unreachable!()
}

/// Fichier (ou dossier) temporaire pendant la réception (renommé à la fin).
pub fn part_path(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".tfpart");
    PathBuf::from(s)
}

/// Supprime une réception inachevée (seulement nos propres « .tfpart »).
pub fn remove_part(part: &Path) {
    if !part.to_string_lossy().to_ascii_lowercase().ends_with(".tfpart") {
        return;
    }
    if part.is_dir() {
        let _ = std::fs::remove_dir_all(part);
    } else {
        let _ = std::fs::remove_file(part);
    }
}

/// Réserve le chemin d'une réception (fichier ou dossier temporaire vide) : deux
/// envois du même nom acceptés en même temps ne peuvent pas s'écrire l'un sur l'autre.
pub fn reserve(dest: &Path, folder: bool) -> Result<()> {
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if folder {
        std::fs::create_dir_all(part_path(dest))?;
    } else {
        std::fs::File::create(part_path(dest))?;
    }
    Ok(())
}

// ------------------------------------------------------------------ Liste des fichiers

/// Parent des éléments du premier niveau.
pub const ROOT: u32 = u32::MAX;
/// Nombre maximal d'éléments (fichiers et dossiers) dans un envoi.
pub const MAX_ENTRIES: usize = 300_000;
/// Taille maximale de la liste des fichiers sérialisée.
pub const MAX_MANIFEST: usize = 64 * 1024 * 1024;
/// Longueur maximale d'un chemin dans le dossier envoyé (octets).
const MAX_PATH: usize = 4000;
/// Longueur cumulée maximale de tous les chemins (mémoire bornée chez le destinataire).
const MAX_PATHS_TOTAL: usize = 256 * 1024 * 1024;
/// Attributs Windows recopiés : lecture seule et caché.
const KEPT_ATTRS: u32 = 0x1 | 0x2;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Index du dossier parent dans la liste (toujours avant lui), ou [`ROOT`]
    pub parent: u32,
    pub name: String,
    pub dir: bool,
    pub size: u64,
    /// Date de modification (nanosecondes depuis 1970, 0 = inconnue)
    pub mtime_ns: u64,
    /// Attributs Windows (lecture seule, caché)
    pub attrs: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    /// Dossier complet (sinon : un seul fichier)
    pub folder: bool,
    /// Date de modification du dossier lui-même
    pub mtime_ns: u64,
    pub entries: Vec<Entry>,
}

pub fn digest(b: &[u8]) -> [u8; 32] {
    *blake3::hash(b).as_bytes()
}

pub fn mtime_ns(m: &std::fs::Metadata) -> u64 {
    m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos().min(u64::MAX as u128) as u64).unwrap_or(0)
}

fn attrs(m: &std::fs::Metadata) -> u32 {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & KEPT_ATTRS
    }
    #[cfg(not(windows))]
    {
        let _ = m;
        0
    }
}

impl Manifest {
    /// Taille totale du contenu.
    pub fn total(&self) -> u64 {
        self.entries.iter().filter(|e| !e.dir).fold(0u64, |a, e| a.saturating_add(e.size))
    }

    /// Nombre de fichiers et de dossiers.
    pub fn counts(&self) -> (u64, u64) {
        let dirs = self.entries.iter().filter(|e| e.dir).count() as u64;
        (self.entries.len() as u64 - dirs, dirs)
    }

    /// Liste reçue : structure cohérente et tailles raisonnables.
    pub fn validate(&self) -> Result<()> {
        if self.entries.len() > MAX_ENTRIES {
            bail!("trop d'éléments dans l'envoi");
        }
        if !self.folder && (self.entries.len() != 1 || self.entries[0].dir || self.entries[0].parent != ROOT) {
            bail!("liste des fichiers invalide");
        }
        let mut total = 0u64;
        // Longueur des chemins : une arborescence très profonde ne doit pas épuiser la mémoire
        let mut lens: Vec<usize> = Vec::with_capacity(self.entries.len());
        let mut all = 0usize;
        for (i, e) in self.entries.iter().enumerate() {
            if e.name.is_empty() || e.name.len() > 1024 {
                bail!("nom de fichier invalide dans la liste");
            }
            if e.parent != ROOT && (e.parent as usize >= i || !self.entries[e.parent as usize].dir) {
                bail!("arborescence invalide");
            }
            if e.dir && e.size != 0 {
                bail!("liste des fichiers invalide");
            }
            let len = if e.parent == ROOT { 0 } else { lens[e.parent as usize] } + e.name.len() + 1;
            if len > MAX_PATH {
                bail!("chemin trop long dans le dossier ({}…)", e.name.chars().take(40).collect::<String>());
            }
            lens.push(len);
            all += len;
            if all > MAX_PATHS_TOTAL {
                bail!("dossier trop grand (chemins trop nombreux ou trop longs)");
            }
            total = total.checked_add(e.size).ok_or_else(|| anyhow!("taille invalide"))?;
        }
        Ok(())
    }

    /// Chemins d'origine (côté expéditeur) : `root` est le fichier ou le dossier envoyé.
    pub fn source_paths(&self, root: &Path) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::with_capacity(self.entries.len());
        for e in &self.entries {
            let p = if !self.folder {
                root.to_path_buf()
            } else if e.parent == ROOT {
                root.join(&e.name)
            } else {
                out[e.parent as usize].join(&e.name)
            };
            out.push(p);
        }
        out
    }

    /// Chemins d'écriture (côté destinataire) sous `root` : chaque nom est rendu
    /// inoffensif, et deux noms qui deviendraient identiques sous Windows (casse,
    /// caractères interdits) sont départagés au lieu de s'écraser.
    pub fn local_paths(&self, root: &Path) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::with_capacity(self.entries.len());
        let mut used = std::collections::HashSet::new();
        for e in &self.entries {
            if !self.folder {
                out.push(root.to_path_buf());
                continue;
            }
            let parent = if e.parent == ROOT { root.to_path_buf() } else { out[e.parent as usize].clone() };
            let base = sanitize_name(&e.name);
            let mut name = base.clone();
            let mut k = 2;
            while !used.insert(parent.join(&name).to_string_lossy().to_lowercase()) {
                name = numbered(&base, e.dir, k);
                k += 1;
            }
            out.push(parent.join(name));
        }
        out
    }
}

/// Liste ce qu'il faut envoyer. Dossier : tout son contenu (fichiers cachés et
/// dossiers vides compris), dans l'ordre alphabétique, sans suivre les raccourcis
/// (liens symboliques, jonctions) qui pourraient sortir du dossier ou boucler.
/// Renvoie aussi le nombre d'éléments ignorés.
pub fn scan(path: &Path) -> Result<(Manifest, u64)> {
    let meta = std::fs::metadata(path).map_err(|e| anyhow!("{} : {e}", path.display()))?;
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "dossier".into());
    if meta.is_file() {
        let e = Entry { parent: ROOT, name, dir: false, size: meta.len(), mtime_ns: mtime_ns(&meta), attrs: attrs(&meta) };
        return Ok((Manifest { folder: false, mtime_ns: 0, entries: vec![e] }, 0));
    }
    if !meta.is_dir() {
        bail!("« {} » n'est ni un fichier ni un dossier", path.display());
    }
    let mut entries = Vec::new();
    let mut skipped = 0u64;
    let mut stack = vec![(path.to_path_buf(), ROOT)];
    while let Some((dir, parent)) = stack.pop() {
        // Un sous-dossier inaccessible (droits, dossier système) n'empêche pas d'envoyer
        // le reste : il est compté comme ignoré (seul le dossier choisi doit être lisible)
        let mut kids = match std::fs::read_dir(&dir).and_then(|r| r.collect::<std::io::Result<Vec<_>>>()) {
            Ok(k) => k,
            Err(e) if parent == ROOT => bail!("{} : {e}", dir.display()),
            Err(_) => {
                skipped += 1;
                continue;
            }
        };
        kids.sort_by_key(|k| k.file_name());
        let mut subdirs = Vec::new();
        for k in kids {
            let kp = k.path();
            let Ok(ft) = k.file_type() else {
                skipped += 1;
                continue;
            };
            if ft.is_symlink() || !(ft.is_dir() || ft.is_file()) {
                skipped += 1;
                continue;
            }
            // Lu sur le fichier lui-même (les infos du dossier peuvent être en retard)
            let (Ok(name), Ok(md)) = (k.file_name().into_string(), std::fs::symlink_metadata(&kp)) else {
                skipped += 1;
                continue;
            };
            if ft.is_dir() {
                entries.push(Entry { parent, name, dir: true, size: 0, mtime_ns: mtime_ns(&md), attrs: attrs(&md) });
                subdirs.push((kp, (entries.len() - 1) as u32));
            } else {
                entries.push(Entry { parent, name, dir: false, size: md.len(), mtime_ns: mtime_ns(&md), attrs: attrs(&md) });
            }
            if entries.len() > MAX_ENTRIES {
                bail!("dossier trop grand : plus de {MAX_ENTRIES} éléments (envoyez-le en plusieurs fois)");
            }
        }
        stack.extend(subdirs.into_iter().rev());
    }
    Ok((Manifest { folder: true, mtime_ns: mtime_ns(&meta), entries }, skipped))
}

/// Ce qu'un envoi transmet : la liste, sa forme sérialisée et son empreinte.
pub struct Source {
    pub manifest: Manifest,
    pub bytes: Vec<u8>,
    pub hash: [u8; 32],
    pub root: PathBuf,
}

impl Source {
    pub fn new(manifest: Manifest, root: PathBuf) -> Result<Source> {
        // Même contrôle que chez le destinataire : une erreur claire ici plutôt qu'un refus là-bas
        manifest.validate()?;
        let bytes = proto::encode(&manifest)?;
        if bytes.len() > MAX_MANIFEST {
            bail!("trop de fichiers dans ce dossier (envoyez-le en plusieurs fois)");
        }
        Ok(Source { hash: digest(&bytes), manifest, bytes, root })
    }

    pub fn from_bytes(bytes: Vec<u8>, root: PathBuf) -> Result<Source> {
        let manifest: Manifest = proto::decode_limit(&bytes, MAX_MANIFEST as u64)?;
        manifest.validate()?;
        Ok(Source { hash: digest(&bytes), manifest, bytes, root })
    }

    pub fn folder(&self) -> Option<(u64, u64)> {
        self.manifest.folder.then(|| self.manifest.counts())
    }
}

// ------------------------------------------------------------------ Envoi et réception

/// Taille des blocs lus et écrits.
const BLOCK: usize = 256 * 1024;

/// Demande d'arrêt d'un transfert en cours : annulation, ou pause (on reprendra).
#[derive(Clone, Default, Debug)]
pub struct Stop {
    pub cancel: Arc<AtomicBool>,
    pub halt: Arc<AtomicBool>,
}

impl Stop {
    pub fn any(&self) -> bool {
        self.cancel.load(Ordering::SeqCst) || self.halt.load(Ordering::SeqCst)
    }
    pub fn reset(&self) {
        self.cancel.store(false, Ordering::SeqCst);
        self.halt.store(false, Ordering::SeqCst);
    }
    /// Se termine dès qu'un arrêt est demandé.
    async fn wait(&self) {
        while !self.any() {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
}

pub enum SendEnd {
    /// Tout est envoyé : on attend la confirmation du destinataire
    Sent,
    Stopped,
}

/// Écrit sur le flux, ou abandonne si un arrêt est demandé.
async fn put(stream: &mut SendStream, b: &[u8], stop: &Stop) -> bool {
    tokio::select! {
        r = stream.write_all(b) => r.is_ok(),
        _ = stop.wait() => false,
    }
}

async fn open_source(path: &Path, e: &Entry) -> Result<tokio::fs::File> {
    let f = tokio::fs::File::open(path).await.map_err(|err| anyhow!("impossible d'ouvrir « {} » : {err}", path.display()))?;
    check_unchanged(path, &f.metadata().await?, e)?;
    Ok(f)
}

fn check_unchanged(path: &Path, m: &std::fs::Metadata, e: &Entry) -> Result<()> {
    if m.len() != e.size || mtime_ns(m) != e.mtime_ns {
        bail!("« {} » a été modifié depuis l'envoi", path.display());
    }
    Ok(())
}

/// Envoie le contenu à partir de la position `offset` (reprise) sur un nouveau flux.
/// Le début déjà reçu est relu sur le disque pour calculer l'empreinte complète.
pub async fn send(conn: Connection, id: u64, src: Arc<Source>, offset: u64, progress: Arc<AtomicU64>, stop: Stop) -> Result<SendEnd> {
    if offset > src.manifest.total() {
        bail!("position de reprise invalide");
    }
    let paths = src.manifest.source_paths(&src.root);
    let mut stream = match conn.open_uni().await {
        Ok(s) => s,
        Err(_) => return Ok(SendEnd::Stopped),
    };
    let mut head = net::data_header(id, offset).to_vec();
    head.extend_from_slice(&(src.bytes.len() as u32).to_be_bytes());
    progress.store(offset, Ordering::Relaxed);
    let stopped = |mut s: SendStream| {
        let _ = s.reset(0u32.into());
        Ok(SendEnd::Stopped)
    };
    if !put(&mut stream, &head, &stop).await || !put(&mut stream, &src.bytes, &stop).await {
        return stopped(stream);
    }
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; BLOCK];
    let mut pos = 0u64;
    for (e, path) in src.manifest.entries.iter().zip(&paths) {
        if e.dir {
            continue;
        }
        let start = pos;
        pos += e.size;
        // Petit fichier : lu d'un coup (une seule opération sur le disque au lieu de cinq)
        if e.size <= BLOCK as u64 {
            if stop.any() {
                return stopped(stream);
            }
            let (pth, entry) = (path.clone(), e.clone());
            let data = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
                use std::io::Read;
                let mut f = std::fs::File::open(&pth).map_err(|err| anyhow!("impossible d'ouvrir « {} » : {err}", pth.display()))?;
                check_unchanged(&pth, &f.metadata()?, &entry)?;
                let mut data = Vec::with_capacity(entry.size as usize);
                (&mut f).take(entry.size + 1).read_to_end(&mut data)?;
                if data.len() as u64 != entry.size {
                    bail!("« {} » a été modifié pendant l'envoi", pth.display());
                }
                check_unchanged(&pth, &f.metadata()?, &entry)?;
                Ok(data)
            })
            .await??;
            hasher.update(&data);
            if start + e.size > offset {
                let skip = offset.saturating_sub(start) as usize;
                if !put(&mut stream, &data[skip..], &stop).await {
                    return stopped(stream);
                }
                progress.store(start + e.size, Ordering::Relaxed);
            }
            continue;
        }
        let mut f = open_source(path, e).await?;
        let mut done = 0u64;
        while done < e.size {
            if stop.any() {
                return stopped(stream);
            }
            let n = (e.size - done).min(BLOCK as u64) as usize;
            f.read_exact(&mut buf[..n]).await.map_err(|_| anyhow!("« {} » a été modifié pendant l'envoi", path.display()))?;
            hasher.update(&buf[..n]);
            let at = start + done;
            if at + n as u64 > offset {
                let skip = offset.saturating_sub(at) as usize;
                if !put(&mut stream, &buf[skip..n], &stop).await {
                    return stopped(stream);
                }
                progress.store(at + n as u64, Ordering::Relaxed);
            }
            done += n as u64;
        }
        // Modifié pendant la lecture : l'empreinte ne correspondrait plus au fichier
        check_unchanged(path, &f.metadata().await?, e)?;
    }
    if !put(&mut stream, hasher.finalize().as_bytes(), &stop).await || stream.finish().is_err() {
        return stopped(stream);
    }
    // Attend que le destinataire ait tout lu (ou que la connexion tombe)
    // Le destinataire qui s'arrête avant la fin (STOP_SENDING) n'a pas tout enregistré
    let halted = tokio::select! {
        r = stream.stopped() => !matches!(r, Ok(None)),
        _ = stop.wait() => true,
    };
    if halted {
        return stopped(stream);
    }
    Ok(SendEnd::Sent)
}

pub enum RecvEnd {
    /// Tout est enregistré et vérifié (chemin final)
    Done(PathBuf),
    Interrupted,
    Cancelled,
}

/// Où et quoi recevoir.
pub struct Target {
    /// Fichier ou dossier temporaire
    pub part: PathBuf,
    pub dest: PathBuf,
    /// Copie de la liste des fichiers (pour reprendre après un redémarrage)
    pub sidecar: PathBuf,
    /// Chemin choisi par l'utilisateur (il a déjà confirmé le remplacement)
    pub overwrite: bool,
    pub folder: bool,
    /// Nombre de fichiers et de dossiers annoncé (dossier) : ce qu'on a vu en acceptant
    pub counts: Option<(u64, u64)>,
    pub size: u64,
    pub manifest_hash: [u8; 32],
    pub manifest_len: u32,
}

enum Got {
    Data(usize),
    End,
    Broken,
    Stopped,
}

/// Lit ce qui arrive, en surveillant les demandes d'arrêt.
async fn read_some(stream: &mut RecvStream, buf: &mut [u8], stop: &Stop) -> Got {
    tokio::select! {
        r = stream.read(buf) => match r {
            Ok(Some(n)) => Got::Data(n),
            Ok(None) => Got::End,
            Err(_) => Got::Broken,
        },
        _ = stop.wait() => Got::Stopped,
    }
}

async fn read_exact(stream: &mut RecvStream, buf: &mut [u8], stop: &Stop) -> Got {
    tokio::select! {
        r = stream.read_exact(buf) => if r.is_ok() { Got::Data(buf.len()) } else { Got::Broken },
        _ = stop.wait() => Got::Stopped,
    }
}

/// Hache les `len` premiers octets d'un fichier (début déjà reçu). `false` : arrêt demandé.
async fn hash_from(f: &mut tokio::fs::File, len: u64, h: &mut blake3::Hasher, buf: &mut [u8], stop: &Stop) -> Result<bool> {
    f.seek(SeekFrom::Start(0)).await?;
    let mut left = len;
    while left > 0 {
        if stop.any() {
            return Ok(false);
        }
        let n = left.min(buf.len() as u64) as usize;
        f.read_exact(&mut buf[..n]).await.map_err(|_| anyhow!("fichier en cours de réception modifié"))?;
        h.update(&buf[..n]);
        left -= n as u64;
    }
    Ok(true)
}

/// Position de reprise : ce qui est déjà écrit sur le disque, fichier après fichier.
pub fn resume_offset(m: &Manifest, locals: &[PathBuf]) -> u64 {
    let mut off = 0u64;
    for (e, p) in m.entries.iter().zip(locals) {
        if e.dir {
            continue;
        }
        match std::fs::metadata(p) {
            Ok(md) if md.is_file() && md.len() == e.size => off += e.size,
            Ok(md) if md.is_file() && md.len() < e.size => {
                off += md.len();
                break;
            }
            _ => break,
        }
    }
    off
}

/// Lit la copie de la liste des fichiers d'une réception (si elle correspond).
pub fn load_sidecar(path: &Path, hash: &[u8; 32]) -> Option<Manifest> {
    let b = std::fs::read(path).ok()?;
    if digest(&b) != *hash {
        return None;
    }
    let m: Manifest = proto::decode_limit(&b, MAX_MANIFEST as u64).ok()?;
    m.validate().ok()?;
    Some(m)
}

/// Reçoit et écrit sur le disque au fil de l'eau, dans le fichier (ou dossier)
/// temporaire ; le résultat n'apparaît sous son vrai nom qu'une fois tout reçu et
/// vérifié. Sans `overwrite`, rien d'existant n'est jamais écrasé.
pub async fn receive(mut stream: RecvStream, t: Target, offset: u64, progress: Arc<AtomicU64>, stop: Stop) -> Result<RecvEnd> {
    let ended = |stream: &mut RecvStream, stop: &Stop| {
        let _ = stream.stop(0u32.into());
        Ok(if stop.cancel.load(Ordering::SeqCst) { RecvEnd::Cancelled } else { RecvEnd::Interrupted })
    };
    // Liste des fichiers : doit être exactement celle de la proposition acceptée
    let mut len = [0u8; 4];
    if !matches!(read_exact(&mut stream, &mut len, &stop).await, Got::Data(_)) {
        return ended(&mut stream, &stop);
    }
    if u32::from_be_bytes(len) != t.manifest_len {
        bail!("la liste des fichiers ne correspond pas à la proposition");
    }
    let mut bytes = vec![0u8; t.manifest_len as usize];
    if !matches!(read_exact(&mut stream, &mut bytes, &stop).await, Got::Data(_)) {
        return ended(&mut stream, &stop);
    }
    if digest(&bytes) != t.manifest_hash {
        bail!("la liste des fichiers ne correspond pas à la proposition");
    }
    let m: Manifest = proto::decode_limit(&bytes, MAX_MANIFEST as u64)?;
    m.validate()?;
    if m.folder != t.folder || m.total() != t.size || t.counts.is_some_and(|c| c != m.counts()) {
        bail!("la liste des fichiers ne correspond pas à la proposition");
    }
    if offset > t.size {
        bail!("position de reprise invalide");
    }
    if let Some(dir) = t.sidecar.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    if tokio::fs::metadata(&t.sidecar).await.is_err() {
        tokio::fs::write(&t.sidecar, &bytes).await?;
    }
    drop(bytes);
    let locals = m.local_paths(&t.part);
    if m.folder {
        tokio::fs::create_dir_all(&t.part).await?;
        for (e, p) in m.entries.iter().zip(&locals) {
            if e.dir {
                tokio::fs::create_dir_all(p).await?;
            }
        }
    } else if let Some(dir) = t.part.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    progress.store(offset, Ordering::Relaxed);
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; BLOCK];
    let mut pos = 0u64;
    for (e, p) in m.entries.iter().zip(&locals) {
        if e.dir {
            continue;
        }
        let start = pos;
        pos += e.size;
        // Déjà là (reprise) ou à écrire
        let have = offset.saturating_sub(start).min(e.size);
        // Petit fichier pas encore commencé : reçu en entier, puis écrit d'un coup
        if have == 0 && e.size <= BLOCK as u64 {
            let n = e.size as usize;
            let mut got = 0;
            while got < n {
                match read_some(&mut stream, &mut buf[got..n], &stop).await {
                    Got::Data(k) => got += k,
                    Got::End | Got::Broken | Got::Stopped => return ended(&mut stream, &stop),
                }
            }
            hasher.update(&buf[..n]);
            let (pth, data) = (p.clone(), buf[..n].to_vec());
            tokio::task::spawn_blocking(move || std::fs::write(pth, data)).await??;
            progress.store(start + e.size, Ordering::Relaxed);
            continue;
        }
        let mut f = tokio::fs::OpenOptions::new().create(true).read(true).write(true).truncate(false).open(p).await?;
        let len = f.metadata().await?.len();
        if len < have {
            bail!("fichier en cours de réception modifié");
        }
        f.set_len(have).await?;
        if !hash_from(&mut f, have, &mut hasher, &mut buf, &stop).await? {
            return ended(&mut stream, &stop);
        }
        if have == e.size {
            continue;
        }
        f.seek(SeekFrom::Start(have)).await?;
        let mut w = tokio::io::BufWriter::with_capacity((e.size - have).clamp(4096, 1024 * 1024) as usize, f);
        let mut done = have;
        while done < e.size {
            let want = (e.size - done).min(BLOCK as u64) as usize;
            match read_some(&mut stream, &mut buf[..want], &stop).await {
                Got::Data(n) => {
                    w.write_all(&buf[..n]).await?;
                    hasher.update(&buf[..n]);
                    done += n as u64;
                    progress.store(start + done, Ordering::Relaxed);
                }
                Got::End | Got::Broken | Got::Stopped => {
                    w.flush().await?;
                    return ended(&mut stream, &stop);
                }
            }
        }
        w.flush().await?;
        // Écriture forcée sur le disque pour les gros fichiers seulement : pour des
        // milliers de petits fichiers elle prendrait des minutes, et la vérification
        // finale (puis la reprise) protège de toute façon le contenu
        if e.size >= 4 * 1024 * 1024 {
            w.into_inner().sync_all().await?;
        }
    }
    // Empreinte calculée par l'expéditeur sur ses fichiers d'origine
    let mut theirs = [0u8; 32];
    if !matches!(read_exact(&mut stream, &mut theirs, &stop).await, Got::Data(_)) {
        return ended(&mut stream, &stop);
    }
    match read_some(&mut stream, &mut buf[..1], &stop).await {
        Got::End => {}
        Got::Data(_) => {
            let _ = stream.stop(1u32.into());
            bail!("l'expéditeur envoie plus de données que prévu");
        }
        Got::Broken | Got::Stopped => return ended(&mut stream, &stop),
    }
    if hasher.finalize().as_bytes() != &theirs {
        bail!("vérification échouée : les données reçues ne correspondent pas aux fichiers d'origine");
    }
    let dest = tokio::task::spawn_blocking(move || finish(&m, &locals, &t.part, t.dest, t.overwrite)).await??;
    let _ = tokio::fs::remove_file(&t.sidecar).await;
    Ok(RecvEnd::Done(dest))
}

/// Dates et marque « venu d'Internet », renommage final, puis attributs.
fn finish(m: &Manifest, locals: &[PathBuf], part: &Path, dest: PathBuf, overwrite: bool) -> Result<PathBuf> {
    // Fichier par fichier, réparti sur plusieurs cœurs (un dossier peut en compter des milliers)
    let work: Vec<(&Entry, &PathBuf)> = m.entries.iter().zip(locals).filter(|(e, _)| !e.dir).collect();
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 8);
    let chunk = work.len().div_ceil(threads).max(1);
    std::thread::scope(|s| {
        for part in work.chunks(chunk) {
            s.spawn(move || {
                for (e, p) in part {
                    mark_of_the_web(p);
                    set_mtime(p, e.mtime_ns, false);
                }
            });
        }
    });
    // Les dossiers en dernier, du plus profond au moins profond : écrire dedans change leur date
    for (e, p) in m.entries.iter().zip(locals).rev() {
        if e.dir {
            set_mtime(p, e.mtime_ns, true);
        }
    }
    let name = dest.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "fichier".into());
    let replace = overwrite && !m.folder;
    let mut dest = match dest.parent() {
        Some(dir) if !replace && dest.exists() => unique_path_of(dir, &name, m.folder),
        _ => dest,
    };
    if replace && dest.exists() {
        // Remplacement confirmé par l'utilisateur : un fichier en lecture seule doit pouvoir l'être
        set_attrs(&dest, 0);
    }
    // Un élément du même nom peut apparaître au dernier moment : on prend alors le nom suivant
    let mut tries = 0;
    loop {
        match std::fs::rename(part, &dest) {
            Ok(()) => break,
            // Fichier à remplacer ouvert dans un autre programme (verrouillé) : plutôt
            // que de perdre tout ce qui a été reçu, on l'enregistre à côté sous un autre nom
            Err(_) if tries < 5 && dest.exists() => {
                tries += 1;
                dest = unique_path_of(dest.parent().unwrap_or(Path::new(".")), &name, m.folder);
            }
            Err(e) => bail!("impossible de mettre « {name} » à sa place : {e}"),
        }
    }
    if m.folder {
        set_mtime(&dest, m.mtime_ns, true);
    }
    // Lecture seule et caché en tout dernier (après, plus rien n'est modifié)
    for (e, p) in m.entries.iter().zip(locals) {
        if e.attrs != 0 {
            let final_path = match p.strip_prefix(part) {
                Ok(rel) if !rel.as_os_str().is_empty() => dest.join(rel),
                _ => dest.clone(),
            };
            set_attrs(&final_path, if e.dir { e.attrs & 0x2 } else { e.attrs });
        }
    }
    Ok(dest)
}

/// Chemin utilisable par les fonctions Windows même au-delà de 260 caractères.
#[cfg(windows)]
fn long_path(p: &Path) -> std::ffi::OsString {
    let s = p.as_os_str();
    let txt = s.to_string_lossy();
    if txt.len() < 240 || txt.starts_with(r"\\?\") || !p.is_absolute() {
        return s.to_owned();
    }
    let mut out = std::ffi::OsString::from(if let Some(unc) = txt.strip_prefix(r"\\") { format!(r"\\?\UNC\{unc}") } else { format!(r"\\?\{txt}") });
    if txt.contains('/') {
        out = out.to_string_lossy().replace('/', "\\").into();
    }
    out
}

fn set_mtime(p: &Path, ns: u64, dir: bool) {
    if ns == 0 {
        return;
    }
    let mut o = std::fs::OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Droit de changer les attributs seulement (marche aussi en lecture seule) ;
        // un dossier ne s'ouvre qu'avec FILE_FLAG_BACKUP_SEMANTICS
        o.access_mode(0x100);
        if dir {
            o.custom_flags(0x0200_0000);
        }
    }
    #[cfg(not(windows))]
    {
        if dir {
            return;
        }
        o.write(true);
    }
    if let Ok(f) = o.open(p) {
        let _ = f.set_modified(UNIX_EPOCH + Duration::from_nanos(ns));
    }
}

fn set_attrs(p: &Path, a: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{GetFileAttributesW, SetFileAttributesW, INVALID_FILE_ATTRIBUTES};
        let wide: Vec<u16> = long_path(p).encode_wide().chain(Some(0)).collect();
        // SAFETY : chaîne terminée par zéro, valide pendant les appels.
        unsafe {
            let cur = GetFileAttributesW(wide.as_ptr());
            if cur == INVALID_FILE_ATTRIBUTES {
                return;
            }
            let new = (cur & !KEPT_ATTRS) | (a & KEPT_ATTRS);
            if new != cur {
                SetFileAttributesW(wide.as_ptr(), new);
            }
        }
    }
    #[cfg(not(windows))]
    let _ = (p, a);
}

/// Erreur « disque plein » (ce qui est déjà reçu vaut la peine d'être gardé).
pub fn is_disk_full(e: &anyhow::Error) -> bool {
    e.chain().filter_map(|c| c.downcast_ref::<std::io::Error>()).any(|io| {
        // ERROR_HANDLE_DISK_FULL (39), ERROR_DISK_FULL (112), ENOSPC (28 hors Windows)
        // (ERROR_DISK_QUOTA_EXCEEDED, 1295 : quota de l'utilisateur atteint, même remède)
        io.kind() == std::io::ErrorKind::StorageFull || matches!(io.raw_os_error(), Some(39 | 112 | 1295)) || (cfg!(not(windows)) && io.raw_os_error() == Some(28))
    })
}

/// Espace libre sur le disque qui contient `dir` (None si inconnu).
pub fn free_space(dir: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let mut d = dir.to_path_buf();
        while !d.exists() {
            d = d.parent()?.to_path_buf();
        }
        let wide: Vec<u16> = d.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut free = 0u64;
        // SAFETY : chaîne terminée par zéro et pointeur de sortie valides pendant l'appel.
        let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
        (ok != 0).then_some(free)
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
        None
    }
}

/// Programme ou script : à ne lancer que si l'on fait confiance à l'expéditeur.
pub fn is_risky(name: &str) -> bool {
    // (Disques virtuels : ils s'ouvrent comme un lecteur et peuvent cacher un programme ;
    // documents à macros : ils peuvent lancer du code à l'ouverture)
    const EXT: &[&str] = &[
        "exe", "msi", "msix", "msixbundle", "appx", "appxbundle", "msp", "mst", "bat", "cmd", "com", "scr", "pif", "cpl", "msc", "lnk", "url", "scf",
        "website", "application", "appref-ms", "settingcontent-ms", "js", "jse", "vbs", "vbe", "wsf", "wsh", "wsc", "ws", "sct", "ps1", "psm1", "psd1",
        "ps1xml", "psc1", "hta", "reg", "jar", "jnlp", "py", "pyw", "dll", "sys", "inf", "chm", "iso", "img", "vhd", "vhdx", "xll", "docm", "dotm",
        "xlsm", "xltm", "xlam", "pptm", "potm", "ppam", "ppsm",
    ];
    Path::new(name).extension().and_then(|e| e.to_str()).is_some_and(|e| EXT.contains(&e.to_ascii_lowercase().as_str()))
}

/// Marque le fichier comme venant d'Internet (comme un navigateur) :
/// Windows avertit avant de lancer un programme reçu.
fn mark_of_the_web(path: &Path) {
    #[cfg(windows)]
    {
        let mut ads = path.as_os_str().to_owned();
        ads.push(":Zone.Identifier");
        let _ = std::fs::write(PathBuf::from(ads), b"[ZoneTransfer]\r\nZoneId=3\r\n");
    }
    #[cfg(not(windows))]
    let _ = path;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(sanitize_name("../../Windows/system32/evil.dll"), "evil.dll");
        assert_eq!(sanitize_name("C:\\a\\b.txt"), "b.txt");
        assert_eq!(sanitize_name("con.txt"), "_con.txt");
        assert_eq!(sanitize_name("COM1"), "_COM1");
        let long = format!("{} {}", "a".repeat(149), "b".repeat(60));
        assert_eq!(sanitize_name(&long), "a".repeat(149), "pas d'espace final après la coupure");
        assert!(is_risky("disque.VHDX") && is_risky("budget.xlsm") && !is_risky("budget.xlsx"));
        assert_eq!(sanitize_name("a<b>c?.txt"), "a_b_c_.txt");
        assert_eq!(sanitize_name(".."), "fichier");
        assert_eq!(sanitize_name("x. . "), "x");
        assert_eq!(sanitize_name("piege.tfpart"), "piege.tfpart.bin");
        assert_eq!(sanitize_name(""), "fichier");
        // Inversion du sens d'écriture (U+202E) : le nom piégé s'afficherait « factureexe.pdf »
        assert_eq!(sanitize_name("facture\u{202E}fdp.exe"), "facturefdp.exe");
        assert_eq!(sanitize_name("a\u{200B}b.txt"), "ab.txt");
        assert_eq!(sanitize_name("CON .txt"), "_CON .txt");
        assert_eq!(sanitize_name("conout$"), "_conout$");
        assert_eq!(sanitize_name("COM¹.txt"), "_COM¹.txt");
        assert!(is_risky("Setup.EXE") && is_risky("x.ps1") && !is_risky("photo.jpg"));
        assert_eq!(truncate_bytes("ééé", 3), "é");
    }

    #[test]
    fn disque_plein_reconnu() {
        let full: anyhow::Error = std::io::Error::from_raw_os_error(112).into();
        assert!(is_disk_full(&full));
        assert!(is_disk_full(&full.context("écriture")));
        let other: anyhow::Error = std::io::Error::from_raw_os_error(5).into();
        assert!(!is_disk_full(&other));
        assert!(!is_disk_full(&anyhow!("vérification échouée")));
    }

    #[test]
    fn noms_libres() {
        let d = std::env::temp_dir().join(format!("tf-noms-{:x}", rand::random::<u64>()));
        std::fs::create_dir_all(d.join("v1.2")).unwrap();
        std::fs::write(d.join("photo.jpg"), b"x").unwrap();
        // Un dossier garde son nom entier, un fichier son extension
        assert_eq!(unique_path_of(&d, "v1.2", true), d.join("v1.2 (2)"));
        assert_eq!(unique_path(&d, "photo.jpg"), d.join("photo (2).jpg"));
        // Une réception en cours (.tfpart) réserve aussi le nom
        std::fs::write(d.join("doc.pdf.tfpart"), b"").unwrap();
        assert_eq!(unique_path(&d, "doc.pdf"), d.join("doc (2).pdf"));
        let _ = std::fs::remove_dir_all(&d);
    }

    fn entry(parent: u32, name: &str, dir: bool) -> Entry {
        Entry { parent, name: name.into(), dir, size: if dir { 0 } else { 1 }, mtime_ns: 0, attrs: 0 }
    }

    #[test]
    fn liste_piegee() {
        // Parent après l'élément, parent qui est un fichier : refusés
        let m = Manifest { folder: true, mtime_ns: 0, entries: vec![entry(1, "a", false), entry(ROOT, "d", true)] };
        assert!(m.validate().is_err());
        let m = Manifest { folder: true, mtime_ns: 0, entries: vec![entry(ROOT, "f", false), entry(0, "x", false)] };
        assert!(m.validate().is_err());
        // Noms qui sortiraient du dossier ou se confondraient : ramenés dedans et départagés
        let m = Manifest {
            folder: true,
            mtime_ns: 0,
            entries: vec![entry(ROOT, "..", true), entry(0, "..\\..\\evil.exe", false), entry(ROOT, "A.txt", false), entry(ROOT, "a.txt", false), entry(ROOT, "a?.txt", false), entry(ROOT, "a_.txt", false)],
        };
        m.validate().unwrap();
        let root = Path::new("C:\\recu\\X.tfpart");
        let p = m.local_paths(root);
        assert_eq!(p[0], root.join("fichier"));
        assert_eq!(p[1], root.join("fichier").join("evil.exe"));
        assert_eq!(p[2], root.join("A.txt"));
        assert_eq!(p[3], root.join("a (2).txt"));
        assert_eq!(p[4], root.join("a_.txt"));
        assert_eq!(p[5], root.join("a_ (2).txt"));
        assert!(p.iter().all(|x| x.starts_with(root)));
    }

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tf-fichiers-{tag}-{:x}", rand::random::<u64>()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn noms_surs_cas_divers() {
        assert_eq!(sanitize_name("été 中文 😀.txt"), "été 中文 😀.txt", "les noms ordinaires ne changent pas");
        assert_eq!(sanitize_name("a\tb\u{0}c.txt"), "a_b_c.txt");
        assert_eq!(sanitize_name("AUX"), "_AUX");
        assert_eq!(sanitize_name("nul.tar.gz"), "_nul.tar.gz");
        assert_eq!(sanitize_name("LPT9.doc"), "_LPT9.doc");
        assert_eq!(sanitize_name("COM10.txt"), "COM10.txt");
        assert_eq!(sanitize_name("CONSOLE.txt"), "CONSOLE.txt");
        assert_eq!(sanitize_name("prn"), "_prn");
        assert_eq!(sanitize_name("dossier/"), "fichier");
        assert_eq!(sanitize_name("  rapport.pdf  "), "rapport.pdf");
        assert_eq!(sanitize_name("x.TFPART"), "x.TFPART.bin");
        // Nom très long : coupé, extension gardée
        let long = format!("{}.pdf", "a".repeat(300));
        let s = sanitize_name(&long);
        assert!(s.ends_with(".pdf") && s.chars().count() <= 180, "{s}");
        let long = format!("{}.{}", "a".repeat(300), "e".repeat(40));
        let s = sanitize_name(&long);
        assert!(s.ends_with(&format!(".{}", "e".repeat(20))) && s.chars().count() <= 180);
        // Jamais de séparateur ni de caractère interdit
        for raw in ["a/b", "a\\b", "a:b", "a*b", "a|b", "a\"b", "<>", "...", "a\u{202E}b"] {
            let s = sanitize_name(raw);
            assert!(!s.is_empty() && !s.chars().any(|c| "<>:\"/\\|?*".contains(c) || c.is_control()), "{raw:?} -> {s:?}");
        }
    }

    #[test]
    fn coupe_aux_octets() {
        assert_eq!(truncate_bytes("abc", 0), "");
        assert_eq!(truncate_bytes("abc", 10), "abc");
        assert_eq!(truncate_bytes("é", 1), "");
        assert_eq!(truncate_bytes("aé", 2), "a");
        assert_eq!(truncate_bytes("😀😀", 5), "😀");
        assert_eq!(truncate_bytes("", 3), "");
    }

    #[test]
    fn noms_numerotes() {
        assert_eq!(numbered("photo.jpg", false, 2), "photo (2).jpg");
        assert_eq!(numbered("README", false, 3), "README (3)");
        assert_eq!(numbered("v1.2", true, 2), "v1.2 (2)");
        assert_eq!(numbered(".bashrc", false, 2), ".bashrc (2)");
        assert_eq!(numbered("archive.tar.gz", false, 4), "archive.tar (4).gz");
    }

    #[test]
    fn noms_libres_successifs() {
        let d = temp("libres");
        assert_eq!(unique_path(&d, "a.txt"), d.join("a.txt"));
        for n in ["a.txt", "a (2).txt"] {
            std::fs::write(d.join(n), b"").unwrap();
        }
        assert_eq!(unique_path(&d, "a.txt"), d.join("a (3).txt"));
        std::fs::create_dir(d.join("dossier")).unwrap();
        assert_eq!(unique_path_of(&d, "dossier", true), d.join("dossier (2)"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn fichiers_temporaires() {
        let d = temp("part");
        let dest = d.join("sous").join("film.mkv");
        assert_eq!(part_path(&dest), d.join("sous").join("film.mkv.tfpart"));
        reserve(&dest, false).unwrap();
        assert!(part_path(&dest).is_file());
        let folder = d.join("Vacances");
        reserve(&folder, true).unwrap();
        assert!(part_path(&folder).is_dir());
        std::fs::write(part_path(&folder).join("x.jpg"), b"x").unwrap();
        // Seuls nos propres fichiers temporaires sont supprimés
        let other = d.join("important.doc");
        std::fs::write(&other, b"x").unwrap();
        remove_part(&other);
        assert!(other.exists());
        remove_part(&part_path(&dest));
        remove_part(&part_path(&folder));
        assert!(!part_path(&dest).exists() && !part_path(&folder).exists());
        remove_part(&part_path(&dest));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn programmes_a_risque() {
        for n in ["a.exe", "A.BAT", "x.Msi", "s.ps1", "doc.docm", "raccourci.lnk", "d.iso", "x.js", "x.hta", "x.reg", "lib.dll"] {
            assert!(is_risky(n), "{n}");
        }
        for n in ["a.txt", "photo.jpeg", "doc.docx", "x.pdf", "x.zip", "sans-extension", ".exe", "exe", "x.exe.txt"] {
            assert!(!is_risky(n), "{n}");
        }
    }

    #[test]
    fn totaux_et_comptes() {
        let mut big = entry(ROOT, "gros", false);
        big.size = 5_000_000_000;
        let m = Manifest { folder: true, mtime_ns: 0, entries: vec![entry(ROOT, "d", true), entry(0, "a", false), big, entry(0, "e", true)] };
        m.validate().unwrap();
        assert_eq!(m.total(), 5_000_000_001);
        assert_eq!(m.counts(), (2, 2));
        let empty = Manifest { folder: true, mtime_ns: 0, entries: vec![] };
        empty.validate().unwrap();
        assert_eq!((empty.total(), empty.counts()), (0, (0, 0)));
    }

    #[test]
    fn listes_invalides() {
        let single = |entries: Vec<Entry>| Manifest { folder: false, mtime_ns: 0, entries };
        assert!(single(vec![entry(ROOT, "a", false)]).validate().is_ok());
        assert!(single(vec![]).validate().is_err());
        assert!(single(vec![entry(ROOT, "a", false), entry(ROOT, "b", false)]).validate().is_err());
        assert!(single(vec![entry(ROOT, "d", true)]).validate().is_err());
        let folder = |entries: Vec<Entry>| Manifest { folder: true, mtime_ns: 0, entries };
        assert!(folder(vec![entry(ROOT, "", false)]).validate().is_err(), "nom vide");
        assert!(folder(vec![entry(ROOT, &"n".repeat(1025), false)]).validate().is_err(), "nom trop long");
        assert!(folder(vec![entry(0, "boucle", true)]).validate().is_err(), "son propre parent");
        let mut d = entry(ROOT, "d", true);
        d.size = 3;
        assert!(folder(vec![d]).validate().is_err(), "dossier avec une taille");
        let mut a = entry(ROOT, "a", false);
        a.size = u64::MAX;
        assert!(folder(vec![a.clone(), a]).validate().is_err(), "taille totale qui déborde");
        // Arborescence trop profonde
        let mut deep = vec![entry(ROOT, &"d".repeat(1000), true)];
        for i in 0..4 {
            deep.push(entry(i, &"d".repeat(1000), true));
        }
        assert!(folder(deep).validate().is_err(), "chemin trop long");
        // Trop d'éléments
        let many: Vec<Entry> = (0..=MAX_ENTRIES).map(|_| entry(ROOT, "f", false)).collect();
        assert!(folder(many).validate().is_err());
    }

    #[test]
    fn chemins_d_origine_et_d_ecriture() {
        let root = Path::new("C:\\envoi\\Vacances");
        let m = Manifest { folder: true, mtime_ns: 0, entries: vec![entry(ROOT, "jour1", true), entry(0, "a.jpg", false), entry(ROOT, "b.jpg", false)] };
        assert_eq!(m.source_paths(root), vec![root.join("jour1"), root.join("jour1").join("a.jpg"), root.join("b.jpg")]);
        let single = Manifest { folder: false, mtime_ns: 0, entries: vec![entry(ROOT, "x.txt", false)] };
        assert_eq!(single.source_paths(Path::new("C:\\x.txt")), vec![PathBuf::from("C:\\x.txt")]);
        assert_eq!(single.local_paths(Path::new("D:\\recu\\x.txt.tfpart")), vec![PathBuf::from("D:\\recu\\x.txt.tfpart")]);
    }

    #[test]
    fn parcours_d_un_dossier() {
        let d = temp("scan");
        let root = d.join("Projet");
        std::fs::create_dir_all(root.join("b").join("vide")).unwrap();
        std::fs::write(root.join("b").join("z.txt"), b"12345").unwrap();
        std::fs::write(root.join("a.txt"), b"abc").unwrap();
        let (m, skipped) = scan(&root).unwrap();
        assert_eq!(skipped, 0);
        assert!(m.folder);
        let names: Vec<&str> = m.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["a.txt", "b", "vide", "z.txt"], "ordre alphabétique, dossier par dossier");
        assert_eq!(m.total(), 8);
        assert_eq!(m.counts(), (2, 2));
        m.validate().unwrap();
        let src = m.source_paths(&root);
        assert_eq!(src[3], root.join("b").join("z.txt"));

        let (one, _) = scan(&root.join("a.txt")).unwrap();
        assert!(!one.folder && one.entries.len() == 1 && one.entries[0].size == 3);
        assert!(scan(&d.join("absent")).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn source_et_empreinte() {
        let m = Manifest { folder: true, mtime_ns: 0, entries: vec![entry(ROOT, "d", true), entry(0, "f", false)] };
        let s = Source::new(m.clone(), PathBuf::from("C:\\d")).unwrap();
        assert_eq!(s.hash, digest(&s.bytes));
        assert_eq!(s.folder(), Some((1, 1)));
        let back = Source::from_bytes(s.bytes.clone(), PathBuf::new()).unwrap();
        assert_eq!(back.manifest, m);
        assert_eq!(back.hash, s.hash);
        assert!(Source::from_bytes(vec![1, 2, 3], PathBuf::new()).is_err());
        let bad = Manifest { folder: false, mtime_ns: 0, entries: vec![] };
        assert!(Source::new(bad, PathBuf::new()).is_err());
        let single = Source::new(Manifest { folder: false, mtime_ns: 0, entries: vec![entry(ROOT, "x", false)] }, PathBuf::new()).unwrap();
        assert_eq!(single.folder(), None);
        assert_eq!(digest(b"abc"), digest(b"abc"));
        assert_ne!(digest(b"abc"), digest(b"abd"));
    }

    #[test]
    fn position_de_reprise() {
        let d = temp("reprise");
        let mut a = entry(ROOT, "a", false);
        a.size = 10;
        let mut b = entry(ROOT, "b", false);
        b.size = 20;
        let m = Manifest { folder: true, mtime_ns: 0, entries: vec![a, entry(ROOT, "dir", true), b] };
        let locals = m.local_paths(&d);
        assert_eq!(resume_offset(&m, &locals), 0, "rien d'écrit");
        std::fs::write(&locals[0], vec![0u8; 4]).unwrap();
        assert_eq!(resume_offset(&m, &locals), 4, "premier fichier à moitié");
        std::fs::write(&locals[0], vec![0u8; 10]).unwrap();
        assert_eq!(resume_offset(&m, &locals), 10);
        std::fs::write(&locals[2], vec![0u8; 7]).unwrap();
        assert_eq!(resume_offset(&m, &locals), 17);
        std::fs::write(&locals[2], vec![0u8; 20]).unwrap();
        assert_eq!(resume_offset(&m, &locals), 30, "tout est là");
        std::fs::write(&locals[2], vec![0u8; 25]).unwrap();
        assert_eq!(resume_offset(&m, &locals), 10, "fichier plus grand que prévu : repris à son début");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn copie_de_la_liste() {
        let d = temp("sidecar");
        let s = Source::new(Manifest { folder: false, mtime_ns: 0, entries: vec![entry(ROOT, "x", false)] }, PathBuf::new()).unwrap();
        let p = d.join("liste.bin");
        assert!(load_sidecar(&p, &s.hash).is_none(), "absente");
        std::fs::write(&p, &s.bytes).unwrap();
        assert_eq!(load_sidecar(&p, &s.hash), Some(s.manifest.clone()));
        assert!(load_sidecar(&p, &[0; 32]).is_none(), "autre empreinte");
        std::fs::write(&p, b"abime").unwrap();
        assert!(load_sidecar(&p, &digest(b"abime")).is_none(), "contenu illisible");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn disque_plein_variantes() {
        for code in [39, 112, 1295] {
            assert!(is_disk_full(&std::io::Error::from_raw_os_error(code).into()), "{code}");
        }
        assert!(is_disk_full(&std::io::Error::from(std::io::ErrorKind::StorageFull).into()));
        assert!(!is_disk_full(&std::io::Error::from(std::io::ErrorKind::NotFound).into()));
    }

    #[cfg(windows)]
    #[test]
    fn espace_libre() {
        let d = temp("libre");
        assert!(free_space(&d).is_some_and(|f| f > 0));
        assert!(free_space(&d.join("pas").join("encore")).is_some(), "dossier pas encore créé : son parent");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn arret_demande() {
        let s = Stop::default();
        assert!(!s.any());
        s.halt.store(true, Ordering::SeqCst);
        assert!(s.any());
        s.reset();
        assert!(!s.any());
        s.cancel.store(true, Ordering::SeqCst);
        let copy = s.clone();
        assert!(copy.any(), "les copies partagent l'arrêt");
        s.reset();
        assert!(!copy.any());
    }
}
