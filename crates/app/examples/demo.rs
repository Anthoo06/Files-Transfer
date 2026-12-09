//! Démo scriptée de l'interface : des comptes de test reliés en direct sur ce PC
//! (alice dans la fenêtre, les autres sans interface) et des captures d'écran.
//!
//! `cargo run -p tf-app --example demo -- <dossier des captures>`

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use tf_app::App;
use tf_core::{Cmd, ConnState, Core, Dir, Halo, HaloTheme, LookMode, Model, Presence, Settings, Status, Theme};

#[derive(Default)]
struct Script {
    shot: Option<PathBuf>,
    select: Option<String>,
    settings: Option<bool>,
    /// Paramètres › Apparence avec ces réglages
    appearance: Option<Settings>,
    /// Éditeur de halos avec ces halos
    editor: Option<Vec<Halo>>,
    /// Panneau à ouvrir (voir App::demo_panel)
    panel: Option<String>,
    friends: Option<(bool, bool)>,
    update: bool,
    /// Choix du statut ouvert ou fermé
    status: Option<bool>,
    /// Message en cours d'écriture : titre, description, pièces jointes (`None` : vide)
    text: Option<Option<(String, String, Vec<PathBuf>)>>,
    quit: bool,
}

struct Demo {
    app: App,
    script: Arc<Mutex<Script>>,
}

impl eframe::App for Demo {
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.app.logic(ctx, frame);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        {
            let mut s = self.script.lock().unwrap();
            if let Some(name) = s.select.take() {
                self.app.select(&name);
            }
            if let Some((open, adding)) = s.friends.take() {
                self.app.open_friends(open, adding);
            }
            if std::mem::take(&mut s.update) {
                self.app.demo_update(&ctx);
            }
            if let Some(open) = s.settings.take() {
                self.app.open_settings(open);
            }
            if let Some(st) = s.appearance.take() {
                self.app.demo_appearance(st);
            }
            if let Some(h) = s.editor.take() {
                self.app.demo_editor(h);
            }
            if let Some(draft) = s.text.take() {
                self.app.demo_text(draft);
            }
            if let Some(open) = s.status.take() {
                self.app.demo_status_menu(open);
            }
            if let Some(panel) = s.panel.take() {
                self.app.demo_panel(&panel);
            }
            if let Some(path) = s.shot.take() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| save_png(&path, &img))));
            }
            if s.quit {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        self.app.ui(ui, frame);
        ctx.request_repaint_after(Duration::from_millis(100));
    }

    fn on_exit(&mut self) {
        eframe::App::on_exit(&mut self.app);
    }
}

fn save_png(path: &Path, img: &egui::ColorImage) {
    let f = std::fs::File::create(path).unwrap();
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), img.resolution()[0] as u32, img.resolution()[1] as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut w = enc.write_header().unwrap();
    w.write_image_data(img.as_raw()).unwrap();
    println!("capture : {}", path.display());
}

fn client(root: &Path, name: &str, repaint: Arc<dyn Fn() + Send + Sync>) -> Core {
    let cfg = root.join(name);
    let s = Settings { local_only: true, download_dir: root.join(name).join("recus"), theme: Theme::Horizon, ..Settings::default() };
    s.save(&cfg).unwrap();
    Core::start(cfg, repaint)
}

fn wait(core: &Core, what: &str, f: impl Fn(&Model) -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    while !f(&core.model.lock().unwrap()) {
        assert!(Instant::now() < end, "délai dépassé : {what}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn main() -> eframe::Result {
    // SAFETY : au démarrage, avant tout autre fil d'exécution
    unsafe { std::env::set_var("TF_SANS_MAJ", "1") };
    let out = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| "captures".into()));
    std::fs::create_dir_all(&out).unwrap();
    let root = std::env::temp_dir().join(format!("tf-demo-{:x}", rand_u64()));

    let script = Arc::new(Mutex::new(Script::default()));
    let s2 = script.clone();
    let root2 = root.clone();
    // TF_DEMO_TAILLE=1440x810 : captures plus grandes (fiche du Microsoft Store)
    let mut options = tf_app::native_options();
    if let Some((w, h)) = std::env::var("TF_DEMO_TAILLE").ok().and_then(|t| {
        let (w, h) = t.split_once('x')?;
        Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?))
    }) {
        options.viewport = options.viewport.with_inner_size([w, h]);
    }
    eframe::run_native(
        "Transfert Fichier (démo)",
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            let alice = client(&root2, "alice", Arc::new(move || ctx.request_repaint()));
            let a2 = alice.clone();
            std::thread::spawn(move || run_script(a2, &root2, &out, s2));
            Ok(Box::new(Demo { app: App::new(&cc.egui_ctx, alice), script }))
        }),
    )?;
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

