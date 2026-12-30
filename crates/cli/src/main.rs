//! `rustrar`, a command line that takes RAR's commands and switches.

mod args;
mod console;
mod list;

use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use args::{Args, Password, RecoveryVolumes};
use console::Console;
use rustrar_core::control::{Control, Host};
use rustrar_core::format::Target;
use rustrar_core::ops::add::{self, AddMode, DeleteAfter};
use rustrar_core::ops::extract::Overwrite;
use rustrar_core::ops::repair::Repaired;
use rustrar_core::ops::scan::Recurse;
use rustrar_core::ops::{self, Selection, benchmark::Benchmark, find::Query};
use rustrar_core::read::{self, Archive, Sink};
use rustrar_core::sfx::{self, SfxConfig};
use rustrar_core::write::{Sfx, SourceFile};
use rustrar_core::{Entry, Error, Result, mask, names, par2};

const NO_FILES: i32 = 10;

const HELP: &str = "\
Usage:  rustrar <command> -<switches> <archive> <files> <@lists> <folder\\>

Commands
  a             Add files to an archive            m[f]          Move to an archive [files only]
  u             Update files in an archive         f             Freshen files in an archive
  x             Extract files with full path       e             Extract files without paths
  l[t,b]        List contents [technical, bare]    v[t,b]        List contents verbosely
  t             Test an archive                    p             Print files to standard output
  d             Delete files from an archive       rn            Rename files in an archive
  c             Add a comment from -z or input     cw            Write the comment to a file
  i[c,h,t]=<s>  Find a string in archives          ch            Change archive parameters
  r             Repair an archive                  convert       Convert: <from> <to>
  rr[N]         Add recovery data [N percent]      rv[N]         Add data to restore N volumes
  rc            Restore missing volumes            s[name], s-   Make or undo a self-extracting archive
  bench         Measure speed                      formats       List what can be opened and created

Switches
  -p[password]  Encrypt or decrypt                 -hp[password] Encrypt names too (7z)
  -m<0..5>      Compression level [3]              -md<size>     Dictionary size
  --method=<m>  LZMA2, Zstd, Deflate, PPMd...      -mt<threads>  Number of threads
  -af<format>   Format, whatever the extension     -v<size>[k,m,g] Split into volumes
  -s, -s-       Solid archive, or not (7z)         -ms[list]     Store these types uncompressed
  -r, -r-, -r0  Recurse subfolders                 -ep, -ep1..3  Names without, or with fuller paths
  -x<mask>, -x@<list>  Exclude files               -n<mask>, -n@<list>  Only include these
  -ap<path>     Set the path inside the archive    -op<path>     Folder to extract to
  -ad           Extract to a folder named after    --smart       Same, if there isn't one folder
                the archive                                      in the archive already
  -o+, -o-, -or Overwrite, skip, or rename         -y            Answer yes to everything
  -u, -f, -as   Update, freshen, synchronize       -t            Test after archiving
  -df, -dr, -dw Delete, recycle or wipe files      -kb           Keep damaged files
                after archiving
  -ta, -tb<date>  Modified after, before a date    -tn, -to<time>  Newer, older than a period
  -sl, -sm<size>  Smaller, larger than a size      -e[+]<attr>   Exclude or require attributes
  -rr[N]        Add recovery data to it            -sfx[name]    Create a self-extracting archive
  -z<file>      Read a comment from a file         -si[name]     Read data from standard input
  -ag[format]   Put the date in the archive name   -tl, -tk      Time of the newest file; keep time
  -ol           Save symbolic links as links       -w<folder>    Folder for temporary files
  -id[c,d,n,p,q]  Hide messages                    -inul         Hide all messages
  -ilog[name]   Log errors to a file               --            End of switches

RAR archives can be opened, tested and extracted, but not created or changed.
Default switches can be set in the RUSTRAR environment variable.
";

