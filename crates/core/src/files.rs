//! Noms de fichiers sûrs, envoi et réception des fichiers.

use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, bail, Result};
use iroh::endpoint::{Connection, RecvStream};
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
        s = match ext {
            Some(e) => format!("{stem}.{e}"),
            None => stem,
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

/// Chemin libre dans `dir` : « nom.ext », sinon « nom (2).ext », etc.
pub fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    if !p.exists() && !part_path(&p).exists() {
        return p;
    }
    let path = Path::new(name);
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    for i in 2.. {
        let p = dir.join(format!("{stem} ({i}){ext}"));
        if !p.exists() && !part_path(&p).exists() {
            return p;
        }
    }
    unreachable!()
}

/// Fichier temporaire pendant la réception (renommé à la fin).
pub fn part_path(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".tfpart");
    PathBuf::from(s)
}

// ------------------------------------------------------------------ Envoi et réception

/// Taille des blocs lus et écrits.
const BLOCK: usize = 256 * 1024;

/// Date de modification d'un fichier (secondes), pour détecter un fichier modifié.
pub fn mtime(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub enum SendEnd {
    /// Tout est envoyé : on attend la confirmation du destinataire
    Sent,
    Stopped,
}

/// Envoie le fichier à partir de `offset` sur un nouveau flux de la connexion.
pub async fn send_file(
    conn: Connection,
    id: u64,
    path: PathBuf,
    offset: u64,
    size: u64,
    mtime_at_offer: u64,
    progress: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
) -> Result<SendEnd> {
    let mut f = tokio::fs::File::open(&path).await.map_err(|e| anyhow!("impossible d'ouvrir le fichier : {e}"))?;
    if f.metadata().await?.len() != size || mtime(&path) != mtime_at_offer {
        bail!("le fichier a été modifié depuis l'envoi");
    }
    if offset > size {
        bail!("position de reprise invalide");
    }
    f.seek(SeekFrom::Start(offset)).await?;
    let mut stream = match conn.open_uni().await {
        Ok(s) => s,
        Err(_) => return Ok(SendEnd::Stopped),
    };
    if stream.write_all(&net::data_header(id, offset)).await.is_err() {
        return Ok(SendEnd::Stopped);
    }
    let mut buf = vec![0u8; BLOCK];
    let mut sent = offset;
    progress.store(sent, Ordering::Relaxed);
    while sent < size {
        if cancel.load(Ordering::SeqCst) {
            let _ = stream.reset(0u32.into());
            return Ok(SendEnd::Stopped);
        }
        let n = (size - sent).min(BLOCK as u64) as usize;
        f.read_exact(&mut buf[..n]).await.map_err(|_| anyhow!("le fichier a été modifié pendant l'envoi"))?;
        if stream.write_all(&buf[..n]).await.is_err() {
            return Ok(SendEnd::Stopped);
        }
        sent += n as u64;
        progress.store(sent, Ordering::Relaxed);
    }
    if stream.finish().is_err() {
        return Ok(SendEnd::Stopped);
    }
    // Attend que le destinataire ait tout lu (ou que la connexion tombe)
    let _ = stream.stopped().await;
    Ok(SendEnd::Sent)
}

pub enum RecvEnd {
    /// Fichier enregistré (chemin final)
    Done(PathBuf),
    Interrupted,
    Cancelled,
}

/// Réserve le chemin d'une réception (fichier temporaire vide) : deux fichiers
/// du même nom acceptés en même temps ne peuvent pas s'écrire l'un sur l'autre.
pub fn reserve(dest: &Path) -> Result<()> {
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::File::create(part_path(dest))?;
    Ok(())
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
    const EXT: [&str; 30] = [
        "exe", "msi", "msix", "appx", "bat", "cmd", "com", "scr", "pif", "cpl", "lnk", "url", "js", "jse", "vbs", "vbe", "wsf", "wsh", "ps1", "psm1", "hta",
        "reg", "jar", "dll", "sys", "inf", "chm", "iso", "img", "vhd",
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

/// Écrit le flux reçu sur le disque au fil de l'eau. Le fichier final n'apparaît
/// qu'une fois entièrement reçu, sous son vrai nom. `overwrite` : l'utilisateur a
/// choisi ce chemin lui-même ; sinon un fichier apparu entre-temps n'est jamais écrasé.
#[allow(clippy::too_many_arguments)]
pub async fn recv_file(
    mut stream: RecvStream,
    part: PathBuf,
    dest: PathBuf,
    overwrite: bool,
    offset: u64,
    size: u64,
    progress: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
) -> Result<RecvEnd> {
    if let Some(dir) = part.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    let mut file = tokio::fs::OpenOptions::new().create(true).write(true).truncate(false).open(&part).await?;
    file.set_len(offset).await?;
    file.seek(SeekFrom::Start(offset)).await?;
    let mut w = tokio::io::BufWriter::with_capacity(1024 * 1024, file);
    let mut written = offset;
    progress.store(written, Ordering::Relaxed);
    let mut buf = vec![0u8; BLOCK];
    loop {
        if cancel.load(Ordering::SeqCst) {
            let _ = stream.stop(0u32.into());
            let _ = w.flush().await;
            return Ok(RecvEnd::Cancelled);
        }
        let n = match stream.read(&mut buf).await {
            Ok(Some(n)) => n,
            Ok(None) => break,
            Err(_) => {
                w.flush().await?;
                return Ok(if cancel.load(Ordering::SeqCst) { RecvEnd::Cancelled } else { RecvEnd::Interrupted });
            }
        };
        if written + n as u64 > size {
            let _ = stream.stop(1u32.into());
            bail!("l'expéditeur envoie plus de données que prévu");
        }
        w.write_all(&buf[..n]).await?;
        written += n as u64;
        progress.store(written, Ordering::Relaxed);
    }
    w.flush().await?;
    if written != size {
        return Ok(RecvEnd::Interrupted);
    }
    let file = w.into_inner();
    file.sync_all().await?;
    drop(file);
    let dest = match dest.parent() {
        Some(dir) if !overwrite && dest.exists() => {
            let name = dest.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "fichier".into());
            unique_path(dir, &name)
        }
        _ => dest,
    };
    tokio::fs::rename(&part, &dest).await?;
    mark_of_the_web(&dest);
    Ok(RecvEnd::Done(dest))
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
    }
}