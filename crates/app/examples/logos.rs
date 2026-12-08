//! Logos du paquet Microsoft Store (MSIX), dessinés comme l'icône de l'application.
//!
//! `cargo run -p tf-app --example logos -- packaging/msix/Assets`

use std::path::Path;

/// Icône `icon`×`icon` centrée sur une image `w`×`h` transparente.
fn canvas(w: u32, h: u32, icon: u32) -> Vec<u8> {
    let src = tf_app::notify::icon_rgba(icon);
    let mut out = vec![0u8; (w * h * 4) as usize];
    let (ox, oy) = ((w - icon) / 2, (h - icon) / 2);
    for y in 0..icon {
        for x in 0..icon {
            let s = ((y * icon + x) * 4) as usize;
            let d = (((y + oy) * w + x + ox) * 4) as usize;
            out[d..d + 4].copy_from_slice(&src[s..s + 4]);
        }
    }
    out
}

fn save(dir: &Path, name: &str, w: u32, h: u32, rgba: &[u8]) {
    let f = std::fs::File::create(dir.join(name)).unwrap();
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().unwrap().write_image_data(rgba).unwrap();
    println!("{name} ({w}×{h})");
}

fn main() {
    let dir = std::env::args().nth(1).expect("dossier de sortie");
    let dir = Path::new(&dir);
    std::fs::create_dir_all(dir).unwrap();
    // Barre des tâches, menu Démarrer, liste des applications
    save(dir, "Square44x44Logo.png", 44, 44, &canvas(44, 44, 44));
    save(dir, "Square44x44Logo.scale-200.png", 88, 88, &canvas(88, 88, 88));
    for t in [16, 24, 32, 48, 256] {
        save(dir, &format!("Square44x44Logo.targetsize-{t}_altform-unplated.png"), t, t, &canvas(t, t, t));
    }
    // Vignettes du menu Démarrer : l'icône avec de la marge
    save(dir, "Square150x150Logo.png", 150, 150, &canvas(150, 150, 96));
    save(dir, "Square150x150Logo.scale-200.png", 300, 300, &canvas(300, 300, 192));
    save(dir, "Wide310x150Logo.png", 310, 150, &canvas(310, 150, 96));
    save(dir, "Wide310x150Logo.scale-200.png", 620, 300, &canvas(620, 300, 192));
    // Logo du paquet (page « Applications » de Windows)
    save(dir, "StoreLogo.png", 50, 50, &canvas(50, 50, 50));
    save(dir, "StoreLogo.scale-200.png", 100, 100, &canvas(100, 100, 100));
}