fn main() {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    if let Some(bad) = arguments.iter().find(|a| a.to_str().is_none()) {
        console::to_stderr(&format!("{bad:?}: names that aren't valid UTF-8 can't be used on the command line yet"));
        std::process::exit(7);
    }
    let arguments: Vec<String> = arguments.into_iter().filter_map(|a| a.into_string().ok()).collect();
    let defaults = std::env::var("RUSTRAR").ok();
    let args = match Args::parse(&arguments, defaults.as_deref()) {
        Ok(a) => a,
        Err(e) => {
            console::to_stderr(&e.to_string());
            std::process::exit(7);
        }
    };
    let control = Arc::new(Control::new());
    let on_break = control.clone();
    let _ = ctrlc::set_handler(move || {
        // The second time, don't wait for things to be tidied up.
        if on_break.is_cancelled() {
            std::process::exit(255);
        }
        on_break.cancel();
    });
    let console = match Console::new(&args, control) {
        Ok(c) => c,
        Err(e) => {
            console::to_stderr(&e.to_string());
            std::process::exit(9);
        }
    };
    let code = match run(args, &console) {
        Ok(code) => code,
        Err(e) => {
            match e {
                Error::Cancelled => console.error("\nStopped"),
                _ => console.error(&e),
            }
            e.exit_code()
        }
    };
    let _ = std::io::stdout().flush();
    std::process::exit(code);
}

fn need(archive: &Option<PathBuf>) -> Result<PathBuf> {
    archive.clone().ok_or_else(|| Error::unsupported("Give the name of an archive. For help: rustrar ?"))
}

