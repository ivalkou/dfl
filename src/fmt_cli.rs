use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use dfl::format::format_with_width;
use dfl::{Error, Result};

pub fn run(args: &[String]) -> Result<()> {
    let mut mode = None;
    let mut files = Vec::new();
    let mut width = None;
    let mut config = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                return crate::help::show("fmt");
            }
            "--width" => {
                let value = args
                    .next()
                    .and_then(|s| s.parse::<usize>().ok())
                    .filter(|n| *n > 0)
                    .ok_or_else(|| Error::parse("--width requires a positive integer", None))?;
                width = Some(value);
            }
            "--config" => {
                let path = args
                    .next()
                    .filter(|s| !s.is_empty() && !s.starts_with('-'))
                    .ok_or_else(|| Error::parse("--config requires a path", None))?;
                config = Some(Path::new(path));
            }
            flag @ ("--stdin" | "--stdout" | "--check") => {
                if mode.replace(flag).is_some() {
                    return Err(Error::parse("fmt accepts only one mode flag", None));
                }
            }
            flag if flag.starts_with('-') => {
                return Err(Error::parse(format!("unknown fmt flag '{flag}'"), None));
            }
            file => files.push(Path::new(file)),
        }
    }

    let width = match width {
        Some(width) => width,
        None => {
            let config = crate::load_startup_config(config)?;
            crate::checked_adapter_name(config.adapter.as_deref())?;
            config.format_width
        }
    };
    match (mode, files.as_slice()) {
        (Some("--stdin"), []) => {
            let mut source = String::new();
            io::stdin()
                .read_to_string(&mut source)
                .map_err(|err| Error::runtime(format!("failed to read stdin: {err}"), None))?;
            return print_source(&format_with_width(&source, width)?);
        }
        (Some("--stdout"), [file]) => return print_source(&read_formatted(file, false, width)?.1),
        (Some("--check") | None, [_, ..]) => {}
        _ => {
            return Err(Error::parse(
                "usage: dfl fmt [--width N] [--config PATH] [--check] FILE... | --stdout FILE | --stdin",
                None,
            ))
        }
    }

    // Parse every input before making the first change.
    let mut changes = Vec::new();
    for file in files {
        let (source, formatted) = read_formatted(file, mode.is_none(), width)?;
        if source != formatted {
            changes.push((file, source, formatted));
        }
    }
    if mode == Some("--check") && !changes.is_empty() {
        let paths = changes
            .iter()
            .map(|(file, _, _)| file.display().to_string())
            .collect::<Vec<_>>();
        return Err(Error::runtime(
            format!("needs formatting: {}", paths.join(", ")),
            None,
        ));
    }
    for (file, source, formatted) in changes {
        replace(file, &source, &formatted).map_err(|err| {
            Error::runtime(
                format!("failed to format '{}': {err}", file.display()),
                None,
            )
        })?;
    }
    Ok(())
}

fn print_source(formatted: &str) -> Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(formatted.as_bytes())
        .and_then(|_| out.flush())
        .map_err(|err| Error::runtime(format!("failed to write stdout: {err}"), None))
}

fn read_formatted(path: &Path, in_place: bool, width: usize) -> Result<(String, String)> {
    let read_error =
        |err| Error::runtime(format!("failed to read '{}': {err}", path.display()), None);
    let meta = if in_place {
        fs::symlink_metadata(path)
    } else {
        fs::metadata(path)
    }
    .map_err(read_error)?;
    if !meta.is_file() {
        return Err(Error::runtime(
            format!("'{}' is not a regular file", path.display()),
            None,
        ));
    }
    let source = fs::read_to_string(path).map_err(read_error)?;
    let formatted = format_with_width(&source, width).map_err(|mut err| {
        err.message = format!("{}: {}", path.display(), err.message);
        err
    })?;
    if in_place && source != formatted {
        #[cfg(unix)]
        if meta.nlink() != 1 {
            return Err(Error::runtime(
                format!("refusing to replace hard link '{}'", path.display()),
                None,
            ));
        }
        if meta.permissions().readonly() {
            return Err(Error::runtime(
                format!("'{}' is read-only", path.display()),
                None,
            ));
        }
        // A writable parent directory alone must not grant write access.
        OpenOptions::new().write(true).open(path).map_err(|err| {
            Error::runtime(format!("cannot write '{}': {err}", path.display()), None)
        })?;
    }
    Ok((source, formatted))
}

fn replace(path: &Path, source: &str, formatted: &str) -> io::Result<()> {
    let temp = path.with_file_name(format!(".dfl-fmt-{}.tmp", std::process::id()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(&temp)?;
    let result = (|| {
        file.write_all(formatted.as_bytes())?;
        let permissions = fs::symlink_metadata(path)?.permissions();
        file.set_permissions(permissions.clone())?;
        file.sync_all()?;
        let meta = fs::symlink_metadata(path)?;
        #[cfg(unix)]
        if meta.nlink() != 1 {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "link count changed during formatting",
            ));
        }
        if meta.permissions() != permissions || permissions.readonly() {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "permissions changed during formatting",
            ));
        }
        let current = meta
            .is_file()
            .then(|| fs::read_to_string(path))
            .transpose()?;
        if current.as_deref() == Some(formatted) {
            // Another argument may have named the same file.
            return fs::remove_file(&temp);
        }
        if current.as_deref() != Some(source) {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "input changed during formatting",
            ));
        }
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}
