use std::collections::BTreeSet;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use crate::ast::Program;
use crate::check_source_at_workspace;
use crate::journal::fingerprint_bytes;

const NO_DESCRIPTION: &str = "(no description)";

/// A validated workflow discovered in one of the workflow directories.
#[derive(Debug, Clone)]
pub struct WorkflowCandidate {
    pub path: PathBuf,
    pub name: String,
    pub description: String,
    pub program: Program,
    pub source_fingerprint: String,
}

/// Result of scanning the workflow directories.
#[derive(Debug, Default)]
pub struct ScanResult {
    pub candidates: Vec<WorkflowCandidate>,
    pub warnings: Vec<String>,
}

/// Returns the workflow search directories: local first, then global if known.
pub fn default_workflow_dirs(cwd: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![cwd.join(".dfl").join("workflows")];
    if let Some(global) = global_workflows_dir() {
        if !dirs.contains(&global) {
            dirs.push(global);
        }
    }
    dirs
}

pub(crate) fn global_workflows_dir() -> Option<PathBuf> {
    global_workflows_dir_from(env::var_os("HOME"))
}

fn global_workflows_dir_from(home: Option<OsString>) -> Option<PathBuf> {
    home.filter(|value| !value.is_empty())
        .map(|home| PathBuf::from(home).join(".dfl").join("workflows"))
}

/// A bare run target without the .dfl suffix denotes a workflow name.
pub fn workflow_name(target: &Path) -> Option<&str> {
    target.to_str().filter(|name| {
        !matches!(*name, "" | "." | "..") && !name.contains('/') && !name.ends_with(".dfl")
    })
}

/// Look up a filename without loading either candidate. Explicit names include
/// hidden workflows, and only the selected source should produce diagnostics.
pub fn named_workflow_paths(
    cwd: &Path,
    name: &str,
    scope: Option<&str>,
) -> crate::Result<Vec<PathBuf>> {
    if workflow_name(Path::new(name)).is_none() {
        return Err(crate::Error::parse("expected a bare workflow name", None));
    }
    let dirs = match scope {
        Some("project") => vec![cwd.join(".dfl/workflows")],
        Some("user") => vec![global_workflows_dir().ok_or_else(|| {
            crate::Error::runtime("cannot resolve --scope user: HOME is not set", None)
        })?],
        None => default_workflow_dirs(cwd),
        Some(_) => return Err(crate::Error::parse("--scope expects project or user", None)),
    };
    let mut paths = Vec::new();
    for dir in &dirs {
        let path = dir.join(format!("{name}.dfl"));
        if workflow_entry_type(dir)?.is_some_and(|kind| kind.is_dir())
            && workflow_entry_type(&path)?.is_some_and(|kind| kind.is_file())
        {
            paths.push(path);
        }
    }
    if paths.is_empty() {
        let searched = dirs
            .iter()
            .map(|dir| dir.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(crate::Error::runtime(
            format!("workflow '{name}' not found; searched for '{name}.dfl' in: {searched}"),
            None,
        ));
    }
    Ok(paths)
}

fn workflow_entry_type(path: &Path) -> crate::Result<Option<fs::FileType>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata.file_type())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(crate::Error::runtime(
            format!("failed to inspect '{}': {err}", path.display()),
            None,
        )),
    }
}

/// Scans the given directories for regular `*.dfl` files without recursion
/// and without following symlinks. Missing directories are ignored.
pub fn scan_workflow_dirs(dirs: &[PathBuf]) -> ScanResult {
    scan_workflow_dirs_for_adapter(dirs, false)
}

pub fn scan_workflow_dirs_for_adapter(dirs: &[PathBuf], codex: bool) -> ScanResult {
    let base = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    scan_workflow_dirs_with_workspace(dirs, &base, codex)
}

pub fn scan_workflow_dirs_with_workspace(
    dirs: &[PathBuf],
    base_workspace: &Path,
    codex: bool,
) -> ScanResult {
    scan_dirs(dirs, |source, path| {
        check_source_at_workspace(source, path, base_workspace, codex)
    })
}

/// Only the view picker defers child diagnostics until expansion.
pub fn scan_preview_dirs(dirs: &[PathBuf], base_workspace: &Path) -> ScanResult {
    scan_dirs(dirs, |source, path| {
        crate::load_preview_with_base(source, path, Some(base_workspace)).map(|unit| unit.program)
    })
}