fn run(mut args: Args, console: &Arc<Console>) -> Result<i32> {
    for note in &args.notes {
        console.error(format!("Note: {note}"));
    }
    let command = args.command.clone();
    let lower = command.to_ascii_lowercase();
    match lower.as_str() {
        "" | "?" | "h" | "help" => {
            // Folders end with `/` outside Windows.
            let help = if cfg!(windows) { HELP.to_string() } else { HELP.replace("<folder\\>", "<folder/>") };
            console::print_line(&format!("\nRustRAR {}   Free and open source\n\n{help}", rustrar_core::VERSION));
            Ok(0)
        }
        "a" | "u" | "f" | "m" | "mf" => {
            match lower.as_str() {
                "u" => args.add.mode = AddMode::Update,
                "f" => args.add.mode = AddMode::Freshen,
                "m" | "mf" => {
                    if args.add.delete_after == DeleteAfter::No {
                        args.add.delete_after = DeleteAfter::Delete;
                    }
                    args.add.keep_folders = lower == "mf";
                }
                _ => {}
            }
            create(args, console)
        }
        "x" | "e" => extract(args, console),
        "t" => test(args, console),
        "p" => print(args, console),
        "d" => {
            if args.files.is_empty() {
                return Err(Error::unsupported("Name the files to delete"));
            }
            let archive = open(&need(&args.archive)?, &args, console)?;
            let wanted = select(&args, archive.entries());
            if wanted.is_empty() {
                console.say("No files to delete");
                return Ok(NO_FILES);
            }
            let options = write_options(&args, console)?;
            let removed =
                console.with_progress(|| add::delete(archive, &wanted, &options, &**console, &console.control))?;
            console.say(format!("Deleted {removed}"));
            Ok(0)
        }
        "rn" => {
            if args.files.is_empty() || args.files.len() % 2 != 0 {
                return Err(Error::unsupported("Give pairs of old and new names"));
            }
            let archive = open(&need(&args.archive)?, &args, console)?;
            let mut names = Vec::new();
            for pair in args.files.chunks(2) {
                if !mask::has_wildcard(&pair[0]) {
                    names.push((pair[0].clone(), pair[1].clone()));
                    continue;
                }
                for e in archive.entries() {
                    if let Some(to) = rename_by_mask(&pair[0], &pair[1], &e.path) {
                        names.push((e.path.clone(), to));
                    }
                }
            }
            let options = write_options(&args, console)?;
            let changed =
                console.with_progress(|| add::rename(archive, &names, &options, &**console, &console.control))?;
            console.say(format!("Renamed {changed}"));
            Ok(if changed == 0 { NO_FILES } else { 0 })
        }
        "c" => {
            let text = match &args.comment_file {
                Some(p) => args::decode_text(&std::fs::read(p).map_err(|e| Error::File(p.clone(), e))?),
                None => {
                    console.say("Reading the comment from standard input");
                    let mut bytes = Vec::new();
                    std::io::stdin().read_to_end(&mut bytes)?;
                    args::decode_text(&bytes)
                }
            };
            let archive = open(&need(&args.archive)?, &args, console)?;
            let options = write_options(&args, console)?;
            add::comment(archive, text.trim_end(), &options, &**console, &console.control)?;
            console.say("Done");
            Ok(0)
        }
        "cw" => {
            let archive = open(&need(&args.archive)?, &args, console)?;
            let Some(comment) = &archive.info().comment else {
                console.say("The archive has no comment");
                return Ok(NO_FILES);
            };
            match args.files.first() {
                Some(f) => std::fs::write(f, comment).map_err(|e| Error::File(f.into(), e))?,
                None => console::print_line(comment),
            }
            Ok(0)
        }
        "ch" => change(args, console),
        "k" => Err(Error::unsupported("Only RAR archives can be locked, and RustRAR doesn't change those")),
        "r" => repair(args, console),
        "rc" => {
            let archive = need(&args.archive)?;
            let recovery = par2::find_for(&archive)
                .ok_or_else(|| Error::other("There is no recovery data (.par2) for this archive"))?;
            let made = console.with_progress(|| par2::repair(&recovery, None, &console.control))?;
            made.iter().for_each(|p| console.say(format!("Restored   {}", p.display())));
            if made.is_empty() {
                console.say("All volumes are present and undamaged");
            }
            Ok(0)
        }
        "convert" => {
            let from = need(&args.archive)?;
            let [to] = &args.files[..] else {
                return Err(Error::unsupported("Give the archive to convert and the one to create"));
            };
            let to = PathBuf::from(to);
            let target = target_for(&to, &args)?;
            let mut options = args.add.clone();
            // The password opens the old archive and protects the new one.
            options.write = write_options(&args, console)?;
            options.write.target = target;
            let password = options.write.password.clone();
            if !target.supports_encryption() {
                options.write.password = None;
            }
            let (added, _) = console.with_progress(|| {
                ops::convert::convert(&from, &to, password.as_deref(), &options, false, &**console, &console.control)
            })?;
            console.say(format!("Created {} with {} files and folders", to.display(), added.added));
            Ok(0)
        }
        "bench" | "b" => benchmark(&args, console),
        "formats" => {
            let create: Vec<_> = Target::ALL.iter().map(|t| t.label()).collect();
            console::print_line(&format!("Create:  {}", create.join(", ")));
            console::print_line(&format!("Open:    RAR, CAB, ARJ, LZH, ISO, AR/DEB, CPIO, Z, UUE and all of the above"));
            Ok(0)
        }
        _ => {
            // Commands with something attached to their name.
            let rest = |n: usize| &command[n..];
            if let Some(mode) = lower.strip_prefix('l').or(lower.strip_prefix('v')) {
                if mode.chars().all(|c| "tab".contains(c)) {
                    return list_archives(&args, console, mode, lower.starts_with('v'));
                }
            }
            if lower.starts_with("rr") || lower.starts_with("rv") {
                let first = need(&args.archive)?;
                let paths = volumes_of(&first)?;
                let percent = match lower.starts_with("rr") {
                    true => args::percent(rest(2), 3)?,
                    false => volume_percent(args::recovery_volumes(rest(2))?, &paths)?,
                };
                let out = par2::path_for(&paths[0]);
                console.with_progress(|| par2::create(&paths, &out, percent, &console.control))?;
                console.say(format!("Created {} with {percent}% recovery data", out.display()));
                return Ok(0);
            }
            if lower.starts_with('i') && lower.contains('=') {
                return find(&args, console);
            }
            if lower.starts_with('s') {
                return convert_sfx(&args, console, rest(1));
            }
            Err(Error::unsupported(format!("Unknown command: {command}. For help: rustrar ?")))
        }
    }
}

