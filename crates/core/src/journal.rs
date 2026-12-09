//! Rapports de plantage et journal d'erreurs, dans le dossier de configuration.
//!
//! Rien n'est envoyé nulle part : les fichiers restent sur le PC, pour que
//! l'utilisateur puisse les joindre à un signalement s'il le souhaite.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Taille maximale du journal avant rotation.
const MAX_LOG: u64 = 1024 * 1024;
/// Rapports de plantage conservés.
const MAX_REPORTS: usize = 20;

pub fn dir(config: &Path) -> PathBuf {
    config.join("rapports")
}

fn stamp() -> String {
    let s = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    // Date UTC lisible sans dépendance (algorithme des jours civils)
    let (days, rem) = (s / 86400, s % 86400);
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}_{:02}-{:02}-{:02}", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Ajoute une ligne au journal d'erreurs (rotation à 1 Mo).
pub fn log(config: &Path, line: &str) {
    let d = dir(config);
    let _ = std::fs::create_dir_all(&d);
    let path = d.join("journal.txt");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_LOG) {
        let _ = std::fs::rename(&path, d.join("journal.ancien.txt"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{} UTC  {}", stamp().replace('_', " "), line.replace('\n', " | "));
    }
}

/// Écrit un rapport de plantage ; renvoie son chemin.
pub fn crash_report(config: &Path, version: &str, what: &str) -> Option<PathBuf> {
    let d = dir(config);
    std::fs::create_dir_all(&d).ok()?;
    // Deux plantages dans la même seconde (deux fils) : le second n'efface pas le premier
    let base = stamp();
    let mut path = d.join(format!("plantage-{base}.txt"));
    let mut k = 2;
    while path.exists() && k < 100 {
        path = d.join(format!("plantage-{base}-{k}.txt"));
        k += 1;
    }
    let text = format!(
        "SendDirect {version}\nWindows {}\nDate (UTC) : {}\n\n{what}\n",
        std::env::consts::ARCH,
        stamp().replace('_', " ")
    );
    std::fs::write(&path, text).ok()?;
    prune(&d);
    Some(path)
}

/// Ne garde que les rapports les plus récents.
fn prune(d: &Path) {
    let Ok(rd) = std::fs::read_dir(d) else { return };
    let mut reports: Vec<PathBuf> =
        rd.flatten().map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("plantage-"))).collect();
    reports.sort();
    let extra = reports.len().saturating_sub(MAX_REPORTS);
    for p in reports.into_iter().take(extra) {
        let _ = std::fs::remove_file(p);
    }
}

/// Rapports écrits depuis le dernier appel (le dernier lancement s'est mal terminé).
pub fn new_reports(config: &Path) -> Vec<PathBuf> {
    let d = dir(config);
    let marker = d.join(".vu");
    let seen = std::fs::metadata(&marker).and_then(|m| m.modified()).ok();
    let Ok(rd) = std::fs::read_dir(&d) else { return vec![] };
    let mut out: Vec<PathBuf> = rd
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("plantage-"))
        .filter(|e| match (seen, e.metadata().and_then(|m| m.modified()).ok()) {
            (Some(s), Some(m)) => m > s,
            _ => seen.is_none(),
        })
        .map(|e| e.path())
        .collect();
    out.sort();
    let _ = std::fs::write(&marker, b"");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rapports() {
        let d = std::env::temp_dir().join(format!("tf-journal-{:x}", rand::random::<u64>()));
        assert!(new_reports(&d).is_empty());
        std::thread::sleep(std::time::Duration::from_millis(50));
        let p = crash_report(&d, "9.9.9", "panique : test").unwrap();
        assert!(std::fs::read_to_string(&p).unwrap().contains("panique : test"));
        assert_eq!(new_reports(&d), vec![p]);
        assert!(new_reports(&d).is_empty(), "un rapport n'est signalé qu'une fois");
        log(&d, "erreur\nsur deux lignes");
        assert!(std::fs::read_to_string(dir(&d).join("journal.txt")).unwrap().contains("erreur | sur deux lignes"));
        assert_eq!(stamp().len(), 19);
        let _ = std::fs::remove_dir_all(&d);
    }

    fn temp() -> PathBuf {
        std::env::temp_dir().join(format!("tf-journal-{:x}", rand::random::<u64>()))
    }

    #[test]
    fn horodatage() {
        let s = stamp();
        let b = s.as_bytes();
        assert_eq!((b[4], b[7], b[10], b[13], b[16]), (b'-', b'-', b'_', b'-', b'-'), "{s}");
        assert!(s.replace(['-', '_'], "").bytes().all(|c| c.is_ascii_digit()));
        let year: i32 = s[..4].parse().unwrap();
        assert!((2024..2200).contains(&year));
    }

    #[test]
    fn deux_plantages_la_meme_seconde() {
        let d = temp();
        let a = crash_report(&d, "1.0", "a").unwrap();
        let b = crash_report(&d, "1.0", "b").unwrap();
        assert_ne!(a, b);
        assert!(std::fs::read_to_string(&a).unwrap().contains("SendDirect 1.0"));
        assert!(std::fs::read_to_string(&b).unwrap().ends_with("b\n"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn rapports_limites() {
        let d = temp();
        std::fs::create_dir_all(dir(&d)).unwrap();
        for i in 0..30 {
            std::fs::write(dir(&d).join(format!("plantage-2000-01-01_00-00-{i:02}.txt")), b"x").unwrap();
        }
        std::fs::write(dir(&d).join("autre.txt"), b"x").unwrap();
        crash_report(&d, "1.0", "dernier").unwrap();
        let left: Vec<String> = std::fs::read_dir(dir(&d)).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        assert_eq!(left.iter().filter(|n| n.starts_with("plantage-")).count(), MAX_REPORTS);
        assert!(left.contains(&"autre.txt".to_string()), "les autres fichiers ne sont pas touchés");
        assert!(!left.contains(&"plantage-2000-01-01_00-00-00.txt".to_string()), "les plus anciens partent");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn journal_tourne_a_un_mo() {
        let d = temp();
        std::fs::create_dir_all(dir(&d)).unwrap();
        std::fs::write(dir(&d).join("journal.txt"), vec![b'x'; MAX_LOG as usize + 1]).unwrap();
        log(&d, "nouvelle ligne");
        assert!(std::fs::metadata(dir(&d).join("journal.ancien.txt")).unwrap().len() > MAX_LOG);
        let now = std::fs::read_to_string(dir(&d).join("journal.txt")).unwrap();
        assert!(now.contains("nouvelle ligne") && now.len() < 200);
        let _ = std::fs::remove_dir_all(&d);
    }
}
