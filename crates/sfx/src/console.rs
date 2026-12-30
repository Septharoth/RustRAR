//! Self-extracting module for the command prompt.

mod job;

use std::io::Write;

use job::{Job, Switches};
use rustrar_core::{Control, Error, Host, OverwriteAnswer, OverwriteQuery, PasswordQuery, Result};

struct Terminal {
    silent: bool,
}

fn ask(question: &str) -> Option<String> {
    print!("{question}");
    std::io::stdout().flush().ok()?;
    let mut line = String::new();
    match std::io::stdin().read_line(&mut line) {
        Ok(n) if n > 0 => Some(line.trim_end_matches(['\r', '\n']).to_string()),
        _ => None,
    }
}

impl Host for Terminal {
    fn event(&self, event: rustrar_core::Event<'_>) {
        if let rustrar_core::Event::File { name, .. } = event {
            println!("  {name}");
        }
    }
    fn ask_overwrite(&self, q: &OverwriteQuery<'_>) -> OverwriteAnswer {
        loop {
            let text = format!("{} exists. Overwrite? [Y]es, [N]o, [A]ll, n[E]ver, [R]ename all, [Q]uit ", q.path.display());
            match ask(&text).map(|a| a.trim().to_ascii_lowercase()).as_deref() {
                Some("y") => return OverwriteAnswer::Yes,
                Some("n") => return OverwriteAnswer::No,
                Some("a") => return OverwriteAnswer::YesToAll,
                Some("e") => return OverwriteAnswer::NoToAll,
                Some("r") => return OverwriteAnswer::RenameAll,
                Some("q") | None => return OverwriteAnswer::Cancel,
                _ => {}
            }
        }
    }
    fn ask_password(&self, q: &PasswordQuery<'_>) -> Option<String> {
        if self.silent {
            return None;
        }
        ask(if q.retry { "The password is incorrect. Password: " } else { "Password: " }).filter(|p| !p.is_empty())
    }
}

fn run() -> Result<i32> {
    let switches = Switches::parse(std::env::args().skip(1)).map_err(Error::other)?;
    if switches.help {
        println!("-d<folder>  extract to this folder\n-p<password>\n-s          don't ask anything\n-o+  -o-    overwrite or skip existing files\n-l          list the files\n-t          test the archive");
        return Ok(0);
    }
    let job = Job::new(switches)?;
    let host = Terminal { silent: job.is_silent() };
    println!("{}\n", job.title());
    if job.switches.list {
        for e in job.open(&host)?.entries() {
            println!("{:>15}  {}  {}", e.size.map_or("?".into(), |s| s.to_string()), rustrar_core::time::short(e.modified), e.path);
        }
        return Ok(0);
    }
    if job.switches.test {
        let mut archive = job.open(&host)?;
        let all = (0..archive.entries().len()).collect();
        let tested = rustrar_core::ops::test::test(&mut archive, &all, &host, &Control::default())?;
        tested.errors.iter().for_each(|(name, e)| eprintln!("{name}: {e}"));
        println!("{} files are fine, {} are damaged", tested.files, tested.errors.len());
        return Ok(if tested.errors.is_empty() { 0 } else { 3 });
    }
    if !host.silent {
        if !job.config.license.is_empty() {
            println!("{}\n", job.config.license);
            if !ask("Do you accept this license? [y/N] ").is_some_and(|a| a.trim().eq_ignore_ascii_case("y")) {
                return Ok(255);
            }
        }
        if !job.config.text.is_empty() {
            println!("{}\n", job.config.text);
        }
    }
    let dest = job.dest.clone();
    println!("Extracting to {}", dest.display());
    let done = job.extract(&dest, &host, &Control::default())?;
    done.errors.iter().for_each(|(name, e)| eprintln!("{name}: {e}"));
    if !done.errors.is_empty() {
        println!("Finished with {} errors", done.errors.len());
        return Ok(3);
    }
    println!("Extracted {} files", done.files);
    job.finish(&dest)
}

pub fn main() {
    let code = run().unwrap_or_else(|e| {
        eprintln!("{e}");
        2
    });
    std::process::exit(code);
}