/// `*.txt` to `*.bak`, as `ren` does it.
fn rename_by_mask(from: &str, to: &str, path: &str) -> Option<String> {
    if !mask::selects(from, path, false) {
        return None;
    }
    let (folder, name) = path.rsplit_once('/').map_or(("", path), |(f, n)| (f, n));
    let to = mask::normalize(to);
    let (to_folder, to_name) = to.rsplit_once('/').map_or((folder, to.as_str()), |(f, n)| (f, n));
    let (stem, extension) = name.rsplit_once('.').unwrap_or((name, ""));
    let fill = |pattern: &str, value: &str| -> String {
        let mut value = value.chars();
        let mut out = String::new();
        for c in pattern.chars() {
            match c {
                '*' => out.extend(value.by_ref()),
                '?' => out.extend(value.next()),
                c => {
                    value.next();
                    out.push(c);
                }
            }
        }
        out
    };
    let renamed = match to_name.rsplit_once('.') {
        Some((s, e)) => {
            let (s, e) = (fill(s, stem), fill(e, extension));
            if e.is_empty() { s } else { format!("{s}.{e}") }
        }
        None => fill(to_name, name),
    };
    Some(if to_folder.is_empty() { renamed } else { format!("{to_folder}/{renamed}") })
}

fn password_of(args: &Args) -> Option<&str> {
    match &args.password {
        Password::Given(p) => Some(p),
        _ => None,
    }
}

/// Finds an archive whose extension may have been left out.
fn locate(path: &Path) -> PathBuf {
    if path.exists() {
        return path.to_path_buf();
    }
    for extension in ["rar", "7z", "zip", "part1.rar", "part01.rar", "7z.001", "tar.gz", "tar.zst", "tar.xz", "tar"] {
        let mut name = path.as_os_str().to_owned();
        name.push(format!(".{extension}"));
        if Path::new(&name).exists() {
            return name.into();
        }
    }
    path.to_path_buf()
}

fn open(path: &Path, args: &Args, console: &Arc<Console>) -> Result<Archive> {
    read::open(&locate(path), password_of(args), &**console)
}

/// The archives a name with wildcards stands for, each set of volumes once.
fn archives(args: &Args, console: &Arc<Console>) -> Result<Vec<PathBuf>> {
    let given = need(&args.archive)?;
    let name = given.file_name().unwrap_or_default().to_string_lossy().into_owned();
    if !mask::has_wildcard(&name) && args.scan.recurse != Recurse::Always || given.exists() && args.scan.recurse != Recurse::Always {
        return Ok(vec![given]);
    }
    let folder = given.parent().filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf);
    let deep = match args.scan.recurse {
        Recurse::Always => true,
        Recurse::Wildcards => mask::has_wildcard(&name),
        _ => false,
    };
    // `*` means the archives among the files, but `*.exe` means just that.
    let named = name.rsplit_once('.').is_some_and(|(_, e)| !mask::has_wildcard(e));
    let mut found = Vec::new();
    let mut folders = vec![folder.unwrap_or_default()];
    while let Some(folder) = folders.pop() {
        let shown = if folder.as_os_str().is_empty() { Path::new(".") } else { &folder };
        for entry in std::fs::read_dir(shown).map_err(|e| Error::File(shown.into(), e))?.flatten() {
            let path = folder.join(entry.file_name());
            let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
            if is_dir && deep {
                folders.push(path);
            } else if !is_dir
                && mask::matches(&name, &entry.file_name().to_string_lossy())
                && (named || rustrar_core::format::looks_like_archive(&path))
            {
                found.push(path);
            }
        }
    }
    found.sort();
    let mut seen = HashSet::new();
    found.retain(|p| match read::open(p, password_of(args), &rustrar_core::Quiet) {
        Ok(a) => seen.insert(a.path.clone()),
        // Let the command itself report what is wrong.
        Err(_) => seen.insert(p.clone()),
    });
    if found.is_empty() {
        console.error("No matching archives");
    }
    Ok(found)
}

