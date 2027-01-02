//! Standalone installer for optional global instructions. No DFL runtime required.
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const TEXT: &str = include_str!("../.agents/skills/dfl/assets/global-instructions.md");
const BEGIN: &str = "<!-- dfl:begin -->\n";
const END: &str = "<!-- dfl:end -->\n";

// Stable FNV-1a checksum to detect local edits, not an authenticity check.
fn block(text: &str, separator: bool) -> String {
    let sum = text
        .bytes()
        .fold(0xcbf29ce484222325u64 ^ u64::from(separator), |sum, byte| {
            (sum ^ u64::from(byte)).wrapping_mul(0x100000001b3)
        });
    format!("{BEGIN}<!-- checksum: {sum:016x}; added-newline: {separator} -->\n{text}{END}")
}

fn change(old: &str, install: bool) -> Option<String> {
    if !old.contains("<!-- dfl:") {
        if !install {
            return Some(old.to_owned());
        }
        // Adopt only an exact standalone copy of the previously manual snippet.
        if old.is_empty() || old == TEXT {
            return Some(block(TEXT, false));
        }
        if old.contains("# DFL automation suggestions") {
            return None;
        }
        let separator = !old.ends_with('\n');
        let gap = if separator { "\n" } else { "" };
        return Some(format!("{old}{gap}{}", block(TEXT, separator)));
    }
    let (before, rest) = old.split_once(BEGIN)?;
    let (body, after) = rest.split_once(END)?;
    let (header, text) = body.split_once('\n')?;
    let separator = header.ends_with("true -->");
    if old.matches("<!-- dfl:").count() != 2
        || (!before.is_empty() && !before.ends_with('\n'))
        || block(text, separator) != format!("{BEGIN}{body}{END}")
    {
        return None;
    }
    if install {
        Some(format!("{before}{}{after}", block(TEXT, separator)))
    } else {
        let before = if separator && (after.is_empty() || after.starts_with('\n')) {
            before.strip_suffix('\n')?
        } else {
            before
        };
        Some(format!("{before}{after}"))
    }
}

fn exists(path: &Path) -> io::Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn read(path: &Path) -> io::Result<Option<String>> {
    if !exists(path)? {
        return Ok(None);
    }
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular file without links",
        ));
    }
    fs::read_to_string(path).map(Some)
}

fn save(path: &Path, old: Option<&str>, new: &str) -> io::Result<()> {
    fs::create_dir_all(path.parent().unwrap())?;
    let check = || {
        if read(path)?.as_deref() != old {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "file changed during installation",
            ));
        }
        Ok(())
    };
    if new.is_empty() {
        check()?;
        return fs::remove_file(path);
    }
    let temp = path.with_file_name(format!(".dfl-context-{}", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result = (|| {
        if old.is_none() {
            file.write_all(new.as_bytes())?;
            fs::hard_link(&temp, path)?;
            return fs::remove_file(&temp);
        }
        // Preserve the original file's permissions and platform metadata.
        check()?;
        let preserve = if cfg!(target_os = "linux") {
            "--preserve=all"
        } else {
            "-p"
        };
        let copied = std::process::Command::new("/bin/cp")
            .arg(preserve)
            .arg(path)
            .arg(&temp)
            .status()?;
        let original = path.symlink_metadata()?;
        let copy = temp.symlink_metadata()?;
        if !copied.success()
            || copy.ino() != file.metadata()?.ino()
            || (copy.uid(), copy.gid(), copy.mode())
                != (original.uid(), original.gid(), original.mode())
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "cannot preserve context file metadata",
            ));
        }
        file.set_len(0)?;
        file.write_all(new.as_bytes())?;
        check()?;
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn main() -> Result<(), String> {
    let install = match env::args().nth(1).as_deref() {
        Some("install-context") => true,
        Some("uninstall-context") => false,
        _ => return Err("Expected install-context or uninstall-context".into()),
    };
    let agent = env::var_os("AGENT").unwrap_or_else(|| "all".into());
    let agent = agent.to_str().ok_or("Invalid AGENT encoding")?;
    if !matches!(agent, "pi" | "codex" | "all") {
        return Err("Expected AGENT=pi, codex or all".into());
    }
    let mut pending = Vec::new();
    for (name, key, default) in [
        ("pi", "PI_CODING_AGENT_DIR", ".pi/agent"),
        ("codex", "CODEX_HOME", ".codex"),
    ] {
        if agent != "all" && agent != name {
            continue;
        }
        let dir = match env::var_os(key) {
            Some(path) => PathBuf::from(path),
            None => PathBuf::from(env::var_os("HOME").ok_or("HOME must be set")?).join(default),
        };
        if !dir.is_absolute()
            || dir.ancestors().any(|part| {
                // macOS uses system aliases for temporary directories.
                let system_alias = cfg!(target_os = "macos")
                    && (part == Path::new("/var") || part == Path::new("/tmp"));
                !system_alias && part.is_symlink()
            })
        {
            return Err(format!(
                "Expected an absolute agent directory, not a symlink: {}",
                dir.display()
            ));
        }
        let path = dir.join("AGENTS.md");
        let old = read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        if install {
            for other in ["AGENTS.override.md", "AGENTS.MD", "CLAUDE.md", "CLAUDE.MD"] {
                if other != "AGENTS.override.md" && (name != "pi" || old.is_some()) {
                    continue;
                }
                let other = dir.join(other);
                if exists(&other).map_err(|e| e.to_string())? {
                    return Err(format!("Conflicting context: {}", other.display()));
                }
            }
        }
        let original = old.as_deref().unwrap_or_default();
        let new = change(original, install).ok_or_else(|| {
            format!(
                "Review modified or ambiguous DFL instructions: {}",
                path.display()
            )
        })?;
        if new == original {
            println!("Unchanged: {}", path.display());
        } else if !pending.iter().any(|(p, _, _)| p == &path) {
            pending.push((path, old, new));
        }
    }
    for (path, old, new) in pending {
        save(&path, old.as_deref(), &new).map_err(|e| format!("{}: {e}", path.display()))?;
        println!("Updated: {}", path.display());
    }
    Ok(())
}
