use std::{
    env::current_dir,
    fs::{self, copy, remove_dir, rename},
    io,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use clap::Parser;
use owo_colors::OwoColorize;
use walkdir::{DirEntry, WalkDir};

/// Flattens a folder structure
#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
struct Args {
    /// Target directory to flatten (defaults to current directory)
    target: Option<String>,

    /// Move files instead of copying them, and remove empty subdirectories afterward
    #[arg(short = 'm', long = "move", visible_alias = "delete", short_alias = 'd')]
    move_files: bool,

    /// Rename files if a file with the same name already exists
    #[arg(short, long)]
    rename: bool,

    /// Preview what would happen without actually moving or copying any files
    #[arg(short = 'n', long)]
    dry_run: bool,

    /// Print each file operation as it is performed
    #[arg(short, long)]
    verbose: bool,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let target_dir = resolve_target(&args)?;
    flatten(&args, &target_dir)
}

fn resolve_target(args: &Args) -> Result<PathBuf> {
    args.target
        .as_deref()
        .map(PathBuf::from)
        .map(Ok)
        .unwrap_or_else(|| current_dir().context("Failed to get current directory"))
}

/// Resolves the destination path for `src` inside `target_dir`.
///
/// Returns `Ok(Some(dest))` if the file should be processed, or `Ok(None)` if
/// the file should be skipped (collision with no rename flag).
fn resolve_dest_path(target_dir: &Path, src: &Path, do_rename: bool) -> Result<Option<PathBuf>> {
    let file_name = src
        .file_name()
        .with_context(|| format!("Failed to get file name for '{}'", src.display()))?;

    let mut dest = target_dir.join(file_name);

    if dest.exists() {
        if do_rename {
            let stem = dest
                .file_stem()
                .with_context(|| format!("Failed to get file stem for '{}'", dest.display()))?
                .to_string_lossy()
                .into_owned();
            let ext = dest
                .extension()
                .map_or(String::new(), |e| format!(".{}", e.to_string_lossy()));

            let mut counter = 1;
            while dest.exists() {
                dest = target_dir.join(format!("{}_{}{}", stem, counter, ext));
                counter += 1;
            }

            eprintln!(
                "Renaming '{}' to '{}' to avoid collision.",
                src.display().yellow(),
                dest.display().blue()
            );
        } else {
            eprintln!(
                "{} File '{}' already exists in target directory. Skipping.",
                " Warning:".black().on_yellow(),
                dest.display().blue()
            );
            return Ok(None);
        }
    }

    Ok(Some(dest))
}

fn move_file(src: &Path, dest: &Path) -> io::Result<()> {
    match rename(src, dest) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
            copy(src, dest)?;
            fs::remove_file(src)?;
            Ok(())
        }
        Err(e) => Err(e),
    }
}

fn flatten(args: &Args, target_dir: &Path) -> Result<()> {
    let mut folders: Vec<PathBuf> = Vec::new();
    // Files left in place (collisions without --rename) keep their ancestor
    // directories non-empty; tracked so dry-run can predict removals accurately.
    let mut skipped_files: Vec<PathBuf> = Vec::new();
    let mut processed = 0u32;
    let mut skipped = 0u32;

    for entry in WalkDir::new(target_dir)
        .into_iter()
        .filter_entry(|e| !is_already_at_root(e, target_dir))
    {
        let entry = entry?;
        let path = entry.path();

        if path.is_file() {
            let dest = match resolve_dest_path(target_dir, path, args.rename)? {
                Some(p) => p,
                None => {
                    skipped += 1;
                    skipped_files.push(path.to_owned());
                    continue;
                }
            };

            if args.dry_run {
                let op = if args.move_files { "Move" } else { "Copy" };
                eprintln!(
                    "{} {} '{}' → '{}'",
                    "[dry-run]".cyan(),
                    op,
                    path.display().yellow(),
                    dest.display().blue()
                );
            } else if args.move_files {
                move_file(path, &dest).with_context(|| {
                    format!(
                        "Failed to move file from '{}' to '{}'",
                        path.display(),
                        dest.display()
                    )
                })?;
                if args.verbose {
                    eprintln!(
                        "Moved '{}' → '{}'",
                        path.display().yellow(),
                        dest.display().blue()
                    );
                }
            } else {
                copy(path, &dest).with_context(|| {
                    format!(
                        "Failed to copy file from '{}' to '{}'",
                        path.display(),
                        dest.display()
                    )
                })?;
                if args.verbose {
                    eprintln!(
                        "Copied '{}' → '{}'",
                        path.display().yellow(),
                        dest.display().blue()
                    );
                }
            }
            processed += 1;
        } else if args.move_files && path != target_dir {
            folders.push(path.to_owned());
        }
    }

    // Sort by depth (deepest first) so children are removed before parents
    folders.sort_by_key(|p| std::cmp::Reverse(p.components().count()));

    if args.move_files && args.dry_run {
        for folder in &folders {
            // A folder with a skipped file anywhere beneath it won't be empty.
            if skipped_files.iter().any(|f| f.starts_with(folder)) {
                eprintln!(
                    "{} Keep directory '{}' (not empty)",
                    "[dry-run]".cyan(),
                    folder.display().yellow()
                );
            } else {
                eprintln!(
                    "{} Remove directory '{}'",
                    "[dry-run]".cyan(),
                    folder.display().yellow()
                );
            }
        }
    } else if args.move_files {
        for folder in &folders {
            // remove_dir (not remove_dir_all) prevents accidental data loss on non-empty dirs
            if let Err(e) = remove_dir(folder) {
                eprintln!(
                    "{} Could not remove '{}': {}",
                    " Warning:".black().on_yellow(),
                    folder.display().blue(),
                    e
                );
            } else if args.verbose {
                eprintln!("Removed directory '{}'", folder.display().yellow());
            }
        }
    }

    let op = if args.move_files { "moved" } else { "copied" };
    eprintln!("\nDone: {} {}, {} skipped.", processed, op, skipped);

    Ok(())
}

/// Returns `true` if `entry` is a file that already lives directly inside `root_dir`.
/// Used to skip files that are already flat and don't need to be moved.
fn is_already_at_root(entry: &DirEntry, root_dir: &Path) -> bool {
    entry.file_type().is_file() && entry.path().parent() == Some(root_dir)
}