/// Runs `work` on each archive; one that fails doesn't keep the others from their turn.
fn each(args: &Args, console: &Arc<Console>, mut work: impl FnMut(&Path) -> Result<i32>) -> Result<i32> {
    let list = archives(args, console)?;
    if list.len() == 1 {
        return work(&list[0]);
    }
    let mut code = if list.is_empty() { NO_FILES } else { 0 };
    for path in list {
        match work(&path) {
            Ok(c) => code = code.max(c),
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(e) => {
                console.error(format!("{}: {e}", path.display()));
                code = code.max(e.exit_code());
            }
        }
    }
    Ok(code)
}

fn selection(args: &Args) -> Selection {
    Selection {
        masks: args.files.clone(),
        ..args.scan.selection.clone()
    }
}

fn select(args: &Args, entries: &[Entry]) -> HashSet<usize> {
    selection(args).pick(entries)
}

fn write_options(args: &Args, console: &Arc<Console>) -> Result<rustrar_core::write::WriteOptions> {
    let mut options = args.add.write.clone();
    options.encrypt_names = args.encrypt_names;
    options.password = match &args.password {
        Password::Given(p) => Some(p.clone()),
        Password::Ask => Some(console.new_password()?),
        _ => None,
    };
    Ok(options)
}

fn target_for(path: &Path, args: &Args) -> Result<Target> {
    // Also with -af: a file named .rar is never written.
    add::refuse_rar_name(path)?;
    if let Some(format) = args.format {
        return Ok(format);
    }
    Ok(Target::from_path(path).unwrap_or(Target::SevenZip))
}

fn create(mut args: Args, console: &Arc<Console>) -> Result<i32> {
    let mut path = need(&args.archive)?;
    let target = target_for(&path, &args)?;
    if path.extension().is_none() && !path.exists() {
        path.set_extension(target.extension());
    }
    if let Some(format) = &args.date_name {
        path = names::date_name(&path, format, std::time::SystemTime::now(), &|p| p.exists());
    }
    let mut options = args.add.clone();
    options.write = write_options(&args, console)?;
    options.write.target = target;
    if let Some(file) = &args.comment_file {
        let bytes = std::fs::read(file).map_err(|e| Error::File(file.clone(), e))?;
        if !target.supports_comment() {
            return Err(Error::unsupported(format!("{} archives can't hold a comment. ZIP archives can", target.label())));
        }
        options.write.comment = Some(args::decode_text(&bytes));
    }
    if let Some(name) = &args.sfx {
        path = path.with_extension(std::env::consts::EXE_EXTENSION);
        options.write.sfx = Some(Sfx { module: sfx::module(name.as_deref(), args.sfx_console)?, config: SfxConfig::default() });
    }
    options.write.validate()?;

    let mut errors = 0;
    let files = if let Some(name) = &args.stdin_name {
        let mut data = Vec::new();
        std::io::stdin().read_to_end(&mut data)?;
        vec![SourceFile {
            name: name.clone(),
            size: data.len() as u64,
            data: Some(Arc::new(data)),
            modified: Some(std::time::SystemTime::now()),
            ..Default::default()
        }]
    } else {
        if args.files.is_empty() {
            args.files.push("*".into());
        }
        args.files = args.files.iter().map(|f| args::native(f)).collect();
        args.scan.skip = vec![path.clone(), par2::path_for(&path)];
        let (files, e) = ops::scan::scan_with(&args.files, &args.scan, &**console, &console.control)?;
        errors = e;
        files
    };
    if files.is_empty() && !options.synchronize {
        console.error("There are no files to add");
        return Ok(NO_FILES);
    }
    let verb = if path.exists() { "Updating" } else { "Creating" };
    console.say(format!("{verb} archive {}\n", path.display()));
    let added = console.with_progress(|| add::add(&path, files, &options, &**console, &console.control))?;
    if let Some(volumes) = args.recovery_volumes {
        let percent = volume_percent(volumes, &added.paths)?;
        let out = par2::path_for(&added.paths[0]);
        console.with_progress(|| par2::create(&added.paths, &out, percent, &console.control))?;
        console.say(format!("Created {}", out.display()));
    }
    if added.unchanged {
        console.say("The archive is up to date");
    } else if !args.no_done {
        let volumes = if added.paths.len() > 1 { format!(" in {} volumes", added.paths.len()) } else { String::new() };
        console.say(format!("Done: {} added, {} bytes{volumes}", added.added, added.size));
    }
    // Some files couldn't be read.
    Ok(if errors + added.failed.len() > 0 { 1 } else { 0 })
}

