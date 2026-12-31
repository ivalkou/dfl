//! Inspect pending external decisions or continue a run with a bound reply.
use crate::tui::gate::{matches_run_dir, pick, Item};
use crate::{help, history, run_resume, Terminal};
use dfl::config;
use dfl::error::{Error, Result};
use dfl::journal::{self, GateDecision, Journal};
use dfl::report::{print_gate_request, OutputFormat};
use std::fs;
use std::path::Path;

fn pending(base: &Path, id: &str) -> Result<Option<Item>> {
    let run = journal::locate_run_dir(base, id)?;
    let (journal, _) = Journal::inspect_snapshot(&run.join(journal::JOURNAL_FILE))?;
    let meta = journal.meta();
    if meta.run_id != id || !matches_run_dir(&journal, &run) {
        return Err(Error::runtime(
            format!("journal does not belong to run '{id}'"),
            None,
        ));
    }
    if journal.isolated() && dfl::isolation::publication_status(&run) != "pending" {
        return Err(Error::runtime(
            format!("run '{id}' is no longer available for review"),
            None,
        ));
    }
    Ok(journal.pending_gate().map(|request| Item {
        id: id.to_owned(),
        workflow: meta
            .root
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        request,
    }))
}

pub fn run(args: &[String]) -> Result<()> {
    let (mut base, mut output, mut request, mut file) = (None, None, None, None);
    let mut selected = Vec::new();
    let mut custom = None;
    let mut positional = Vec::new();
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .filter(|v| !v.is_empty() && !v.starts_with('-'))
                .ok_or_else(|| Error::parse(format!("{arg} requires a value"), None))
        };
        match arg {
            "--help" | "-h" => return help::show("gate"),
            "--workspace" if base.is_none() => base = Some(config::expand_tilde(value()?)),
            "--output" if output.is_none() => output = Some(OutputFormat::parse(value()?)?),
            "--request" if request.is_none() => request = Some(value()?),
            "--file" if file.is_none() => file = Some(value()?),
            _ if arg.starts_with("--select=") => selected.push(arg[9..].to_owned()),
            _ if arg.starts_with("--custom=") && custom.is_none() => {
                custom = Some(arg[9..].to_owned())
            }
            "--select" => selected.push(value()?.to_owned()),
            "--custom" if custom.is_none() => custom = Some(value()?.to_owned()),
            "--" => {
                positional.extend(args);
                break;
            }
            _ if !arg.starts_with('-') => positional.push(arg),
            _ => {
                return Err(Error::parse(
                    format!("gate: unexpected argument '{arg}'"),
                    None,
                ))
            }
        }
    }
    let base = base.as_deref().unwrap_or(Path::new("."));
    let output = output.unwrap_or_default();
    if positional.len() < 2 && (!selected.is_empty() || custom.is_some()) {
        return Err(Error::parse("--select and --custom require approve", None));
    }
    if positional.len() < 2 && (request.is_some() || file.is_some()) {
        return Err(Error::parse(
            "--file and --request require a gate action",
            None,
        ));
    }
    let Some(&id) = positional.first() else {
        let mut items = history::saved_ids(base)?
            .into_iter()
            .filter_map(|id| pending(base, &id).ok().flatten());
        if let Some(mut tty) = Terminal::open(output)? {
            let list = items.collect::<Vec<_>>();
            if let Some(index) = pick(&mut tty, &list)? {
                let item = &list[index];
                let current = pending(base, &item.id)?;
                if !current.is_some_and(|g| g.request.request_id == item.request.request_id) {
                    return Err(Error::runtime(
                        "gate changed; reopen the pending list",
                        None,
                    ));
                }
                return run_resume(&item.id, base, output, false, (Some(tty), None), None, None);
            }
        } else {
            for item in &mut items {
                print_gate_request(&item.id, &item.request, output);
            }
        }
        return Ok(());
    };
    let gate = pending(base, id)?
        .ok_or_else(|| Error::runtime(format!("run '{id}' has no pending gate"), None))?
        .request;
    let Some(&action) = positional.get(1) else {
        if let Some(tty) = Terminal::open(output)? {
            return run_resume(id, base, output, false, (Some(tty), None), None, None);
        }
        print_gate_request(id, &gate, output);
        return Ok(());
    };
    if request.is_some_and(|rid| rid != gate.request_id) {
        return Err(Error::runtime("stale gate request ID", None));
    }
    if !matches!(action, "approve" | "revise" | "reject" | "refresh") {
        return Err(Error::parse(
            "gate expects approve, revise, reject or refresh",
            None,
        ));
    }
    let comment = match (&positional[2..], file) {
        ([], None) => None,
        _ if action == "refresh" => return Err(Error::parse("refresh takes no comment", None)),
        ([text], None) => Some((*text).to_owned()),
        ([], Some(path)) => Some(
            fs::read_to_string(path)
                .map_err(|e| Error::runtime(format!("cannot read feedback '{path}': {e}"), None))?,
        ),
        _ => return Err(Error::parse("supply one comment or --file FILE", None)),
    };
    if action == "revise"
        && (!gate.allow_revise || comment.as_deref().unwrap_or_default().trim().is_empty())
    {
        return Err(Error::parse(
            "revise requires :on-revise and a nonblank comment",
            None,
        ));
    }
    let reply = GateDecision {
        request_id: gate.request_id.clone(),
        action: action.to_owned(),
        comment,
        selected,
        custom,
    };
    gate.validate_answer(&reply)
        .map_err(|message| Error::parse(message, None))?;
    run_resume(id, base, output, false, (None, None), None, Some(reply))
}