fn scan_dirs(dirs: &[PathBuf], load: impl Fn(&str, &Path) -> crate::Result<Program>) -> ScanResult {
    let mut result = ScanResult::default();
    let mut seen = BTreeSet::new();

    for dir in dirs {
        match fs::symlink_metadata(dir) {
            Ok(metadata) => {
                if !metadata.file_type().is_dir() {
                    continue;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                result.warnings.push(format!(
                    "skipping directory '{}': failed to inspect: {err}",
                    dir.display()
                ));
                continue;
            }
        }

        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(err) => {
                result.warnings.push(format!(
                    "skipping directory '{}': failed to read: {err}",
                    dir.display()
                ));
                continue;
            }
        };

        let mut paths = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) => {
                    result.warnings.push(format!(
                        "skipping an entry in '{}': failed to read: {err}",
                        dir.display()
                    ));
                    continue;
                }
            };
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(err) => {
                    result.warnings.push(format!(
                        "skipping entry '{}': failed to inspect: {err}",
                        entry.path().display()
                    ));
                    continue;
                }
            };
            if !file_type.is_file() {
                continue;
            }
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("dfl") {
                continue;
            }
            paths.push(path);
        }
        paths.sort();

        for path in paths {
            if !seen.insert(path.clone()) {
                continue;
            }
            let source = match fs::read_to_string(&path) {
                Ok(source) => source,
                Err(err) => {
                    result.warnings.push(format!(
                        "skipping '{}': failed to read: {err}",
                        path.display()
                    ));
                    continue;
                }
            };
            if crate::suite::is_suite(&source) {
                continue;
            }
            match load(&source, &path) {
                Ok(program) if program.library || program.hidden => continue,
                Ok(program) => {
                    let name = program.name.clone().unwrap_or_else(|| fallback_name(&path));
                    let description = program
                        .description
                        .clone()
                        .unwrap_or_else(|| NO_DESCRIPTION.to_string());
                    result.candidates.push(WorkflowCandidate {
                        path,
                        name,
                        description,
                        program,
                        source_fingerprint: fingerprint_bytes(source.as_bytes()),
                    });
                }
                Err(err) => {
                    result
                        .warnings
                        .push(format!("skipping '{}': {err}", path.display()));
                }
            }
        }
    }

    result
}

fn fallback_name(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| "workflow".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(name: &str) -> Self {
            let id = NEXT_TEMP.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "dfl-workflows-test-{}-{}-{name}",
                std::process::id(),
                id
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp dir");
            TempDir { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn resolves_local_and_global_directories() {
        let cwd = Path::new("/tmp/project");
        let dirs = default_workflow_dirs(cwd);
        assert_eq!(dirs[0], cwd.join(".dfl").join("workflows"));

        assert_eq!(global_workflows_dir_from(None), None);
        assert_eq!(
            global_workflows_dir_from(Some("/home/user".into())),
            Some(PathBuf::from("/home/user/.dfl/workflows"))
        );
        assert_eq!(global_workflows_dir_from(Some("".into())), None);
    }

    #[test]
    fn scans_local_then_global_sorted_and_skips_non_workflows() {
        let temp = TempDir::new("scan-order");
        let local = temp.path.join("local");
        let global = temp.path.join("global");
        fs::create_dir_all(local.join("nested")).unwrap();
        fs::create_dir_all(&global).unwrap();

        fs::write(
            local.join("b.dfl"),
            "(dfl 1 :name \"Bee\" :description \"second\")\n(log \"x\")\n",
        )
        .unwrap();
        fs::write(local.join("a.dfl"), "(dfl 1)\n(log \"x\")\n").unwrap();
        fs::write(local.join("notes.txt"), "ignored").unwrap();
        fs::write(
            local.join("nested").join("nested.dfl"),
            "(dfl 1)\n(log \"x\")\n",
        )
        .unwrap();
        fs::write(global.join("g.dfl"), "(dfl 1 :name \"Gee\")\n(log \"x\")\n").unwrap();
        fs::write(global.join("bad.dfl"), "(dfl 1\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(local.join("b.dfl"), local.join("link.dfl")).unwrap();

        let result = scan_workflow_dirs(&[local.clone(), global.clone()]);
        let names: Vec<&str> = result
            .candidates
            .iter()
            .map(|candidate| candidate.name.as_str())
            .collect();
        assert_eq!(names, vec!["a", "Bee", "Gee"]);
        assert_eq!(result.candidates[0].description, NO_DESCRIPTION);
        assert_eq!(result.candidates[0].path, local.join("a.dfl"));
        assert_eq!(result.candidates[1].description, "second");
        assert_eq!(result.candidates[2].description, NO_DESCRIPTION);
        assert_eq!(result.candidates[2].path, global.join("g.dfl"));
        assert_eq!(result.warnings.len(), 1);
        assert!(
            result.warnings[0].contains("bad.dfl"),
            "{:?}",
            result.warnings
        );
    }

    #[test]
    fn only_preview_lists_workflows_with_missing_resource_children() {
        let temp = TempDir::new("preview-children");
        let dirs = std::slice::from_ref(&temp.path);
        fs::write(
            temp.path.join("main.dfl"),
            r#"(dfl 1) (run-file #"missing.dfl")"#,
        )
        .unwrap();
        fs::write(temp.path.join("bad.dfl"), "(dfl 1) (run unknown \"task\")").unwrap();
        let preview = scan_preview_dirs(dirs, &temp.path);
        assert_eq!(preview.candidates.len(), 1);
        assert_eq!(preview.candidates[0].name, "main");
        assert_eq!(preview.warnings.len(), 1);
        assert!(scan_workflow_dirs_with_workspace(dirs, &temp.path, true)
            .candidates
            .is_empty());
    }

    #[test]
    fn missing_directories_are_ignored_and_not_created() {
        let temp = TempDir::new("missing-dirs");
        let missing_local = temp.path.join("missing-local");
        let missing_global = temp.path.join("missing-global");
        let result = scan_workflow_dirs(&[missing_local.clone(), missing_global.clone()]);
        assert!(result.candidates.is_empty());
        assert!(result.warnings.is_empty());
        assert!(!missing_local.exists());
        assert!(!missing_global.exists());
    }

    #[test]
    fn duplicate_paths_are_deduplicated() {
        let temp = TempDir::new("dedup");
        let dir = temp.path.join("workflows");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.dfl"), "(dfl 1)\n(log \"x\")\n").unwrap();
        let result = scan_workflow_dirs(&[dir.clone(), dir.clone()]);
        assert_eq!(result.candidates.len(), 1);
    }
}
