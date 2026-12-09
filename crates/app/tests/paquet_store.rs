//! Manifeste du paquet Microsoft Store : erreurs que l'outil de Microsoft refuse
//! (vues seulement au moment de la publication, sur GitHub).

const MANIFEST: &str = include_str!("../../../packaging/msix/AppxManifest.xml");

/// Préfixes d'espaces de noms déclarés (`xmlns:uap3="…"` → `uap3`).
fn declared() -> Vec<&'static str> {
    MANIFEST.split("xmlns:").skip(1).filter_map(|s| s.split('=').next()).collect()
}

#[test]
fn espaces_de_noms_declares() {
    let decl = declared();
    // Chaque préfixe utilisé dans une balise est déclaré
    for tag in MANIFEST.split('<').skip(1) {
        let name = tag.trim_start_matches('/').split([' ', '>', '/', '\n', '\r']).next().unwrap_or("");
        if let Some((prefix, _)) = name.split_once(':') {
            assert!(decl.contains(&prefix), "préfixe « {prefix} » non déclaré ({name})");
        }
    }
    // Et ignorable par les versions de Windows qui ne le connaissent pas
    let ignorable = MANIFEST.split("IgnorableNamespaces=\"").nth(1).and_then(|s| s.split('"').next()).unwrap_or("");
    for p in decl.iter().filter(|p| p.starts_with("uap") || **p == "rescap") {
        assert!(ignorable.split(' ').any(|x| x == *p), "« {p} » absent de IgnorableNamespaces");
    }
}

#[test]
fn adresse_senddirect_valide() {
    // « Parameters » n'existe que sur uap3:Protocol (refusé sur uap:Protocol)
    let tags: Vec<&str> = MANIFEST.split('<').collect();
    for (i, tag) in tags.iter().enumerate().skip(1) {
        if tag.contains("Parameters=") {
            assert!(tag.starts_with("uap3:Protocol "), "balise n°{i} : Parameters seulement sur uap3:Protocol");
        }
        if tag.starts_with("uap3:Protocol") {
            assert!(tags[i - 1].starts_with("uap3:Extension "), "uap3:Protocol doit être dans uap3:Extension");
        }
    }
    assert!(MANIFEST.contains(r#"<uap3:Protocol Name="senddirect" Parameters="--action &quot;%1&quot;" />"#));
}

#[test]
fn valeurs_a_remplir() {
    for v in ["{{NOM}}", "{{EDITEUR}}", "{{VERSION}}", "{{EDITEUR_AFFICHE}}"] {
        assert!(MANIFEST.contains(v), "{v} attendu (rempli par creer-msix.ps1)");
    }
    assert!(MANIFEST.contains(r#"Executable="transfert-fichier.exe""#), "nom de l'exécutable publié");
}

/// Langues de la fiche du Store : celles de l'appli, l'anglais en premier (langue par défaut).
#[test]
fn langues_du_paquet() {
    const SCRIPT: &str = include_str!("../../../packaging/msix/creer-msix.ps1");
    let langs: Vec<&str> = MANIFEST.split("<Resource Language=\"").skip(1).filter_map(|s| s.split('"').next()).collect();
    assert_eq!(langs, ["en-US", "fr-FR", "es-ES", "zh-CN"]);
    // Les ressources du paquet sont créées pour les mêmes langues
    assert!(SCRIPT.contains(&format!("/dq {} ", langs.join("_"))), "makepri doit recevoir les langues du manifeste");
    // Une langue par langue de l'interface
    assert_eq!(langs.len(), tf_core::Lang::ALL.len());
}

/// GitHub ne fait plus que fabriquer le paquet du Store : aucune version publiée.
#[test]
fn github_fabrique_seulement_le_paquet() {
    const WORKFLOW: &str = include_str!("../../../.github/workflows/publier.yml");
    assert!(!WORKFLOW.contains("action-gh-release"), "plus de publication de version sur GitHub");
    assert!(!WORKFLOW.contains("tags:"), "les étiquettes ne déclenchent plus rien");
    assert!(WORKFLOW.contains("contents: read"), "droits en lecture seule");
    assert!(WORKFLOW.contains("creer-msix.ps1") && WORKFLOW.contains("upload-artifact"), "paquet fabriqué et mis à disposition");
    assert!(WORKFLOW.contains("cargo test"), "tests avant le paquet");
}

/// La politique de confidentialité (lien donné au Store) existe en anglais et en français.
#[test]
fn politique_de_confidentialite() {
    const EN: &str = include_str!("../../../PRIVACY.md");
    const FR: &str = include_str!("../../../CONFIDENTIALITE.md");
    for doc in [EN, FR] {
        assert!(doc.lines().next().unwrap_or("").contains("SendDirect"), "titre au nom de l'appli");
        assert!(!doc.contains("Transfert Fichier"), "ancien nom");
        assert!(doc.contains("github.com/Anthoo06/Files-Transfer/issues"), "contact");
    }
    assert!(EN.contains("(CONFIDENTIALITE.md)") && FR.contains("(PRIVACY.md)"), "liens entre les deux versions");
}
