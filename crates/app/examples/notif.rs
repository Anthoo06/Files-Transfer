//! Essai manuel : enregistre l'icône en PNG et affiche une notification Windows.
//! `cargo run -p tf-app --example notif -- <dossier de sortie>`

use std::sync::Arc;

fn main() {
    let out = std::env::args().nth(1).map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
    for n in [256u32, 32] {
        let f = std::fs::File::create(out.join(format!("icone-{n}.png"))).unwrap();
        let mut e = png::Encoder::new(f, n, n);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        e.write_header().unwrap().write_image_data(&tf_app::notify::icon_rgba(n)).unwrap();
    }
    let n = tf_app::notify::Notifier::start(Arc::new(|| println!("clic")));
    std::thread::sleep(std::time::Duration::from_millis(300));
    n.show("alice veut vous envoyer un dossier", "« Vacances été » (1.2 Go)");
    std::thread::sleep(std::time::Duration::from_secs(2));
    println!("notifications acceptées par Windows : {}", n.shown());
    std::thread::sleep(std::time::Duration::from_secs(4));
}
