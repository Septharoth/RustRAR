//! Writes one archive of each kind, to check with other programs: `samples <source> <out>`.
use rustrar_core::control::Control;
use rustrar_core::format::Target;
use rustrar_core::ops::add::{AddOptions, add};
use rustrar_core::ops::scan::{Recurse, ScanOptions, StorePaths, scan};
use rustrar_core::write::{Method, WriteOptions};
use rustrar_core::{Error, Quiet};

fn main() -> Result<(), Error> {
    let args: Vec<String> = std::env::args().collect();
    let options = ScanOptions { recurse: Recurse::Always, paths: StorePaths::WithoutBase, ..Default::default() };
    let (files, _) = scan(&[format!("{}/", args[1])], &options, &Quiet)?;
    let out = std::path::Path::new(&args[2]);
    let make = |name: String, write: WriteOptions| {
        let options = AddOptions { write, ..Default::default() };
        add(&out.join(name), files.clone(), &options, &Quiet, &Control::new()).map(|_| ())
    };
    for target in Target::MULTI {
        for &method in Method::choices(target) {
            let name = format!("{}.{}", method.label(), target.extension());
            make(name, WriteOptions { target, method, ..Default::default() })?;
        }
        if target.supports_encryption() {
            let write = WriteOptions { target, password: Some("secret".into()), ..Default::default() };
            make(format!("password.{}", target.extension()), write)?;
        }
    }
    make("names.7z".into(), WriteOptions { password: Some("secret".into()), encrypt_names: true, ..Default::default() })?;
    make("volumes.7z".into(), WriteOptions { volume: Some(15000), ..Default::default() })
}