fn rand_u64() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64
}

/// `a` crée son lien d'ami, `b` le colle, `a` accepte (ou non).
fn befriend(a: &Core, b: &Core, b_name: &str, accept: bool) {
    a.model.lock().unwrap().invite = None;
    a.send(Cmd::CreateInvite);
    wait(a, "lien", |m| m.invite.is_some());
    let link = a.model.lock().unwrap().invite.clone().unwrap().0;
    b.send(Cmd::AddFriend(link));
    wait(a, "demande", |m| m.requests_in.iter().any(|r| r.name == b_name));
    if accept {
        a.send(Cmd::RespondRequest { user: b_name.into(), accept: true });
        wait(b, "ami", |m| m.friends.iter().any(|f| f.online));
    }
}

fn run_script(alice: Core, root: &Path, out: &Path, script: Arc<Mutex<Script>>) {
    let set = |f: &dyn Fn(&mut Script)| f(&mut script.lock().unwrap());
    let shot = |name: &str| {
        let p = out.join(name);
        set(&|s| s.shot = Some(p.clone()));
        std::thread::sleep(Duration::from_millis(700));
    };
    let none: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
    let bob = client(root, "bob", none.clone());
    let chloe = client(root, "chloe", none.clone());
    let dina = client(root, "dina", none);
    std::thread::sleep(Duration::from_millis(800));
    shot("1-connexion.png");

    for (c, u) in [(&alice, "alice"), (&bob, "bob"), (&chloe, "chloe"), (&dina, "dina")] {
        c.send(Cmd::Register { user: u.into(), pass: format!("motdepasse-{u}"), remember: false });
    }
    for c in [&alice, &bob, &chloe, &dina] {
        wait(c, "inscription", |m| m.me.is_some() && m.conn == ConnState::Connected);
    }
    std::thread::sleep(Duration::from_millis(500));
    shot("2-bienvenue.png");
    // Amis : bob et dina ; chloé attend une réponse
    befriend(&alice, &bob, "bob", true);
    befriend(&alice, &dina, "dina", true);
    befriend(&alice, &chloe, "chloe", false);
    dina.send(Cmd::Shutdown); // dina apparaît hors ligne
    // Fichiers : un petit déjà reçu par bob, un gros en cours, un entrant à accepter
    let files = root.join("fichiers");
    std::fs::create_dir_all(&files).unwrap();
    let small = files.join(en("Photos Lisbonne.zip", "Lisbon photos.zip"));
    std::fs::write(&small, vec![7u8; 18 * 1024 * 1024]).unwrap();
    let big = files.join(en("Montage vacances 4K.mp4", "Holiday edit 4K.mp4"));
    std::fs::File::create(&big).unwrap().set_len(6 * 1024 * 1024 * 1024).unwrap();
    // Nom très long : il est coupé à l'écran, les boutons restent visibles
    let doc = files.join(en("Devis cuisine - version finale corrigée après la visite, avec les options plan de travail et électroménager.pdf", "Kitchen quote - final version revised after the visit, with worktop and appliance options.pdf"));
    std::fs::write(&doc, vec![1u8; 2_400_000]).unwrap();

    let accept_next = |n: usize| {
        wait(&bob, "offre", |m| m.transfers.iter().filter(|t| t.dir == Dir::In).count() >= n && m.transfers.iter().any(|t| t.status == Status::Incoming));
        let id = bob.model.lock().unwrap().transfers.iter().find(|t| t.status == Status::Incoming).unwrap().id;
        bob.send(Cmd::Accept { id, dest: None });
        id
    };
    alice.send(Cmd::Send { to: "bob".into(), paths: vec![small] });
    let id = accept_next(1);
    wait(&alice, "envoi terminé", |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Done));
    alice.send(Cmd::Send { to: "bob".into(), paths: vec![big] });
    accept_next(2);
    bob.send(Cmd::Send { to: "alice".into(), paths: vec![doc] });
    wait(&alice, "offre reçue", |m| m.transfers.iter().any(|t| t.status == Status::Incoming));

    set(&|s| s.select = Some("bob".into()));
    std::thread::sleep(Duration::from_millis(1800));
    shot("3-principal.png");

    // Bob s'est mis « absent » : sa pastille et son statut changent chez alice
    bob.send(Cmd::SetPresence(Presence::Away));
    wait(&alice, "statut de bob", |m| m.friends.iter().any(|f| f.name == "bob" && f.presence == Presence::Away));
    set(&|s| s.friends = Some((true, true)));
    std::thread::sleep(Duration::from_millis(700));
    shot("4-amis.png");
    set(&|s| s.friends = Some((false, false)));
    std::thread::sleep(Duration::from_millis(400));
    // Message reçu de bob avec deux pièces jointes, et un message prêt à partir vers bob et dina
    let (p1, p2) = (files.join("IMG_2041.jpg"), files.join("IMG_2042.jpg"));
    std::fs::write(&p1, vec![3u8; 3_200_000]).unwrap();
    std::fs::write(&p2, vec![4u8; 2_900_000]).unwrap();
    bob.send(Cmd::SendMessage {
        to: "alice".into(),
        title: en("Photos de Lisbonne", "Lisbon photos").into(),
        body: en("Les deux meilleures du dernier soir. Le reste de l'album : https://photos.exemple.fr/lisbonne-2026", "The two best ones from the last evening. The rest of the album: https://photos.example.com/lisbon-2026").into(),
        paths: vec![p1.clone(), p2.clone()],
    });
    wait(&alice, "message reçu", |m| m.texts.iter().any(|t| t.items.len() == 2 && t.items.iter().all(|i| m.transfers.iter().any(|x| x.id == *i))));
    set(&|s| s.select = Some("bob+dina".into()));
    set(&|s| s.text = Some(Some((en("Rendez-vous samedi", "See you Saturday").into(), en("10 h devant la gare, j'ai mis le plan et les billets.", "10 am at the station, I attached the map and the tickets.").into(), vec![p1.clone(), files.join(en("Photos Lisbonne.zip", "Lisbon photos.zip"))]))));
    std::thread::sleep(Duration::from_millis(800));
    shot("message-a-ecrire.png");
    set(&|s| s.text = Some(None));
    std::thread::sleep(Duration::from_millis(500));
    shot("message-recu.png");
    set(&|s| s.select = Some("bob".into()));
    std::thread::sleep(Duration::from_millis(300));
    // Choix du statut (clic sur son avatar)
    set(&|s| s.status = Some(true));
    std::thread::sleep(Duration::from_millis(600));
    shot("statut-menu.png");
    set(&|s| s.status = Some(false));
    std::thread::sleep(Duration::from_millis(300));

    // Apparence : halos (prêts ou personnels) ou une couleur
    let halos = vec![
        Halo { x: 0.12, y: 0.10, size: 520.0, color: [139, 92, 246] },
        Halo { x: 0.92, y: 0.45, size: 380.0, color: [236, 72, 153] },
        Halo { x: 0.45, y: 1.0, size: 760.0, color: [34, 211, 238] },
        Halo { x: 0.70, y: 0.85, size: 180.0, color: [251, 146, 60] },
    ];
    let base = alice.model.lock().unwrap().settings.clone();
    let mut st = base.clone();
    st.theme = Theme::Aurore;
    st.look.saved = vec![HaloTheme { name: en("Soirée", "Evening").into(), halos: halos.clone() }];
    set(&|s| s.appearance = Some(st.clone()));
    std::thread::sleep(Duration::from_millis(700));
    shot("apparence-1-halos.png");
    set(&|s| s.editor = Some(halos.clone()));
    std::thread::sleep(Duration::from_millis(700));
    shot("apparence-2-editeur.png");
    set(&|s| s.settings = Some(false));
    std::thread::sleep(Duration::from_millis(300));
    // Le thème personnel appliqué
    let mut mine = st.clone();
    mine.look.custom = Some(0);
    alice.send(Cmd::SaveSettings(mine.clone()));
    std::thread::sleep(Duration::from_millis(700));
    shot("apparence-3-theme-perso.png");
    // Couleur pour toute l'application
    let mut col = mine.clone();
    col.look.mode = LookMode::Couleur;
    col.look.color = [16, 185, 129];
    set(&|s| s.appearance = Some(col.clone()));
    std::thread::sleep(Duration::from_millis(700));
    shot("apparence-4-couleur.png");
    set(&|s| s.settings = Some(false));
    alice.send(Cmd::SaveSettings(col.clone()));
    std::thread::sleep(Duration::from_millis(700));
    shot("apparence-5-couleur-app.png");
    // Thème clair : réglage, puis toute l'application (écran principal, amis, message)
    let mut light = mine.clone();
    light.look.mode = LookMode::Clair;
    light.look.color = [37, 99, 235];
    set(&|s| s.settings = Some(true));
    set(&|s| s.appearance = Some(light.clone()));
    std::thread::sleep(Duration::from_millis(700));
    shot("clair-1-reglage.png");
    set(&|s| s.settings = Some(false));
    alice.send(Cmd::SaveSettings(light.clone()));
    std::thread::sleep(Duration::from_millis(700));
    shot("clair-2-principal.png");
    set(&|s| s.friends = Some((true, false)));
    std::thread::sleep(Duration::from_millis(700));
    shot("clair-3-amis.png");
    set(&|s| s.friends = Some((false, false)));
    set(&|s| s.panel = Some("supprimer:bob".to_string()));
    std::thread::sleep(Duration::from_millis(700));
    shot("clair-4-confirmation.png");
    set(&|s| s.panel = Some("rien".to_string()));
    alice.send(Cmd::SaveSettings(base.clone()));
    std::thread::sleep(Duration::from_millis(400));

    // Chaque panneau (« panneau-*.png »)
    for panel in ["general", "apparence", "compte", "historique", "ami:bob", "menu:bob", "renommer:bob", "supprimer:bob"] {
        set(&|s| s.panel = Some(panel.to_string()));
        std::thread::sleep(Duration::from_millis(700));
        shot(&format!("panneau-{}.png", panel.replace(':', "-")));
    }
    set(&|s| s.panel = Some("rien".to_string()));
    std::thread::sleep(Duration::from_millis(300));
    // TF_DEMO_COURT : s'arrête là (captures de chaque langue)
    if std::env::var_os("TF_DEMO_COURT").is_some() {
        for c in [&bob, &chloe] {
            c.send(Cmd::Shutdown);
        }
        std::thread::sleep(Duration::from_millis(800));
        set(&|s| s.quit = true);
        return;
    }

    set(&|s| s.update = true);
    std::thread::sleep(Duration::from_millis(500));
    shot("9-mise-a-jour.png");

    set(&|s| s.settings = Some(true));
    std::thread::sleep(Duration::from_millis(500));
    shot("5-parametres.png");
    set(&|s| s.settings = Some(false));

    // Chaque ambiance sur l'écran principal (« ambiance-NN-nom.png »)
    let themes = [
        (Theme::Aurore, "aurore"),
        (Theme::Crepuscule, "crepuscule"),
        (Theme::Abysse, "abysse"),
        (Theme::Sable, "sable"),
        (Theme::Foret, "foret"),
        (Theme::Braise, "braise"),
        (Theme::Constellation, "constellation"),
        (Theme::Neon, "neon"),
        (Theme::Lagon, "lagon"),
        (Theme::Galaxie, "galaxie"),
    ];
    for (i, (theme, name)) in themes.into_iter().enumerate() {
        let mut st = alice.model.lock().unwrap().settings.clone();
        st.theme = theme;
        alice.send(Cmd::SaveSettings(st));
        std::thread::sleep(Duration::from_millis(700));
        shot(&format!("ambiance-{:02}-{name}.png", i + 2));
    }
    // Paramètres ouverts : le sélecteur d'ambiance (Galaxie choisie)
    set(&|s| s.settings = Some(true));
    std::thread::sleep(Duration::from_millis(600));
    shot("ambiance-choix.png");
    set(&|s| s.settings = Some(false));
    std::thread::sleep(Duration::from_millis(300));

    // Fermeture pendant le gros envoi : l'application demande confirmation,
    // et la mise en veille est retenue
    set(&|s| s.quit = true);
    std::thread::sleep(Duration::from_millis(800));
    shot("10-fermeture.png");
    if let Ok(o) = std::process::Command::new("powercfg").arg("/requests").output() {
        println!("powercfg : {}", String::from_utf8_lossy(&o.stdout));
    }
    // Les autres partent : plus rien en cours, la fenêtre se ferme
    for c in [&bob, &chloe] {
        c.send(Cmd::Shutdown);
    }
}

/// Contenu de la démo dans la langue des captures (TF_LANGUE=en : anglais).
fn en(fr: &'static str, english: &'static str) -> &'static str {
    if std::env::var("TF_LANGUE").is_ok_and(|l| l == "en") {
        english
    } else {
        fr
    }
}
