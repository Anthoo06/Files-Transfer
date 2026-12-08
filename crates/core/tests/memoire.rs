//! Test de mémoire : 3 transferts de 1 Go, la mémoire doit rester stable.
//! Lancer : cargo test --release -p tf-core --test memoire -- --ignored --nocapture

mod common;

use std::time::Instant;

use common::*;
use tf_core::{Cmd, Dir, Status};

#[cfg(windows)]
fn memory_mb() -> f64 {
    // Mémoire de travail du processus (PowerShell évité : lecture directe par tasklist)
    let pid = std::process::id();
    let out = std::process::Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"]).output().unwrap();
    let s = String::from_utf8_lossy(&out.stdout);
    let field = s.split("\",\"").last().unwrap_or("0");
    let digits: String = field.chars().filter(|c| c.is_ascii_digit()).collect();
    digits.parse::<f64>().unwrap_or(0.0) / 1024.0
}

#[cfg(not(windows))]
fn memory_mb() -> f64 {
    0.0
}

#[test]
#[ignore]
fn gros_transfert_memoire_stable() {
    let root = temp_dir("mem");
    let (a, b) = (client(&root, "alice"), client(&root, "bob"));
    register(&a, "alice");
    register(&b, "bob");
    befriend(&a, "alice", &b, "bob");

    let src = root.join("gros.bin");
    let size = 1024 * 1024 * 1024u64;
    make_file(&src, size);

    let t0 = Instant::now();
    let mut mems = Vec::new();
    for round in 0..3 {
        a.send(Cmd::Send { to: "bob".into(), paths: vec![src.clone()] });
        wait(&b, "offre", 10, |m| m.transfers.iter().any(|t| t.dir == Dir::In && t.status == Status::Incoming));
        let id = b.model.lock().unwrap().transfers.iter().find(|t| t.status == Status::Incoming).unwrap().id;
        let start = Instant::now();
        b.send(Cmd::Accept { id, dest: None });
        wait(&b, "reçu", 600, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Done));
        wait(&a, "confirmé", 30, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Done));
        let secs = start.elapsed().as_secs_f64();
        let mem = memory_mb();
        mems.push(mem);
        println!("MESURE tour {} : 1 Go en {:.1} s ({:.0} Mo/s), mémoire {:.0} Mo", round + 1, secs, size as f64 / secs / 1048576.0, mem);
        let p = b.model.lock().unwrap().transfers.iter().find(|t| t.id == id).unwrap().path.clone().unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().len(), size);
        std::fs::remove_file(&p).unwrap();
        a.send(Cmd::ClearFinished);
        b.send(Cmd::ClearFinished);
    }
    println!("MESURE total : {:.1} s", t0.elapsed().as_secs_f64());
    if mems[0] > 0.0 {
        assert!(mems[2] < mems[0] * 1.5 + 50.0, "la mémoire ne doit pas grimper d'un tour à l'autre : {mems:?}");
    }
    shutdown(&[&a, &b]);
    let _ = std::fs::remove_dir_all(&root);
}
