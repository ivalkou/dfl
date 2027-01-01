//! Scrollback report for the live dashboard, never for read-only history.
use super::{console::*, Status};
use dfl::{
    isolation,
    journal::JournalSetup,
    runner::{recovery_command, ExitStats},
};
use std::path::Path;

// A foreground gate or Retry starts another runner without leaving this run.
pub fn accumulate(total: &mut ExitStats, mut next: ExitStats) {
    if total.run_dir.is_some() && total.run_dir == next.run_dir {
        next.elapsed += total.elapsed;
        next.steps += total.steps;
        next.steps_ok += total.steps_ok;
        next.steps_failed += total.steps_failed;
        next.usage_overflow = total.usage_overflow
            || next.pi_stats.merge(&total.pi_stats).is_err()
            || !next.pi_stats.cost_total.is_finite();
        for old in total.agents.drain(..) {
            if let Some(row) = next.agents.iter_mut().find(|row| row.name == old.name) {
                row.first_step = row.first_step.min(old.first_step);
                row.calls += old.calls;
                row.duration += old.duration;
                if let Some(n) = old.tokens {
                    row.tokens = Some(row.tokens.unwrap_or_default().saturating_add(n));
                }
                if let Some(cost) = old.cost {
                    *row.cost.get_or_insert(0.0) += cost;
                }
            } else {
                next.agents.push(old);
            }
        }
        next.agents.sort_by_key(|row| row.first_step);
    }
    *total = next;
}

fn table(stats: &ExitStats) -> Vec<String> {
    let mut rows = vec![];
    let tokens = !stats.usage_overflow && stats.agents.iter().any(|a| a.tokens.is_some());
    let cost = !stats.usage_overflow && stats.agents.iter().any(|a| a.cost.is_some());
    let row = |name: String, calls: String, time: String, usage: String, price: String| {
        let mut cells = vec![name, calls, time];
        if tokens {
            cells.push(usage);
        }
        if cost {
            cells.push(price);
        }
        cells
    };
    rows.push(row(
        "Agent".into(),
        "Calls".into(),
        "Time".into(),
        "Tokens".into(),
        "Cost".into(),
    ));
    for agent in &stats.agents {
        rows.push(row(
            diagnostic_text(&agent.name),
            agent.calls.to_string(),
            format_duration(agent.duration),
            agent.tokens.map(format_count).unwrap_or_else(|| "—".into()),
            agent.cost.map(format_cost).unwrap_or_else(|| "—".into()),
        ));
    }
    rows.push(row(
        "Total".into(),
        stats
            .agents
            .iter()
            .map(|a| a.calls)
            .sum::<usize>()
            .to_string(),
        format_duration(stats.elapsed),
        format_count(stats.pi_stats.total_tokens),
        format_cost(stats.pi_stats.cost_total),
    ));
    let widths: Vec<_> = (0..rows[0].len())
        .map(|i| {
            rows.iter()
                .map(|r| visible_width(&r[i]))
                .max()
                .unwrap_or_default()
        })
        .collect();
    let rule = dim(&format!(
        "  {}",
        "─".repeat(widths.iter().sum::<usize>() + 3 * (widths.len() - 1))
    ));
    let mut lines = vec![];
    for (i, cells) in rows.iter().enumerate() {
        if i == 1 || i == rows.len() - 1 {
            lines.push(rule.clone());
        }
        let cells = cells
            .iter()
            .enumerate()
            .map(|(i, value)| {
                let pad = " ".repeat(widths[i] - visible_width(value));
                if i == 0 {
                    format!("{value}{pad}")
                } else {
                    format!("{pad}{value}")
                }
            })
            .collect::<Vec<_>>();
        let row = cells.join("   ");
        let row = if i == 0 {
            bold_cyan(&row)
        } else if i == rows.len() - 1 {
            bold(&row)
        } else {
            row
        };
        lines.push(format!("  {row}"));
    }
    lines
}

const LABEL_WIDTH: usize = "Publication".len();

fn prefix(key: &str) -> String {
    format!("  {} ", bold(&format!("{key:<LABEL_WIDTH$}")))
}

