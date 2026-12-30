//! What both modules do: read their own archive and unpack it.
//!
//! Switches: `-d<folder>` destination, `-p<password>`, `-s` don't ask anything,
//! `-o+` overwrite, `-o-` skip existing files; the console module also has `-t` and `-l`.

use std::path::{Path, PathBuf};
use std::process::Command;

use rustrar_core::ops::extract::{ExtractOptions, Extracted, Overwrite, extract};
use rustrar_core::read::{self, Archive};
use rustrar_core::sfx::{SfxConfig, SfxOverwrite};
use rustrar_core::source::Source;
use rustrar_core::{Control, Error, Host, Result, names};

#[derive(Debug, Default, PartialEq)]
pub struct Switches {
    pub dest: Option<PathBuf>,
    pub password: Option<String>,
    pub silent: bool,
    pub overwrite: Option<bool>,
    pub list: bool,
    pub test: bool,
    pub help: bool,
}

impl Switches {
    pub fn parse(arguments: impl Iterator<Item = String>) -> std::result::Result<Switches, String> {
        let mut s = Switches::default();
        for a in arguments {
            match a.as_str() {
                "-s" | "-y" => s.silent = true,
                "-o+" => s.overwrite = Some(true),
                "-o-" => s.overwrite = Some(false),
                "-l" => s.list = true,
                "-t" => s.test = true,
                "-?" | "-h" | "--help" => s.help = true,
                _ => match a.split_at_checked(2) {
                    Some(("-d", folder)) if !folder.is_empty() => s.dest = Some(folder.into()),
                    Some(("-p", password)) if !password.is_empty() => s.password = Some(password.into()),
                    _ => return Err(format!("Unknown switch: {a}")),
                },
            }
        }
        Ok(s)
    }
}

pub struct Job {
    /// The folder to suggest.
    pub dest: PathBuf,
    pub program: PathBuf,
    pub config: SfxConfig,
    pub switches: Switches,
}

impl Job {
    pub fn new(switches: Switches) -> Result<Job> {
        let program = std::env::current_exe()?;
        let config = rustrar_core::sfx::find_own(&Source::file(&program)?)?
            .ok_or_else(|| Error::other("There is no archive in this program. It is a module that RustRAR puts in front of one."))?
            .config
            .unwrap_or_default();
        let dest = suggested(&program, &config, &switches);
        Ok(Job { dest, program, config, switches })
    }

    pub fn title(&self) -> String {
        match self.config.title.as_str() {
            "" => format!("{} - self-extracting archive", names::archive_stem(&self.program)),
            title => title.to_string(),
        }
    }

    pub fn is_silent(&self) -> bool {
        self.switches.silent || self.config.silent
    }

    pub fn open(&self, host: &dyn Host) -> Result<Archive> {
        read::open_embedded(&self.program, self.switches.password.as_deref(), host)
    }

    pub fn extract(&self, dest: &Path, host: &dyn Host, control: &Control) -> Result<Extracted> {
        let mut archive = self.open(host)?;
        let overwrite = match (self.switches.overwrite, self.config.overwrite) {
            (Some(true), _) | (None, SfxOverwrite::Overwrite) => Overwrite::Always,
            (Some(false), _) | (None, SfxOverwrite::Skip) => Overwrite::Never,
            // Nobody is there to answer.
            _ if self.is_silent() => Overwrite::Always,
            _ => Overwrite::Ask,
        };
        // Whoever starts the program has accepted what is in it, so its files need no mark
        // of their own.
        let options = ExtractOptions { overwrite, web_mark: false, ..Default::default() };
        let all = (0..archive.entries().len()).collect();
        extract(&mut archive, &all, dest, &options, host, control)
    }

