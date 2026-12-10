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
    // (Pas de fiche chinoise sur le Store : l'appli reste traduite en chinois)
    assert_eq!(langs, ["en-US", "fr-FR", "es-ES"]);
    // Les ressources du paquet sont créées pour les mêmes langues
    assert!(SCRIPT.contains(&format!("/dq {} ", langs.join("_"))), "makepri doit recevoir les langues du manifeste");
    assert!(langs.len() <= tf_core::Lang::ALL.len(), "seulement des langues que l'appli parle");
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
        assert!(doc.lines().next().unwrap_or("").contains("DirectSend"), "titre au nom de l'appli");
        assert!(!doc.contains("Transfert Fichier"), "ancien nom");
        assert!(doc.contains("github.com/Anthoo06/Files-Transfer/issues"), "contact");
    }
    assert!(EN.contains("(CONFIDENTIALITE.md)") && FR.contains("(PRIVACY.md)"), "liens entre les deux versions");
}

/// L'appli s'appelle DirectSend partout où on la voit ; les noms techniques d'avant
/// restent, pour ne rien casser chez ceux qui l'ont déjà.
#[test]
fn nom_de_l_appli() {
    const LIB: &str = include_str!("../src/lib.rs");
    const NOTIFY: &str = include_str!("../src/notify.rs");
    const THEME: &str = include_str!("../src/theme.rs");
    const I18N: &str = include_str!("../../core/src/i18n.rs");
    assert_eq!(MANIFEST.matches("DirectSend – PC to PC Transfer").count(), 2, "nom du paquet et de la tuile");
    assert!(!MANIFEST.contains("SendDirect"), "ancien nom dans le manifeste");
    for (f, src) in [("lib.rs", LIB), ("theme.rs", THEME), ("i18n.rs", I18N)] {
        assert!(!src.contains("SendDirect"), "ancien nom affiché dans {f}");
    }
    assert!(LIB.contains(".with_title(\"DirectSend\")"), "titre de la fenêtre");
    // Gardés : adresse des boutons de notification, identifiant Windows, clés du clic droit
    assert!(MANIFEST.contains(r#"Protocol Name="senddirect""#));
    assert!(NOTIFY.contains(r#"AUMID: &str = "SendDirect.App""#));
    assert!(NOTIFY.contains(r"shell\SendDirect"));
    // Une autre copie ouverte sous l'ancien nom est encore reconnue
    assert!(NOTIFY.contains(r#""DirectSend" | "SendDirect" | "Transfert Fichier""#));
}
