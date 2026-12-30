//! Checking that an archive unpacks without errors.

use std::collections::HashSet;
use std::sync::atomic::Ordering::Relaxed;

use crate::control::{Control, Event, Host, PasswordQuery};
use crate::entry::Entry;
use crate::error::{Error, Result};
use crate::read::{Archive, Sink};

#[derive(Debug, Default)]
pub struct Tested {
    pub files: usize,
    pub errors: Vec<(String, Error)>,
}

struct Null<'a> {
    host: &'a dyn Host,
    control: &'a Control,
    report: Tested,
    passwords: HashSet<usize>,
}

impl Sink for Null<'_> {
    fn begin(&mut self, _: usize, entry: &Entry) -> Result<bool> {
        self.control.set_current(&entry.path);
        Ok(true)
    }
    fn write(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }
    fn end(&mut self, index: usize, entry: &Entry, outcome: Result<()>) -> Result<()> {
        match outcome {
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(e) if e.is_password() => {
                self.passwords.insert(index);
                return Ok(());
            }
            Err(e) => {
                self.host.event(Event::File { verb: "Testing", name: &entry.path, result: Err(&e) });
                self.report.errors.push((entry.path.clone(), e));
            }
            Ok(()) if entry.is_dir => return Ok(()),
            Ok(()) => {
                self.host.event(Event::File { verb: "Testing", name: &entry.path, result: Ok(()) });
                self.report.files += 1;
            }
        }
        self.control.file_done();
        Ok(())
    }
}

pub fn test(
    archive: &mut Archive,
    wanted: &HashSet<usize>,
    host: &dyn Host,
    control: &Control,
) -> Result<Tested> {
    let entries = archive.entries();
    let size = |set: &HashSet<usize>, entries: &[Entry]| set.iter().filter_map(|&i| entries[i].size).sum::<u64>();
    let files = wanted.iter().filter(|&&i| !entries[i].is_dir).count();
    control.begin(files as u64, size(wanted, entries));
    let mut sink = Null { host, control, report: Tested::default(), passwords: HashSet::new() };
    let mut wanted = wanted.clone();
    loop {
        archive.reader.read(&wanted, &mut sink, control)?;
        let failed = std::mem::take(&mut sink.passwords);
        if failed.is_empty() {
            return Ok(sink.report);
        }
        let retry = archive.password.is_some();
        match host.ask_password(&PasswordQuery { archive: &archive.path, retry }) {
            Some(p) if !p.is_empty() => {
                archive.set_password(Some(p));
                control.total_bytes.fetch_add(size(&failed, archive.entries()), Relaxed);
                wanted = failed;
            }
            _ => {
                let mut failed: Vec<_> = failed.into_iter().collect();
                failed.sort_unstable();
                for index in failed {
                    let name = archive.entries()[index].path.clone();
                    let e = if retry { Error::BadPassword } else { Error::PasswordRequired };
                    host.event(Event::File { verb: "Testing", name: &name, result: Err(&e) });
                    sink.report.errors.push((name, e));
                }
                return Ok(sink.report);
            }
        }
    }
}