fn volume_percent(volumes: RecoveryVolumes, paths: &[PathBuf]) -> Result<u32> {
    match volumes {
        RecoveryVolumes::Percent(p) => Ok(p),
        RecoveryVolumes::Count(n) => {
            let sizes = paths.iter().map(|p| p.metadata().map(|m| m.len())).collect::<std::io::Result<Vec<_>>>()?;
            let total: u64 = sizes.iter().sum();
            let largest = sizes.iter().max().copied().unwrap_or(0);
            // One more percent, as volumes don't end exactly where blocks do.
            Ok(((largest * n as u64 * 100).div_ceil(total.max(1)) + 1).min(1000) as u32)
        }
    }
}

/// All volumes of a set, or just the archive itself.
fn volumes_of(first: &Path) -> Result<Vec<PathBuf>> {
    if !first.exists() {
        return Err(Error::File(first.into(), std::io::ErrorKind::NotFound.into()));
    }
    Ok(read::volumes(first))
}

fn extract(args: Args, console: &Arc<Console>) -> Result<i32> {
    each(&args, console, |path| {
        let mut archive = open(path, &args, console)?;
        for warning in archive.info().warnings.clone() {
            console.error(format!("Warning: {warning}"));
        }
        let wanted = select(&args, archive.entries());
        if wanted.is_empty() {
            console.error("No files to extract");
            if args.dest.is_none() && args.files.last().is_some_and(|f| !mask::has_wildcard(f)) {
                console.error(if cfg!(windows) {
                    "To extract to a folder, end its name with a backslash"
                } else {
                    "To extract to a folder, end its name with a slash"
                });
            }
            return Ok(NO_FILES);
        }
        let mut dest = args.dest.clone().unwrap_or_else(|| PathBuf::from("."));
        if args.append_archive_name {
            dest.push(names::archive_stem(&archive.path));
        } else if args.smart {
            dest = ops::extract::smart_destination(&archive, &dest);
        }
        let mut options = args.extract.clone();
        if args.yes && options.overwrite == Overwrite::Ask {
            options.overwrite = Overwrite::Always;
        }
        console.say(format!("\nExtracting from {}\n", archive.path.display()));
        let done = console.with_progress(|| {
            ops::extract::extract(&mut archive, &wanted, &dest, &options, &**console, &console.control)
        })?;
        report(&args, console, done.errors.len());
        Ok(done.exit_code())
    })
}

fn report(args: &Args, console: &Arc<Console>, errors: usize) {
    if errors > 0 {
        console.error(format!("Total errors: {errors}"));
    } else if !args.no_done {
        console.say("All OK");
    }
}

fn test(args: Args, console: &Arc<Console>) -> Result<i32> {
    each(&args, console, |path| {
        let mut archive = open(path, &args, console)?;
        for warning in archive.info().warnings.clone() {
            console.error(format!("Warning: {warning}"));
        }
        let wanted = select(&args, archive.entries());
        if wanted.is_empty() && !archive.entries().is_empty() {
            console.error("No files to test");
            return Ok(NO_FILES);
        }
        console.say(format!("\nTesting archive {}\n", archive.path.display()));
        let tested =
            console.with_progress(|| ops::test::test(&mut archive, &wanted, &**console, &console.control))?;
        let mut code = tested.errors.iter().map(|(_, e)| e.exit_code()).max().unwrap_or(0);
        let mut errors = tested.errors.len();
        if let Some(recovery) = par2::find_for(&archive.path) {
            let status = console.with_progress(|| par2::verify(&recovery, &console.control));
            match status {
                Ok(s) if s.is_intact() => console.say("Recovery data: OK"),
                Ok(s) => {
                    errors += 1;
                    code = code.max(3);
                    let can = if s.is_repairable() { "can be repaired with command \"r\"" } else { "is beyond repair" };
                    console.error(format!("Recovery data: {} damaged blocks; the archive {can}", s.damaged_slices));
                }
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(e) => console.error(format!("Warning: {}: {e}", recovery.display())),
            }
        }
        report(&args, console, errors);
        Ok(code)
    })
}

