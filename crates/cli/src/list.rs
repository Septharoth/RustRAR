use rustrar_core::ops::Selection;
use rustrar_core::read::Archive;
use rustrar_core::{Entry, Link, time};

use crate::console::{print_line, to_stderr};

fn checksum(e: &Entry) -> String {
    match (e.crc32, &e.hash) {
        (Some(c), _) => format!("{c:08X}"),
        (_, Some(h)) => h.chars().take(8).collect::<String>().to_uppercase(),
        _ => "????????".into(),
    }
}

/// The letters after `l` or `v`: `t` technical, `a` all, `b` bare names.
pub fn list(archive: &Archive, selection: &Selection, mode: &str, verbose: bool, show_comment: bool) -> usize {
    let entries: Vec<&Entry> = archive.entries().iter().filter(|e| selection.matches(e)).collect();
    if mode.contains('b') {
        entries.iter().for_each(|e| print_line(&e.path.replace('/', std::path::MAIN_SEPARATOR_STR)));
        return entries.len();
    }
    let info = archive.info();
    if let Some(comment) = info.comment.as_deref().filter(|_| show_comment) {
        print_line(&format!("\n{comment}"));
    }
    print_line(&format!("\nArchive: {}", archive.path.display()));
    let mut details = vec![info.description.clone()];
    let flags = [
        (info.solid, "solid"),
        (info.volumes > 1, "volumes"),
        (info.recovery_record, "recovery record"),
        (info.locked, "lock"),
        (info.encrypted_names, "encrypted headers"),
        (info.sfx_size > 0, "SFX"),
    ];
    details.extend(flags.into_iter().filter(|f| f.0).map(|f| f.1.to_string()));
    print_line(&format!("Details: {}\n", details.join(", ")));
    for warning in &info.warnings {
        to_stderr(&format!("Warning: {warning}"));
    }
    if mode.contains('t') || mode.contains('a') {
        technical(&entries);
        return entries.len();
    }

    let number = |n: Option<u64>| n.map_or("?".into(), |n| n.to_string());
    let rule = if verbose {
        "----------- ------------ ------------ -----  ---------- -----  --------  ----"
    } else {
        "----------- ------------  ---------- -----  ----"
    };
    if verbose {
        print_line(" Attributes         Size       Packed Ratio     Date    Time   Checksum  Name");
    } else {
        print_line(" Attributes         Size     Date    Time   Name");
    }
    print_line(rule);
    for e in &entries {
        let star = if e.encrypted { '*' } else { ' ' };
        let name = e.path.replace('/', std::path::MAIN_SEPARATOR_STR);
        let (attributes, when) = (e.attributes_text(), time::short(e.modified));
        if verbose {
            let ratio = e.ratio().map_or("-->".into(), |r| format!("{r}%"));
            print_line(&format!(
                "{star}{attributes:>10} {:>12} {:>12} {ratio:>5}  {when:<16}  {:<8}  {name}",
                number(e.size),
                number(e.packed),
                if e.is_dir { String::new() } else { checksum(e) }
            ));
        } else {
            print_line(&format!("{star}{attributes:>10} {:>12}  {when:<16}  {name}", number(e.size)));
        }
    }
    print_line(rule);
    let size: u64 = entries.iter().filter_map(|e| e.size).sum();
    if verbose {
        let packed: u64 = entries.iter().filter_map(|e| e.packed).sum();
        // Solid archives often don't say how each file was packed.
        let packed = if packed == 0 { info.file_size } else { packed };
        let ratio = if size == 0 { 0 } else { packed * 100 / size };
        print_line(&format!("{:>11} {size:>12} {packed:>12} {:>5}  {:28}{}", "", format!("{ratio}%"), "", entries.len()));
    } else {
        print_line(&format!("{:>11} {size:>12}  {:18}{}", "", "", entries.len()));
    }
    entries.len()
}

fn technical(entries: &[&Entry]) {
    for e in entries {
        let line = |label: &str, value: String| {
            if !value.is_empty() {
                print_line(&format!("{label:>12}: {value}"));
            }
        };
        line("Name", e.path.replace('/', std::path::MAIN_SEPARATOR_STR));
        let kind = match (&e.link, e.is_dir) {
            (Some(Link::Symbolic(_)), _) => "Symbolic link",
            (Some(Link::Hard(_)), _) => "Hard link",
            (Some(Link::Copy(_)), _) => "File reference",
            (None, true) => "Directory",
            _ => "File",
        };
        line("Type", kind.into());
        if let Some(Link::Symbolic(t) | Link::Hard(t) | Link::Copy(t)) = &e.link {
            line("Target", t.clone());
        }
        if !e.is_dir {
            line("Size", e.size.map(|s| s.to_string()).unwrap_or_default());
            line("Packed size", e.packed.map(|s| s.to_string()).unwrap_or_default());
            line("Ratio", e.ratio().map(|r| format!("{r}%")).unwrap_or_default());
        }
        line("mtime", time::long(e.modified));
        line("ctime", time::long(e.created));
        line("atime", time::long(e.accessed));
        line("Attributes", e.attributes_text());
        if !e.is_dir {
            line("CRC32", e.crc32.map(|c| format!("{c:08X}")).unwrap_or_default());
            line("Hash", e.hash.clone().unwrap_or_default());
        }
        line("Host OS", e.host.into());
        line("Compression", e.method.clone());
        if e.encrypted {
            line("Flags", "encrypted".into());
        }
        line("Comment", e.comment.clone().unwrap_or_default());
        print_line("");
    }
}