fn field(key: &str, value: &str) -> String {
    let text = diagnostic_text(value);
    let text = match key {
        "Apply" | "Diff" => cyan(&text),
        "Publication" => match value {
            "applied" => green(&text),
            "pending" => yellow(&text),
            "conflicted" => red(&text),
            _ => dim(&text),
        },
        _ => text,
    };
    format!("{}{text}", prefix(key))
}

fn reason_lines(message: &str, width: usize) -> Vec<String> {
    let label = prefix("Reason");
    let indent = " ".repeat(visible_width(&label));
    let available = width.saturating_sub(indent.len()).max(1);
    message
        .lines()
        .flat_map(|line| wrap_visible_words(&diagnostic_text(line), available))
        .enumerate()
        .map(|(i, line)| {
            let start = if i == 0 { &label } else { &indent };
            format!("{start}{}", red(&line))
        })
        .collect()
}

pub fn render(
    stats: &ExitStats,
    file: &Path,
    base: &Path,
    setup: &JournalSetup,
    result: &dfl::Result<()>,
    gate: Option<&str>,
    changes: Option<&str>,
) -> Option<String> {
    let run = stats.run_dir.as_ref()?;
    let id = run.file_name()?.to_str()?;
    let (status, label) = Status::outcome(result);
    let label = gate.unwrap_or(label);
    let (marker, label) = match (gate, status) {
        (Some("waiting"), _) | (_, Status::Interrupted) => (yellow("■"), bold_yellow(label)),
        (None, Status::Completed) => (green("✓"), bold_green(label)),
        (None, Status::AutoApplyFailed) => (green("✓"), bold_yellow(label)),
        _ => (red("✗"), bold_red(label)),
    };
    let name = diagnostic_text(&file.file_name()?.to_string_lossy());
    let mut lines = vec![format!("{marker} {}  ·  {label}", bold(&name))];
    if let Err(err) = result {
        if err.is_workflow_failure() {
            lines.push(String::new());
            lines.extend(reason_lines(&err.message, terminal_width(1).unwrap_or(80)));
        }
    }
    lines.push(String::new());
    lines.push(field("Run", id));
    if let Some(project) = stats.workspace.as_ref().and_then(|p| p.file_name()) {
        lines.push(field("Project", &project.to_string_lossy()));
    }
    if let Some(branch) = &stats.branch {
        lines.push(field("Branch", branch));
    }
    lines.push(field(
        "Mode",
        if !setup.isolate {
            "direct"
        } else if setup.auto_apply {
            "isolated · auto-apply"
        } else {
            "isolated · manual apply"
        },
    ));
    lines.push(field(
        "Adapter",
        if setup.codex_tokens.is_some() {
            "codex"
        } else if setup.pi_tokens.is_some() {
            "pi"
        } else {
            "external"
        },
    ));
    if !stats.agents.is_empty() {
        lines.push(String::new());
        lines.extend(table(stats));
    }
    lines.push(String::new());
    let mut steps = format!(
        "{} subprocess attempt{}",
        stats.steps,
        if stats.steps == 1 { "" } else { "s" }
    );
    if stats.steps_failed != 0 {
        steps.push_str(&format!(
            " · {} ok · {} failed or interrupted",
            stats.steps_ok, stats.steps_failed
        ));
    }
    if stats.agents.is_empty() {
        steps.push_str(&format!(" · {}", format_duration(stats.elapsed)));
    }
    lines.push(field("Steps", &steps));
    let p = &stats.pi_stats;
    if stats.usage_overflow {
        lines.push(field("Usage", "Unavailable: adapter statistics overflow"));
    } else if p.total_tokens > 0 {
        lines.push(field(
            "Tokens",
            &format!(
                "in {} · out {} · cache {}",
                format_count(p.input_tokens),
                format_count(p.output_tokens),
                format_count(p.cache_read_tokens)
            ),
        ));
    }
    if !stats.usage_overflow && (p.turns > 0 || p.tools > 0) {
        lines.push(field("Tools", &format!("{} · {} turns", p.tools, p.turns)));
    }
    if let Some(changes) = changes {
        lines.push(field("Changes", changes));
    }
    if setup.isolate {
        let publication = isolation::publication_status(run);
        lines.push(field("Publication", publication));
        if publication == "pending" && gate.is_none() && changes != Some("No changes") {
            lines.push(field("Apply", &recovery_command("apply", id, base)));
            lines.push(field("Diff", &recovery_command("diff", id, base)));
        }
    }
    lines.push(String::new());
    if let Some(logs) = &stats.logs {
        lines.push(field("Logs", &logs.display().to_string()));
    }
    lines.push(field(
        "Artifacts",
        &run.join("artifacts").display().to_string(),
    ));
    Some(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dfl::runner::AgentExitStats;

    #[test]
    fn reason_wraps_sanitized_lines_at_the_value_column() {
        let lines = reason_lines("bad 界 test\r\n\x1b[2J", 20);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], format!("{}{}", prefix("Reason"), red("bad 界")));
        assert_eq!(lines[1], format!("              {}", red("test")));
        assert_eq!(lines[2], format!("              {}", red("^[[2J")));
        assert!(lines.iter().all(|line| visible_width(line) <= 20));
        assert_eq!(visible_width(&prefix("Publication")), 14);
        assert_eq!(visible_width(&prefix("Run")), 14);
    }

    #[test]
    fn only_explicit_failure_shows_reason_under_title() {
        let stats = ExitStats {
            run_dir: Some("runs/example".into()),
            ..Default::default()
        };
        let setup = JournalSetup {
            isolate: true,
            auto_apply: false,
            root_fingerprint: String::new(),
            log_root: None,
            log_base: None,
            pi_tokens: None,
            codex_tokens: None,
            agent_command: None,
            agent_timeout: Default::default(),
            bash_timeout: Default::default(),
            notifications: "auto".into(),
            bell: true,
        };
        let report = |result| {
            render(
                &stats,
                Path::new("demo.dfl"),
                Path::new("."),
                &setup,
                &result,
                None,
                Some("No changes"),
            )
            .unwrap()
        };
        let failed = report(Err(dfl::Error::workflow_failure("blocked", None)));
        let mut lines = failed.lines();
        assert!(lines.next().unwrap().contains("failed"));
        assert_eq!(lines.next(), Some(""));
        assert_eq!(
            lines.next().unwrap(),
            format!("{}{}", prefix("Reason"), red("blocked"))
        );
        assert!(failed.contains("Publication"));
        assert!(!failed.contains("Status"));
        if !dfl::style::color_out() {
            assert!(!failed.contains('\x1b'));
            assert!(failed.contains("  Reason      blocked\n\n  Run         example"));
        }
        assert!(!report(Err(dfl::Error::runtime("blocked", None))).contains("Reason"));
        assert!(!report(Ok(())).contains("Reason"));
    }

    #[test]
    fn retry_combines_usage_but_rerun_starts_fresh() {
        let mut segment = ExitStats {
            run_dir: Some("first".into()),
            agents: vec![AgentExitStats {
                name: "review".into(),
                calls: 1,
                tokens: Some(50),
                cost: Some(0.25),
                ..Default::default()
            }],
            ..Default::default()
        };
        segment.pi_stats.total_tokens = 50;
        segment.pi_stats.cost_total = 0.25;
        segment.pi_stats.cost_reported = true;
        let mut stats = segment.clone();
        accumulate(&mut stats, segment.clone());
        let lines = table(&stats);
        assert_eq!(lines.len(), 5);
        for row in [&lines[2], &lines[4]] {
            let cells: Vec<_> = row.split_whitespace().collect();
            assert_eq!(cells[1], "2");
            assert_eq!(cells[3], "100");
            assert!(cells[4].starts_with("$0.500"));
            assert_eq!(visible_width(cells[4]), 6);
        }
        stats.pi_stats.total_tokens = u64::MAX;
        accumulate(&mut stats, segment.clone());
        assert!(stats.usage_overflow);
        assert!(!table(&stats)[0].contains("Tokens"));
        segment.run_dir = Some("second".into());
        accumulate(&mut stats, segment.clone());
        assert_eq!(stats, segment);
    }
}
