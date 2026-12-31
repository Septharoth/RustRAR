//! Explorer starts a program from its menu once for every selected file. The first of these
//! processes collects the files of the others, which then end.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

const QUIET: Duration = Duration::from_millis(350);

/// Returns all files, or `None` if another process takes care of them.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn gather(key: &str, files: Vec<PathBuf>) -> Option<Vec<PathBuf>> {
    // Without a private folder, each process does its own files.
    let Ok(user) = rustrar_core::platform::private_temp() else { return Some(files) };
    gather_in(&user.join(format!("batch-{key}")), files)
}

fn gather_in(folder: &std::path::Path, files: Vec<PathBuf>) -> Option<Vec<PathBuf>> {
    let lock = folder.join("lock");
    // Left behind by a crash.
    let stale = |p: &std::path::Path| {
        let age = p.metadata().and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok());
        age.is_some_and(|a| a > Duration::from_secs(30))
    };
    if stale(&lock) {
        let _ = fs::remove_dir_all(folder);
    }
    if fs::create_dir_all(folder).is_err() {
        return Some(files);
    }
    let own = folder.join(format!("{:016x}.files", rand::random::<u64>()));
    let temp = own.with_extension("part");
    // A list that can't be passed on is done here.
    let Ok(text) = serde_json::to_vec(&files) else { return Some(files) };
    if fs::write(&temp, text).and_then(|_| fs::rename(&temp, &own)).is_err() {
        return Some(files);
    }
    if fs::File::create_new(&lock).is_err() {
        return None;
    }
    // Wait until nothing new has come for a moment.
    let read = || -> Vec<PathBuf> {
        let list = fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path());
        list.filter(|p| p.extension().is_some_and(|e| e == "files")).collect()
    };
    let mut count = 0;
    loop {
        std::thread::sleep(QUIET);
        let now = read().len();
        if now == count {
            break;
        }
        count = now;
    }
    let mut all: Vec<PathBuf> = Vec::new();
    for file in read() {
        if let Some(list) = fs::read(&file).ok().and_then(|d| serde_json::from_slice::<Vec<PathBuf>>(&d).ok()) {
            all.extend(list);
        }
    }
    let _ = fs::remove_dir_all(folder);
    all.sort();
    all.dedup();
    Some(if all.is_empty() { files } else { all })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_process_gets_all_files() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("batch");
        let results: Vec<Option<Vec<PathBuf>>> = std::thread::scope(|s| {
            let threads: Vec<_> = (0..8)
                .map(|i| {
                    let folder = &folder;
                    s.spawn(move || {
                        std::thread::sleep(Duration::from_millis(i * 20));
                        gather_in(folder, vec![format!("file{i}").into()])
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let winners: Vec<_> = results.into_iter().flatten().collect();
        assert_eq!(winners.len(), 1);
        assert_eq!(winners[0].len(), 8);
        assert!(!folder.exists());
    }
}
