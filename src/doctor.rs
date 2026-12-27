//! Local diagnostics. Never invoke a configured command or create a probe file.
use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::tui::console;
use dfl::config::{self, Config};
use dfl::error::{Error, Result};
use dfl::report::{emit_line, json_string, OutputFormat};
use dfl::{interp, workflows};

struct Report {
    output: OutputFormat,
    section: &'static str,
    errors: usize,
    warnings: usize,
}

impl Report {
    fn section(&mut self, key: &'static str, title: &str) {
        self.section = key;
        if self.output.is_text() {
            println!("{}", console::bold_cyan(title));
        }
    }

    fn check(&mut self, name: &str, status: &str, message: &str) {
        let mark = match status {
            "error" => {
                self.errors += 1;
                console::bold_red("✗")
            }
            "warning" => {
                self.warnings += 1;
                console::bold_yellow("!")
            }
            "ok" => console::green("✓"),
            _ => console::dim("·"),
        };
        let safe: String = message
            .chars()
            .map(|c| if c.is_control() { '�' } else { c })
            .collect();
        let label = format!("{name:<18}");
        let label = match status {
            "error" => console::bold_red(&label),
            "warning" => console::bold_yellow(&label),
            "info" => console::dim(&label),
            _ => label,
        };
        emit_line(self.output, &format!("  {mark} {label} {safe}"), || {
            format!(
                r#"{{"type":"check","section":"{}","name":{},"status":"{}","message":{}}}"#,
                self.section,
                json_string(name),
                status,
                json_string(message)
            )
        });
    }

    fn configuration(&mut self, explicit: Option<&Path>) -> Option<Config> {
        self.section("config", "\nConfiguration");
        let (path, required) = config::resolve_config_path(explicit);
        let source = if explicit.is_some() {
            "--config"
        } else if required {
            "DFL_CONFIG"
        } else {
            "default"
        };
        let Some(path) = path else {
            self.check(source, "info", "No config path. Using built-in defaults.");
            return Some(Config::default());
        };
        let display = path.display();
        match fs::metadata(&path) {
            Err(e) if !required && e.kind() == ErrorKind::NotFound => {
                self.check(
                    source,
                    "info",
                    &format!("{display} not found. Using built-in defaults."),
                );
                return Some(Config::default());
            }
            Ok(m) if m.is_file() => (),
            _ => {
                self.check(source, "error", &format!("{display}: expected a readable config file. Check the path and permissions."));
                return None;
            }
        }
        match config::load_file(&path) {
            Ok(cfg) => {
                self.check(source, "ok", &format!("{display} (valid)"));
                Some(cfg)
            }
            Err(err) => {
                // Parser errors can contain arbitrary values from the config.
                let location = err
                    .span
                    .map(|s| format!(":{}:{}", s.line, s.col))
                    .unwrap_or_default();
                self.check(source, "error", &format!("{display}{location}: invalid or unreadable configuration. Check with dfl check --config <path> <path>."));
                None
            }
        }
    }

    fn adapters(&mut self, cfg: &Config, requested: Option<&str>, workspace: &Path) {
        let from_env = setting("DFL_ADAPTER");
        let selected = requested.or(from_env.as_deref()).or(cfg.adapter.as_deref());
        let external = selected.is_none() && super::external_command(cfg, None).is_some();
        let active = selected.unwrap_or(if external { "external" } else { "pi" });
        if selected.is_some() && !matches!(active, "pi" | "codex") {
            self.check("adapter", "error", "Unknown adapter. Select pi or codex.");
            return;
        }
        self.check("active adapter", "ok", active);
        let mut adapters = Vec::new();
        for (name, keys) in [
            ("pi", &["DFL_PI_CMD", "PI_BIN"][..]),
            ("codex", &["DFL_CODEX_CMD"][..]),
        ] {
            if name == active
                || cfg.adapter_configured(name)
                || keys.iter().any(|key| setting(key).is_some())
            {
                adapters.push(name);
            }
        }
        self.section("adapters", "\nAdapters");
        for &name in &adapters {
            let (tokens, hint) = if name == "pi" {
                (
                    super::pi_tokens(cfg.pi_command.clone(), cfg.pi_flags.clone(), None),
                    "Check :pi-command, DFL_PI_CMD or PI_BIN.",
                )
            } else {
                (
                    super::codex_tokens(cfg, None),
                    "Check :command or DFL_CODEX_CMD.",
                )
            };
            let failure = if name == active { "error" } else { "warning" };
            match tokens {
                Ok(argv) => self.executable(name, &argv[0], workspace, failure, hint),
                Err(_) => self.check(name, failure, &format!("Invalid command or flags. {hint}")),
            }
        }
        if external {
            self.executable("external (sh)", "sh", workspace, "error", "Check PATH.");
            self.check(
                "external command",
                "info",
                "Shell command contents not checked.",
            );
        }
        self.section("models", "\nModel profiles");
        // External commands receive Pi's profile settings when no adapter is selected.
        if external && !adapters.contains(&"pi") {
            adapters.push("pi");
        }
        for name in adapters {
            let local = cfg.for_adapter(name);
            if local.validate_agent_vars().is_err() {
                self.check(
                    name,
                    if name == active || (external && name == "pi") {
                        "error"
                    } else {
                        "warning"
                    },
                    "Unknown default profile. Check :agent-vars against :models.",
                );
            } else if local.models.is_empty() {
                self.check(name, "warning", "No model profiles configured.");
            } else {
                let names = local.models.keys().cloned().collect::<Vec<_>>().join(", ");
                self.check(name, "ok", &names);
            }
        }
        if let Some(model) = &cfg.agent_vars.model {
            self.check("default profile", "info", model);
        }
        if let Some(level) = &cfg.agent_vars.thinking {
            self.check("fallback thinking", "info", level);
        }
    }

