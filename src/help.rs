use dfl::error::{Error, Result};

pub fn overview() {
    println!(
        "DFL {} — Dark Factory Language

Usage: dfl <command> [options]

Commands:
  run      Run a workflow or select one interactively.
  exec     Run a workflow and print only its return value.
  resume   Continue a run or browse saved sessions.
  check    Validate a workflow, library, test suite, or config.
  test     Run workflow tests with mock results.
  fmt      Format workflows, libraries, test suites, or configs.
  view     Preview a workflow or export a tree, flowchart, or JSON.
  info     Show workflow or library metadata.
  doctor   Check the local setup without starting agents.
  version  Print the installed DFL version.
  help     Show this list or help for one command.

Use 'dfl help <command>' or 'dfl <command> --help' for details.",
        env!("CARGO_PKG_VERSION")
    );
}

const LAUNCH: &str =
    "  --workspace <dir>       Set the base directory (default: current directory).
  --prompt <text>         Set the special prompt parameter.
  --param <name=value>    Set a named parameter. Repeat for different names.
  --config <path>         Override the config file ($DFL_CONFIG).
  --adapter pi|codex      Select a built-in adapter (default: pi).
  --pi-command <cmd>      Override the Pi command line ($DFL_PI_CMD).
  --codex-command <exe>   Set the Codex executable ($DFL_CODEX_CMD).
  --agent-command <cmd>   Use an external command unless an adapter is selected.
  --log-dir <dir>         Write logs to <dir>/<run_id>/ instead of the default.

Use {{name}} in run prompts, bash commands and :env values, and
run-file parameter values.

CLI options override environment variables, then config settings.
Config: --config, $DFL_CONFIG, then $XDG_CONFIG_HOME/dfl/init.dfl
(or ~/.config/dfl/init.dfl). $DFL_ADAPTER selects an adapter.
$DFL_AGENT_CMD sets the external command. $PI_BIN is a fallback for Pi.

Log directory: --log-dir, $DFL_LOG_DIR, workflow :log-dir, config :log-dir.
The default log directory is <workspace>/.dfl/runs/<run_id>/logs/.";

const OUTPUT: &str = "  --output text|jsonl     Print text (default) or one JSON event per line.
  --verbose               Show full text output. Does not affect JSONL.";