fn print(args: Args, console: &Arc<Console>) -> Result<i32> {
    struct Out(std::io::StdoutLock<'static>, i32);
    impl Sink for Out {
        fn begin(&mut self, _: usize, e: &Entry) -> Result<bool> {
            Ok(!e.is_dir)
        }
        fn write(&mut self, data: &[u8]) -> Result<()> {
            Ok(self.0.write_all(data)?)
        }
        fn end(&mut self, _: usize, e: &Entry, outcome: Result<()>) -> Result<()> {
            if let Err(error) = outcome {
                if matches!(error, Error::Cancelled) {
                    return Err(error);
                }
                console::to_stderr(&format!("{}: {error}", e.path));
                self.1 = self.1.max(error.exit_code());
            }
            Ok(())
        }
    }
    let mut archive = open(&need(&args.archive)?, &args, console)?;
    if archive.needs_password() {
        let password =
            console.ask_password(&rustrar_core::PasswordQuery { archive: &archive.path.clone(), retry: false });
        archive.set_password(password);
    }
    let wanted = select(&args, archive.entries());
    if wanted.is_empty() {
        eprintln!("No files to print");
        return Ok(NO_FILES);
    }
    let mut out = Out(std::io::stdout().lock(), 0);
    match archive.reader.read(&wanted, &mut out, &console.control) {
        Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(0),
        Err(e) => Err(e),
        Ok(()) => Ok(out.1),
    }
}

fn list_archives(args: &Args, console: &Arc<Console>, mode: &str, verbose: bool) -> Result<i32> {
    each(args, console, |path| {
        let archive = open(path, args, console)?;
        let shown = list::list(&archive, &selection(args), mode, verbose, !args.hide_comment);
        Ok(if shown == 0 && !archive.entries().is_empty() { NO_FILES } else { 0 })
    })
}

fn find(args: &Args, console: &Arc<Console>) -> Result<i32> {
    let (modifiers, text) = args.command[1..].split_once('=').unwrap_or_default();
    let mut query = Query { text: text.into(), all_encodings: true, ..Default::default() };
    for c in modifiers.to_ascii_lowercase().chars() {
        match c {
            'i' => query.case_sensitive = false,
            'c' => query.case_sensitive = true,
            'h' => query.hex = true,
            't' => query.all_encodings = true,
            _ => return Err(Error::unsupported(format!("Unknown search modifier: {c}"))),
        }
    }
    let mut total = 0;
    let code = each(args, console, |path| {
        let mut archive = open(path, args, console)?;
        if archive.needs_password() {
            let password =
                console.ask_password(&rustrar_core::PasswordQuery { archive: &archive.path.clone(), retry: false });
            archive.set_password(password);
        }
        let wanted = select(args, archive.entries());
        let name = archive.path.display().to_string();
        let mut code = 0;
        console.with_progress(|| {
            ops::find::search(
                &mut archive,
                &wanted,
                &query,
                &console.control,
                &mut |m| {
                    total += 1;
                    console.say(format!("{name}: {} at {}\n    {}", m.path, m.offset, m.context.trim()));
                },
                &mut |file, e| {
                    code = code.max(e.exit_code());
                    console.error(format!("{name}: {file}: {e}"));
                },
            )
        })?;
        Ok(code)
    })?;
    console.say(format!("\nFound in {total} files"));
    Ok(if code == 0 && total == 0 { NO_FILES } else { code })
}

fn change(args: Args, console: &Arc<Console>) -> Result<i32> {
    use rustrar_core::ops::add::ArchiveTime;
    let archive = open(&need(&args.archive)?, &args, console)?;
    let path = archive.path.clone();
    let mut did = false;
    if args.scan.case != ops::extract::NameCase::Keep {
        let upper = args.scan.case == ops::extract::NameCase::Upper;
        let names: Vec<(String, String)> = archive
            .entries()
            .iter()
            .map(|e| (e.path.clone(), if upper { e.path.to_uppercase() } else { e.path.to_lowercase() }))
            .collect();
        let options = write_options(&args, console)?;
        console.with_progress(|| add::rename(archive, &names, &options, &**console, &console.control))?;
        did = true;
    } else if args.add.time == ArchiveTime::Newest {
        let newest = archive.entries().iter().filter_map(|e| e.modified).max();
        drop(archive);
        rustrar_core::platform::set_metadata(&path, newest, None, None, None, None)
            .map_err(|e| Error::File(path.clone(), e))?;
        did = true;
    }
    if !did {
        return Err(Error::unsupported("Say what to change: -tl, -cl or -cu"));
    }
    console.say("Done");
    Ok(0)
}

fn repair(args: Args, console: &Arc<Console>) -> Result<i32> {
    let path = locate(&need(&args.archive)?);
    if !path.exists() && par2::find_for(&path).is_none() {
        return Err(Error::File(path, std::io::ErrorKind::NotFound.into()));
    }
    let out = match (&args.dest, args.files.first()) {
        (Some(d), _) => d.clone(),
        (None, Some(f)) => PathBuf::from(f),
        _ => PathBuf::from("."),
    };
    console.say(format!("Repairing {}\n", path.display()));
    let repaired = console.with_progress(|| {
        ops::repair::repair(&path, &out, password_of(&args), &**console, &console.control)
    })?;
    match repaired {
        Repaired::NotDamaged => console.say("The archive is not damaged"),
        Repaired::Fixed(paths) => {
            paths.iter().for_each(|p| console.say(format!("Repaired: {}", p.display())));
        }
        Repaired::Rebuilt { path, files, lost } => {
            console.say(format!("Saved {files} files and folders to {}", path.display()));
            if lost > 0 {
                console.error(format!("{lost} files could not be saved"));
                return Ok(1);
            }
        }
    }
    Ok(0)
}

fn convert_sfx(args: &Args, console: &Arc<Console>, module: &str) -> Result<i32> {
    let archive = open(&need(&args.archive)?, args, console)?;
    let made = if module == "-" {
        add::from_sfx(archive)?
    } else {
        let config = match &args.comment_file {
            Some(p) => {
                let bytes = std::fs::read(p).map_err(|e| Error::File(p.clone(), e))?;
                SfxConfig::parse_script(&args::decode_text(&bytes))
            }
            None => SfxConfig::default(),
        };
        let module = sfx::module(Some(module).filter(|m| !m.is_empty()), args.sfx_console)?;
        add::to_sfx(archive, Sfx { module, config }, &**console, &console.control)?
    };
    console.say(format!("Created {}", made.display()));
    Ok(0)
}

fn benchmark(args: &Args, console: &Arc<Console>) -> Result<i32> {
    let threads = args.add.write.threads();
    let benchmark = Benchmark::default();
    console.say(format!("Benchmark with {threads} threads. Press Ctrl+C to stop.\n"));
    for round in 1..=10 {
        if console.control.is_cancelled() {
            break;
        }
        benchmark.run(threads, Some(1))?;
        console.say(format!(
            "{round:>3}   Compression {:>9} KB/s   Decompression {:>9} KB/s",
            benchmark.pack_speed(),
            benchmark.unpack_speed()
        ));
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cant_drive_the_terminal() {
        assert_eq!(console::printable("plain\nname\tok"), "plain\nname\tok");
        assert_eq!(console::printable("bad\u{1b}[2Jname\r"), "bad?[2Jname?");
        assert_eq!(console::printable("evil\u{202e}txt.exe"), "evil?txt.exe");
    }

    #[test]
    fn renames_by_mask() {
        assert_eq!(rename_by_mask("*.txt", "*.bak", "a.txt").as_deref(), Some("a.bak"));
        assert_eq!(rename_by_mask("*.txt", "x*.*", "a.txt").as_deref(), Some("x.txt"));
        assert_eq!(rename_by_mask("*.txt", "new/*.*", "a.txt").as_deref(), Some("new/a.txt"));
        assert_eq!(rename_by_mask("*.txt", "*.bak", "a.doc"), None);
    }
}
