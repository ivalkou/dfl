use dfl::error::{Error, Result};

pub fn overview() {
    println!(
        "DFL {} — Dark Factory Language

Usage: dfl <command> [options]

Commands:
  run        Run a workflow or select one interactively.
  exec       Run a workflow and print only its return value.
  resume     Continue a run or browse saved sessions.
  gate       List, inspect or answer pending review requests.
  workspace  Print the working directory of a run.
  diff       Show workspace changes for a run or checkpoint.
  fork       Start a new run from an isolated checkpoint.
  apply      Copy isolated changes to the original workspace.
  rollback   Undo the changes published by a run.
  discard    Remove isolated work and keep the logs.
  check      Validate a workflow, library, test suite, or config.
  test       Run workflow tests, optionally including integration cases.
  fmt        Format workflows, libraries, test suites, or configs.
  view       Preview a workflow or export a tree, flowchart, or JSON.
  info       Show workflow or library metadata.
  doctor     Check the local setup without starting agents.
  version    Print the installed DFL version.
  help       Show this list or help for one command.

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

Use {{name}} in run prompts, shell commands, run-script :args and :env
values, and run-file parameter values.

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
            "Usage: dfl test [<file.dfl> | --scope project|user|all] [--integration]

Run one suite or discover suites by scope. Do not combine a file with --scope.
By default, DFL skips integration cases. Mock cases use fresh workspaces
without loading init.dfl, starting agents, or running shell commands.

  --integration   Run both mock and integration cases.

Scopes:

  project   Search .dfl/tests/ in the current directory (default).
  user      Search ~/.dfl/tests/.
  all       Search both directories.

Discovery succeeds if no suites exist. A missing explicit file is an error.

Examples:
  dfl test --scope all
  dfl test examples/steps.test.dfl --integration"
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
  [v]        Switch between Graph and Tree (the hint shows the next view)
  [↑/↓]      Select a step       [←/→]     Pan horizontally
  [Enter]    Show details        [j]/[k]   Scroll down or up
  [Space]    Fold [-] or unfold [+]
  [Esc]      Go back or quit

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
Use [/] to search, [↑/↓] to select, [Enter] to confirm and [Esc] to cancel.
Simple terminals use a numbered prompt instead.
The picker asks for declared parameters that you did not supply.

Live: [1] Workflow, [2] Result, [3] Changes, [4] Artifacts.
[Tab] and [Shift+Tab] cycle tabs. In Artifacts: [Enter] full view, [e] edit after stopping.
In Workflow, [v] (v/V or м/М) switches between Tree and Graph. The view,
selected step and follow setting persist across tabs.
A dot marks an unread result. In Changes, select a checkpoint with [↑/↓],
then [→] to browse files. [Enter] opens the full diff; [Esc] goes back.
After an isolated run, press [p] on any tab outside the full diff, then [Enter]
to apply. If you quit with pending edits, press [3] to review or [q] to leave
without applying. In Changes: [u] rollback, [p] reapply, [x] discard, [f] fork
from a checkpoint. History is read-only.
In Tree and Graph: [↑/↓] select, [Enter] details, [Space] fold, [f] follow.
Result and Details follow new output. Use [↑/↓] to scroll.
In Details, press [l] to expand or collapse the log.
[Esc] closes Details. [Ctrl+C] interrupts. Press [r] to resume after interruption
or retry after failure. [Ctrl+R] opens the rerun menu in either case.
After success, [r] opens that menu. Confirm with [Enter]. Press [q] to exit.
Use --verbose for streaming text.

  --isolate               Run in a private Git snapshot with step checkpoints.
  --no-isolate            Work in place and disable automatic publication.
  --auto-apply            Isolate and publish changes after success.
  --no-auto-apply         Turn off publication but keep isolation settings.
  --dry-run               Preview steps without snapshots or publication.

CLI flags override :isolate and :auto-apply in init.dfl. A workflow header
can require isolation (:isolate #t) or direct execution (:isolate #f).
The requirement selects the mode if unspecified and rejects conflicts.
Otherwise both settings default to off. If publication fails, the workflow
is complete. Resolve conflicts and retry with 'dfl apply <run_id>'."
        }
        "exec" => {
            "Usage: dfl exec <file.dfl> [options]

Run a workflow and print only the root return value to stdout, or nothing if
there is no value. DFL writes logs and artifacts but no resumable journal.
This command does not accept --dry-run, --output, --verbose, --isolate
or automatic publication flags. If :isolate or :auto-apply is enabled,
use 'dfl run' or pass --no-isolate to work in place.
Workflows requiring :isolate #t cannot run with exec."
        }
        "workspace" => {
            "Usage: dfl workspace <run_id> [--workspace <dir>]

Print the absolute working directory, including for a running workflow.
Use --workspace to locate the run from its original base directory."
        }
        "diff" => {
            "Usage: dfl diff <run_id> [--step N | --applied] [--workspace <dir>]

Show a Git patch from the start of the run to the current working files.
For isolated runs, --step N shows changes from checkpoint N-1 to N.
Use --applied to show only changes DFL published, even after rollback.
Use --workspace to locate the run from its original base directory."
        }
        "fork" => {
            "Usage: dfl fork <run_id> --from N [options]

Start a new run with the isolated files, artifacts and progress saved at
checkpoint N. Use 0 for the initial snapshot. A parallel block counts as
one step. The source run stays intact. External effects are not undone.
Publication is manual by default, regardless of the source run.

  --auto-apply            Publish the new run after success.
  --no-auto-apply         Keep publication manual.

  --workspace <dir>       Locate the source run relative to this directory."
        }
        "apply" => {
            "Usage: dfl apply <run_id> [--workspace <dir>] [--output text|jsonl]

Copy isolated changes to the original workspace without staging them.
DFL refuses conflicting edits. Review the patch with 'dfl diff' first.
After rollback, apply restores the recorded changes, not later workspace edits.
Use --workspace to locate the run from its original base directory."
        }
        "rollback" => {
            "Usage: dfl rollback <run_id> [--workspace <dir>] [--output text|jsonl]

Undo only changes DFL published. Unrelated commits stay intact. DFL refuses
conflicts, including later commits touching published paths.
Review the changes with 'dfl diff <run_id> --applied'.
Use --workspace to locate the run from its original base directory."
        }
        "discard" => {
            "Usage: dfl discard <run_id> [--workspace <dir>] [--output text|jsonl]

Remove the isolated workspace and snapshots. Logs remain. This does not
undo published changes. To undo them, use rollback before discard.
Use --workspace to locate the run from its original base directory."
        }
        "gate" => {
            "Usage: dfl gate [<run_id> [approve|revise|reject|refresh] [comment]]
                [--request <id>] [--file <path>] [--select <id>]... [--custom <text>]
                [--workspace <dir>] [--output text|jsonl]

List pending gates, inspect one run, or answer and continue execution.
In a terminal, use [/] to search and [Enter] to review a request.
Use [↑/↓] to scroll, [←/→] to switch documents, [d] for details,
[a] to approve, [c] to request changes, [r] to reject, [e] to edit,
[f] to refresh or [q] to suspend.
Press [3] for read-only Changes. Press [Esc] or [3] to return to review.
Press [4] for Artifacts. [e] edits only files declared writable at this gate.
Use --output jsonl for noninteractive inspection. Explicit actions never prompt.
Use --request to bind the action to the reviewed revision. Supply a comment
inline or with --file. Revise requires a comment and a revision handler.
For choice gates, approve with --select <id> or, if allowed, --custom <text>
instead of a comment. Repeat --select for multiple selections when allowed.
Refresh requests a new review after manual edits. Waiting exits 3; rejection exits 4."
        }
        "resume" => {
            "Usage: dfl resume [<run_id>] [options]

Continue an interrupted or failed run with its saved settings and unchanged
sources. DFL skips completed steps and retries interrupted steps. In an
interactive text session, omit the ID to browse runs or open a completed run
read-only in [1] Workflow with recorded steps and Activity. Press [v] to
switch between Tree and Graph, [2] for Result, [3] for Changes or [4] for Artifacts.
[Tab] and [Shift+Tab] cycle through tabs. Use [/] to search the session list.
Resume keeps partial edits. Use fork for a saved checkpoint.
[Enter] opens step details. Result and Details follow new output.
Use [↑/↓] to scroll. In Details, press [l] to expand or collapse the log.
[Esc] closes Details. [Ctrl+C] interrupts. Press [r] to resume after interruption
or retry after failure. [Ctrl+R] opens the rerun menu in either case.
After success, [r] opens that menu. Confirm with [Enter]. Press [q] to exit.
Read-only sessions cannot rerun.
Resume keeps the saved publication policy unless you override it.

  --auto-apply            Publish an isolated run after success.
  --no-auto-apply         Disable automatic publication.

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
    if matches!(command, "view" | "run" | "resume" | "gate") {
        println!("\nLetter shortcuts accept either case on English and Russian layouts.\nUse the same physical key, e.g. [q] or [й]. Text fields keep what you type.");
    }
    if matches!(command, "run" | "resume" | "fork") {
        println!("{OUTPUT}");
    }
    if matches!(command, "run" | "exec") {
        println!("{LAUNCH}");
    }
    match command {
        "run" => println!(
            "Logs include run.jsonl, NNN-agent.jsonl, NNN-bash.* and NNN-script.*
attempt logs.
Use 'dfl resume' to browse saved runs. At a gate, review in the terminal or
press [q] to suspend. Use --output jsonl to run without interactive review.

Example: dfl run examples/hello.dfl --dry-run"
        ),
        "exec" => println!("\nExample: dfl exec examples/feature-with-review.dfl"),
        "resume" => println!("\nExample: dfl resume --workspace ./project"),
        _ => (),
    }
    Ok(())
}
