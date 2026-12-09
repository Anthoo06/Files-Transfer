//! Essai : notification Windows avec « Accepter » et « Refuser ».
//! `cargo run -p tf-app --example notification`

use std::sync::Arc;
use std::time::Duration;

use tf_app::notify::{self, Notifier, OfferButtons};

fn main() {
    notify::register_actions().expect("inscription");
    let n = Notifier::start(Arc::new(|| {}));
    let url = |v: &str| format!("{}:{v}/1/essai", notify::SCHEME);
    n.show_offer(
        "bob veut vous envoyer un fichier",
        "« Photos Lisbonne.zip » (18 Mo)",
        OfferButtons { accept: url("accepter"), decline: url("refuser"), open: url("ouvrir"), accept_label: "Accepter".into(), decline_label: "Refuser".into() },
    );
    std::thread::sleep(Duration::from_secs(3));
    println!("notifications affichées : {}", n.shown());
}
