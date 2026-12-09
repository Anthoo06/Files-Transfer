//! Chaque texte fixe de l'interface (`tr("…")`, `trf("…")`) a sa traduction.

use std::sync::Mutex;

use tf_core::i18n::{self, Lang};

// La langue est globale : un test à la fois
static LANGUE: Mutex<()> = Mutex::new(());

const SOURCES: [&str; 2] = [include_str!("../src/lib.rs"), include_str!("../src/theme.rs")];

/// Les littéraux passés à `tr(` ou `trf(` dans le code.
fn texts() -> Vec<String> {
    let mut out = Vec::new();
    for src in SOURCES {
        for pat in ["tr(\"", "trf(\""] {
            let mut rest = src;
            while let Some(i) = rest.find(pat) {
                let before = rest[..i].chars().last();
                rest = &rest[i + pat.len()..];
                if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                    continue;
                }
                let mut s = String::new();
                let mut chars = rest.chars();
                while let Some(c) = chars.next() {
                    match c {
                        '\\' => s.push(chars.next().unwrap_or('\\')),
                        '"' => break,
                        c => s.push(c),
                    }
                }
                out.push(s);
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

#[test]
fn textes_de_l_interface_traduits() {
    let _l = LANGUE.lock().unwrap_or_else(|e| e.into_inner());
    let all = texts();
    assert!(all.len() > 150, "trop peu de textes trouvés : {}", all.len());
    i18n::set(Lang::Zh);
    let missing: Vec<&String> = all.iter().filter(|s| s.chars().filter(|c| c.is_alphabetic()).count() > 2 && i18n::tr(s) == s.as_str()).collect();
    i18n::set(Lang::Fr);
    assert!(missing.is_empty(), "sans traduction : {missing:#?}");
}

#[test]
fn menu_des_amis_traduit() {
    let _l = LANGUE.lock().unwrap_or_else(|e| e.into_inner());
    for (l, want) in [(Lang::En, "Remove {} from your friends?"), (Lang::Es, "¿Eliminar a {} de tus amigos?")] {
        i18n::set(l);
        assert_eq!(i18n::tr("Supprimer {} de vos amis ?"), want);
        assert_eq!(i18n::trf("Renommer {}", &[&"gab"]), if l == Lang::En { "Rename gab" } else { "Cambiar el nombre de gab" });
    }
    i18n::set(Lang::Fr);
    assert_eq!(i18n::tr("Supprimer des amis"), "Supprimer des amis");
}