    /// Runs the program set to follow, and removes a temporary folder after it.
    pub fn finish(&self, dest: &Path) -> Result<i32> {
        let mut code = 0;
        let command = expand(&self.config.run_after);
        if !command.trim().is_empty() {
            let (program, arguments) = split_command(&command);
            let inside = dest.join(&program);
            let program = if inside.is_file() { inside } else { PathBuf::from(&program) };
            let mut child = start(&program, &arguments, dest)
                .map_err(|e| Error::other(format!("{} can't be started: {e}", program.display())))?;
            if self.config.temporary {
                code = child.wait()?.code().unwrap_or(1);
            }
        }
        if self.config.temporary && self.switches.dest.is_none() && self.config.path.is_empty() {
            let _ = std::fs::remove_dir_all(dest);
        }
        Ok(code)
    }
}

fn suggested(program: &Path, config: &SfxConfig, switches: &Switches) -> PathBuf {
    let here = program.parent().unwrap_or(Path::new(".")).to_path_buf();
    match (&switches.dest, config.path.as_str()) {
        (Some(d), _) => std::path::absolute(d).unwrap_or(d.clone()),
        (_, "") if config.temporary => {
            // Not to be guessed, as programs are started from it.
            use std::hash::{BuildHasher, RandomState};
            std::env::temp_dir().join(format!("RustRAR-{:016x}", RandomState::new().hash_one(program)))
        }
        (_, "") => here.join(names::archive_stem(program)),
        (_, path) => here.join(expand(path)),
    }
}

fn start(program: &Path, arguments: &str, dest: &Path) -> std::io::Result<std::process::Child> {
    let mut command;
    let extension = program.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
    if cfg!(windows) && extension == "msi" {
        command = Command::new("msiexec.exe");
        command.arg("/i").arg(program).args(arguments.split_whitespace());
    } else if cfg!(windows) && !matches!(extension.as_str(), "" | "exe" | "com" | "bat" | "cmd") {
        // Documents and installers: let Windows find the program.
        command = Command::new("rundll32.exe");
        command.arg("url.dll,FileProtocolHandler").arg(program);
    } else {
        command = Command::new(program);
        #[cfg(windows)]
        std::os::windows::process::CommandExt::raw_arg(&mut command, arguments);
        #[cfg(not(windows))]
        command.args(arguments.split_whitespace());
    }
    command.current_dir(dest).env("sfxname", std::env::current_exe()?).spawn()
}

/// The program, which may be in quotes, and the rest.
fn split_command(command: &str) -> (String, String) {
    let command = command.trim();
    if let Some((program, rest)) = command.strip_prefix('"').and_then(|c| c.split_once('"')) {
        return (program.into(), rest.trim().into());
    }
    let (program, rest) = command.split_once(' ').unwrap_or((command, ""));
    (program.into(), rest.trim().into())
}

/// Replaces `%NAME%` by the environment variable, where there is one.
pub fn expand(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('%') {
        out += before;
        match after.split_once('%') {
            Some((name, tail)) if std::env::var(name).is_ok() => {
                out += &std::env::var(name).unwrap();
                rest = tail;
            }
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands() {
        assert_eq!(split_command("setup.exe /q a"), ("setup.exe".into(), "/q a".into()));
        assert_eq!(split_command("\"my setup.exe\" /q"), ("my setup.exe".into(), "/q".into()));
        assert_eq!(expand("100% of %NO_SUCH_THING%"), "100% of %NO_SUCH_THING%");
        assert_eq!(expand("%PATH%x"), std::env::var("PATH").unwrap() + "x");
    }

    #[test]
    fn switches() {
        let parse = |a: &[&str]| Switches::parse(a.iter().map(|s| s.to_string()));
        let s = parse(&["-dC:\\a b", "-s", "-psecret", "-o-"]).unwrap();
        assert_eq!(s.dest, Some("C:\\a b".into()));
        assert_eq!((s.silent, s.password.as_deref(), s.overwrite), (true, Some("secret"), Some(false)));
        assert!(parse(&["-q"]).is_err() && parse(&["é"]).is_err());
    }
}
