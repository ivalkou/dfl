use super::*;

pub(super) fn files(root: &Path) -> Result<Vec<PathBuf>> {
    if root.canonicalize().map_err(|e| failure(root, e))? != root {
        return Err(failure(root, "source directory redirected"));
    }
    if root.to_str().is_none() {
        return Err(failure(root, "source directory is not valid UTF-8"));
    }

    let mut pending = vec![root.to_owned()];
    let mut paths = Vec::new();
    while let Some(dir) = pending.pop() {
        if dir.canonicalize().map_err(|e| failure(&dir, e))? != dir {
            return Err(failure(&dir, "directory redirected"));
        }
        for entry in fs::read_dir(&dir).map_err(|e| failure(&dir, e))? {
            let entry = entry.map_err(|e| failure(&dir, e))?;
            let path = entry.path();
            let kind = entry.file_type().map_err(|e| failure(&path, e))?;
            if !kind.is_dir() && !kind.is_file() {
                continue;
            }
            let name = entry.file_name();
            let name = name
                .to_str()
                .ok_or_else(|| failure(&path, "file name is not valid UTF-8"))?;
            if matches!(
                name,
                ".git"
                    | "node_modules"
                    | ".venv"
                    | "__pycache__"
                    | ".pytest_cache"
                    | ".mypy_cache"
                    | ".ruff_cache"
                    | ".cache"
            ) || path.ends_with(".dfl/runs")
            {
                continue;
            }
            if kind.is_dir() {
                pending.push(path);
            } else {
                if path.canonicalize().map_err(|e| failure(&path, e))? != path {
                    return Err(failure(&path, "file redirected"));
                }
                paths.push(path);
            }
        }
    }
    paths.sort_unstable();
    Ok(paths)
}

// A directory entry may have changed since enumeration. Check the opened
// file, not just its name, before reading any potentially unrelated bytes.
pub(super) fn read(path: &Path) -> Result<Vec<u8>> {
    use std::io::Read;
    let error = |e| failure(path, e);
    let expected = fs::symlink_metadata(path).map_err(error)?;
    if !expected.is_file() || path.canonicalize().map_err(error)? != path {
        return Err(failure(path, "source file redirected"));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    // O_NOFOLLOW | O_NONBLOCK: don't follow a substituted link or wait on a FIFO.
    #[cfg(target_os = "macos")]
    options.custom_flags(0x100 | 0x4);
    #[cfg(target_os = "linux")]
    options.custom_flags(0o400000 | 0o4000);
    let mut file = options.open(path).map_err(error)?;
    let actual = file.metadata().map_err(error)?;
    if !actual.is_file() || path.canonicalize().map_err(error)? != path {
        return Err(failure(path, "source file redirected"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (expected.dev(), expected.ino()) != (actual.dev(), actual.ino()) {
            return Err(failure(path, "source file replaced"));
        }
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(error)?;
    Ok(bytes)
}
