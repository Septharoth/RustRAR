//! Damaged and hostile input must give errors: no panic, no endless loop, no runaway memory.

mod common;
use common::*;
use rustrar_core::control::Control;
use rustrar_core::format::Target;
use rustrar_core::ops::add::{AddOptions, add};
use rustrar_core::ops::test::test;
use rustrar_core::write::WriteOptions;
use rustrar_core::{Quiet, read};
use std::time::{Duration, Instant};

#[test]
fn random_damage() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    let mut tree = expected();
    tree.remove("noise.bin");
    plant(&src, &tree);
    let mut samples: Vec<(String, Vec<u8>)> = Vec::new();
    for name in ["rar5.rar", "rar4.rar", "rar5-solid.rar", "rar4-solid.rar", "rar5-p.rar", "rar4-hp.rar"] {
        samples.push((name.into(), std::fs::read(fixture(name)).unwrap()));
    }
    for target in Target::MULTI {
        let path = dir.path().join(format!("a.{}", target.extension()));
        let options = AddOptions { write: WriteOptions { target, ..Default::default() }, ..Default::default() };
        add(&path, files_in(&src), &options, &Quiet, &Control::new()).unwrap();
        samples.push((format!("a.{}", target.extension()), std::fs::read(path).unwrap()));
    }
    let rounds: u32 = std::env::var("FUZZ_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(40);
    let mut seed = 12345u64;
    let mut next = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n.max(1) as u64) as usize
    };
    for (name, data) in &samples {
        for round in 0..rounds {
            let mut bad = data.clone();
            // Headers are at the start or the end, and matter most.
            for _ in 0..1 + next(4) {
                let len = bad.len();
                let at = match next(3) {
                    0 => next(len.min(200)),
                    1 => len - 1 - next(len.min(200)),
                    _ => next(len),
                };
                bad[at] = next(256) as u8;
            }
            if round % 5 == 0 {
                bad.truncate(next(data.len()));
            }
            let path = dir.path().join(format!("bad-{name}"));
            std::fs::write(&path, &bad).unwrap();
            let started = Instant::now();
            if let Ok(mut a) = read::open(&path, Some("secret"), &Quiet) {
                let all = (0..a.entries().len()).collect();
                let _ = test(&mut a, &all, &Quiet, &Control::new());
            }
            let took = started.elapsed();
            assert!(took < Duration::from_secs(20), "{name} round {round} took {took:?}");
        }
    }
}