    fn executable(&mut self, name: &str, exe: &str, workspace: &Path, failure: &str, hint: &str) {
        let executable = |path: &PathBuf| path.is_file() && access(path, EXECUTE);
        let found = if exe.contains('/') {
            Some(workspace.join(exe)).filter(executable)
        } else {
            // An unset PATH uses the system search path. An empty PATH searches cwd.
            let path = env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
            env::split_paths(&path)
                .map(|p| workspace.join(p).join(exe))
                .find(executable)
        };
        if let Some(path) = found {
            self.check(name, "ok", &path.to_string_lossy());
        } else {
            self.check(
                name,
                failure,
                &format!("Executable not found or not executable. {hint}"),
            );
        }
    }

    fn directory(&mut self, name: &str, path: &Path, optional: bool) {
        let mut probe = path;
        let (status, reason) = loop {
            match fs::metadata(probe) {
                Ok(m)
                    if m.is_dir()
                        && access(probe, EXECUTE | if optional { READ } else { WRITE }) =>
                {
                    break if probe == path {
                        ("ok", "")
                    } else {
                        ("info", " (not created yet)")
                    };
                }
                Err(e)
                    if e.kind() == ErrorKind::NotFound && fs::symlink_metadata(probe).is_err() =>
                {
                    if optional {
                        break ("info", " (not found)");
                    }
                    if name != "workspace" {
                        if let Some(parent) = probe.parent() {
                            probe = parent;
                            continue;
                        }
                    }
                    break ("error", " (not found; check --workspace)");
                }
                _ => {
                    break (
                        if optional { "warning" } else { "error" },
                        " (check directory type and permissions)",
                    )
                }
            }
        };
        self.check(name, status, &format!("{}{reason}", path.display()));
    }
}

// POSIX access checks the caller's permissions, including group membership and ACLs.
const EXECUTE: i32 = 1;
const WRITE: i32 = 2;
const READ: i32 = 4;
fn access(path: &Path, mode: i32) -> bool {
    use std::ffi::{c_char, CString};
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        fn access(path: *const c_char, mode: i32) -> i32;
    }
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: path is a live NUL-terminated string for the duration of the call.
    unsafe { access(path.as_ptr(), mode) == 0 }
}

fn setting(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| match name {
        "DFL_CONFIG" | "DFL_CODEX_CMD" | "PI_BIN" => !v.is_empty(),
        _ => !v.trim().is_empty(),
    })
}

pub fn run(
    workspace: Option<PathBuf>,
    config: Option<&Path>,
    adapter: Option<&str>,
    output: OutputFormat,
) -> Result<bool> {
    let cwd = env::current_dir()
        .map_err(|e| Error::runtime(format!("Cannot determine current directory: {e}"), None))?;
    let root = workspace
        .map(|p| cwd.join(p))
        .unwrap_or_else(|| cwd.clone());
    let mut report = Report {
        output,
        section: "system",
        errors: 0,
        warnings: 0,
    };
    report.section("system", concat!("DFL ", env!("CARGO_PKG_VERSION")));
    if output.is_jsonl() {
        report.check("version", "info", env!("CARGO_PKG_VERSION"));
    }
    report.check(
        "platform",
        "info",
        &format!("{} ({})", env::consts::OS, env::consts::ARCH),
    );
    if let Ok(path) = env::current_exe() {
        report.check("binary", "info", &path.to_string_lossy());
    }
    let cfg = report.configuration(config);
    if let Some(cfg) = &cfg {
        report.adapters(cfg, adapter, &root);
    }
    report.section("directories", "\nDirectories");
    report.directory("workspace", &root, false);
    if root.is_dir() {
        match interp::resolve_in_workspace(&root, ".dfl/runs", None) {
            Ok(path) => report.directory("runs", &path, false),
            Err(_) => report.check("runs", "error", "Check .dfl/runs permissions and symlinks. The path must stay inside the workspace."),
        }
    }
    let logs = setting("DFL_LOG_DIR")
        .map(|v| cwd.join(config::expand_tilde(&v)))
        .or_else(|| cfg.as_ref()?.log_dir.as_ref().map(|p| root.join(p)));
    if let Some(path) = logs {
        report.directory("logs", &path, false);
    }
    for (name, path) in ["project workflows", "global workflows"]
        .iter()
        .zip(workflows::default_workflow_dirs(&cwd))
    {
        report.directory(name, &path, true);
    }
    report.section("environment", "\nEnvironment");
    let mut any = false;
    for key in [
        "DFL_CONFIG",
        "DFL_ADAPTER",
        "DFL_PI_CMD",
        "PI_BIN",
        "DFL_CODEX_CMD",
        "DFL_AGENT_CMD",
        "DFL_LOG_DIR",
    ] {
        if setting(key).is_some() {
            report.check(key, "info", "set");
            any = true;
        }
    }
    if !any {
        report.check("overrides", "info", "None");
    }
    let Report {
        errors, warnings, ..
    } = report;
    let text = if errors + warnings == 0 {
        console::bold_green("\nAll checks passed.")
    } else {
        let summary = format!("\nErrors: {errors}  Warnings: {warnings}");
        if errors > 0 {
            console::bold_red(&summary)
        } else {
            console::bold_yellow(&summary)
        }
    };
    emit_line(output, &text, || {
        format!(r#"{{"type":"summary","errors":{errors},"warnings":{warnings}}}"#)
    });
    Ok(errors == 0)
}
