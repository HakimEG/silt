//! `silt-site [docs] [out]`: builds the docs site, by default from `docs`
//! into `target/site`.
//!
//! `silt-site changelog`, from the repository's root: prints the changelog's
//! `[Unreleased]` section with the entries under `changes/` folded in (ADR
//! 0148). `--entries <file>...` prints just those entries, as the nightly's
//! notes list them; `--fold` writes them into `CHANGELOG.md` and removes
//! their files, for a release.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use exn::{Exn, ResultExt};
use silt_site::changelog;

#[derive(Debug, thiserror::Error)]
#[error("silt-site failed")]
struct Failed;

#[derive(Debug, thiserror::Error)]
#[error("could not build the docs site")]
struct BuildFailed;

#[derive(Debug, thiserror::Error)]
#[error("could not read the changelog")]
struct ChangelogFailed;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct Usage(&'static str);

const USAGE: &str = "usage: silt-site [docs] [out] | silt-site changelog [--fold | --entries <file>...]";

fn main() -> Result<(), Exn<Failed>> {
    let mut args = std::env::args_os().skip(1).peekable();
    if args.peek().is_some_and(|first| first == "changelog") {
        args.next();
        return run_changelog(args.collect()).or_raise(|| Failed);
    }
    let docs = args.next().map_or_else(|| PathBuf::from("docs"), PathBuf::from);
    let out = args.next().map_or_else(|| PathBuf::from("target/site"), PathBuf::from);
    let written = silt_site::build(&docs, &out).or_raise(|| BuildFailed).or_raise(|| Failed)?;
    println!("wrote {} pages to {}", written.len(), out.display());
    Ok(())
}

fn run_changelog(args: Vec<OsString>) -> Result<(), Exn<ChangelogFailed>> {
    let root = Path::new(".");
    match args.split_first() {
        None => {
            let folded = silt_site::folded_changelog(root).or_raise(|| ChangelogFailed)?;
            print!("{}", changelog::unreleased(&folded).or_raise(|| ChangelogFailed)?);
        }
        Some((flag, files)) if flag == "--entries" => {
            let mut fragments = Vec::new();
            for file in files.iter().map(PathBuf::from) {
                let name = file.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                let text = fs::read_to_string(&file).or_raise(|| ChangelogFailed)?;
                fragments.push(changelog::Fragment::parse(&name, &text).or_raise(|| ChangelogFailed)?);
            }
            print!("{}", changelog::entries(&fragments));
        }
        Some((flag, [])) if flag == "--fold" => {
            let fragments = silt_site::read_fragments(&root.join("changes")).or_raise(|| ChangelogFailed)?;
            let folded = silt_site::folded_changelog(root).or_raise(|| ChangelogFailed)?;
            fs::write(root.join("CHANGELOG.md"), folded).or_raise(|| ChangelogFailed)?;
            for (file, _) in &fragments {
                fs::remove_file(file).or_raise(|| ChangelogFailed)?;
            }
            println!("folded {} entries into CHANGELOG.md", fragments.len());
        }
        Some(_) => return Err(Usage(USAGE)).or_raise(|| ChangelogFailed),
    }
    Ok(())
}