pub fn show(command: &str) -> Result<()> {
    let page = match command {
        "help" => {
            "Usage: dfl help [<command>]

Omit the command to list all commands. For example, 'dfl help test',
'dfl test -h' and 'dfl test --help' show the same page."
        }
        "version" => {
            "Usage: dfl version

Print the CLI package version without loading configuration."
        }
        "doctor" => {
            "Usage: dfl doctor [options]

Check local settings, executables and directories without starting agents.
Exit with status 1 if a check fails.

  --workspace <dir>       Check this workspace instead of the current directory.
  --config <path>         Use this config file.
  --adapter pi|codex      Check the selected adapter.
  --output text|jsonl     Print text (default) or JSON Lines.

Example: dfl doctor --adapter codex --output jsonl"
        }
        "check" => {
            "Usage: dfl check <file.dfl> [--config <path>] [--adapter pi|codex]

Validate a workflow, library, test suite, or config without running steps.
Use --config to select the startup config and --adapter to check compatibility
with a specific adapter. To execute test cases, use 'dfl test'.

Example: dfl check examples/feature-with-review.dfl"
        }
        "test" => {
            "Usage: dfl test [<file.dfl> | --scope project|user|all]

Run one suite or discover suites by scope. Do not combine a file with --scope.
Each case uses a fresh workspace and mock results. DFL does not load init.dfl,
start agents, or run shell commands.

  project   Search .dfl/tests/ in the current directory (default).
  user      Search ~/.dfl/tests/.
  all       Search both directories.

Discovery succeeds if no suites exist. A missing explicit file is an error.

Examples:
  dfl test --scope all
  dfl test examples/feature.test.dfl"
        }
        "fmt" => {
            "Usage: dfl fmt [options] [--check] <file.dfl>...
       dfl fmt [options] --stdout <file.dfl>
       dfl fmt [options] --stdin

Format workflows, libraries, test suites, or configs in place by default.

  --check           Do not write files. Exit 1 if any file needs formatting.
  --stdout          Format one file and print the result.
  --stdin           Read from stdin and print the result.
  --config <path>   Read :format-width from this config (default width: 80).
  --width N         Set a positive target width and skip config loading.

Example: dfl fmt --check examples/*.dfl"
        }
        "view" => {
            "Usage: dfl view [<file.dfl>] [--workspace <dir>]
       dfl view <file.dfl> --output tree|graph|json [--workspace <dir>]

Preview all branches without executing steps. Omit the file to pick a workflow.
In a terminal, open an interactive graph. Redirect stdout for a plain tree.

Options:
  --workspace <dir>          Base for run-file paths (default: current directory).
  --output tree|graph|json   Print once and exit, even in a terminal.
                             JSON schema: schemas/view-v1.schema.json

Interactive controls:
  Tab        Switch between Graph and Tree
  ↑ ↓        Select a step       ← →   Pan horizontally
  Enter      Show details        j k   Scroll down or up
  Space      Fold [-] or unfold [+]
  Esc        Go back or quit

Examples:
  dfl view examples/parallel.dfl
  dfl view examples/parallel.dfl --output graph > graph.txt
  dfl view examples/parallel.dfl --output json > workflow.json"
        }
        "info" => {
            "Usage: dfl info <file.dfl>

Show workflow or library metadata, including workflow visibility and declared
parameters. DFL does not load configuration or run steps.

Example: dfl info examples/feature-with-review.dfl"
        }
        "run" => {
            "Usage: dfl run [<file.dfl>] [options]

Run a workflow. Omit the file to choose from .dfl/workflows/ in the current
directory and ~/.dfl/workflows/ (requires a terminal on stdin and stderr).
Use / to search, arrows to select, Enter to confirm and Esc to clear or cancel.
Simple terminals use a numbered prompt instead.
The picker asks for declared parameters that you did not supply.

Live: [1] Tree, [2] Graph, [3] Result. Tab moves forward, Shift+Tab back.
A dot marks an unread result.
Arrows select, Enter details, Space fold, f follow.
Result and Details follow new output. Use the arrows to scroll.
In Details, press l to expand or collapse the log.
Esc closes Details. Ctrl+C interrupts. After interruption, press r to resume
or Ctrl+R to rerun. After success or failure, r opens the rerun menu.
Confirm a new run with Enter. Press q to exit. Use --verbose for streaming text.

  --dry-run               Preview steps without starting agents or shell commands."
        }
        "exec" => {
            "Usage: dfl exec <file.dfl> [options]

Run a workflow and print only the root return value to stdout, or nothing if
there is no value. DFL writes logs and artifacts but no resumable journal.
This command does not accept --dry-run, --output or --verbose."
        }
        "resume" => {
            "Usage: dfl resume [<run_id>] [options]

Continue an interrupted or failed run with its saved settings and unchanged
sources. DFL skips completed steps and retries interrupted steps. In an
interactive text session, omit the ID to browse runs or open a completed run
read-only in Tree with recorded steps and Activity. Press 3 for Result.
Tab and Shift+Tab cycle through views. Use / to search. Enter opens step
details. Result and Details follow new output. Use the arrows to scroll.
In Details, press l to expand or collapse the log.
Esc closes Details. Ctrl+C interrupts. After interruption, press r to resume
or Ctrl+R to rerun. After success or failure, r opens the rerun menu.
Confirm a new run with Enter. Press q to exit. Read-only sessions cannot rerun.

  --workspace <dir>       Locate the saved run relative to this directory."
        }
        _ => {
            return Err(Error::parse(
                format!("unknown command '{command}'; run 'dfl help' to list commands"),
                None,
            ))
        }
    };
    println!("{page}");
    if matches!(command, "run" | "resume") {
        println!("{OUTPUT}");
    }
    if matches!(command, "run" | "exec") {
        println!("{LAUNCH}");
    }
    match command {
        "run" => println!(
            "Logs include run.jsonl, NNN-agent.jsonl, NNN-bash.stdout.log and
NNN-bash.stderr.log.
Use 'dfl resume' to browse saved runs.

Example: dfl run examples/hello.dfl --dry-run"
        ),
        "exec" => println!("\nExample: dfl exec examples/feature-with-review.dfl"),
        "resume" => println!("\nExample: dfl resume --workspace ./project"),
        _ => (),
    }
    Ok(())
}
