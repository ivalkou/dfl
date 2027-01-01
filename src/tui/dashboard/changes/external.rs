//! Keep snapshot work and the graphical viewer off the live console lock.
use dfl::{
    error::{Error, Result},
    isolation::external_diff,
};
use std::{
    io,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        mpsc::{self, Receiver, TryRecvError},
        Mutex,
    },
    thread::JoinHandle,
};

// A gate or dashboard can close before its viewer. Only wait at CLI shutdown,
// after restoring the terminal, so the worker can remove its private copies.
static WORKERS: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());

pub(crate) fn finish_viewers() {
    let mut workers = WORKERS.lock().unwrap();
    if workers.iter().any(|w| !w.is_finished()) {
        crate::tui::console::stderr_line("Waiting for the external diff viewer to close…");
    }
    for worker in workers.drain(..) {
        let _ = worker.join();
    }
}

#[derive(Default)]
pub(super) struct Viewer {
    pending: Option<Receiver<Result<()>>>,
    pub error: Option<String>,
}

impl Viewer {
    pub fn waiting(&self) -> bool {
        self.pending.is_some()
    }

    pub fn open(&mut self, run: PathBuf, argv: Vec<String>) {
        if self.waiting() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        match std::thread::Builder::new().spawn(move || {
            let result = external_diff(&run).and_then(|snapshot| {
                let mut cmd = Command::new(&argv[0]);
                for arg in &argv[1..] {
                    match arg.as_str() {
                        "{{before}}" => cmd.arg(&snapshot.before),
                        "{{after}}" => cmd.arg(&snapshot.after),
                        _ => cmd.arg(arg),
                    };
                }
                launch(&mut cmd).map_err(|e| {
                    Error::runtime(
                        format!("Cannot open external diff with {}: {e}", argv[0]),
                        None,
                    )
                })
            });
            let _ = tx.send(result);
        }) {
            Ok(worker) => {
                let mut workers = WORKERS.lock().unwrap();
                workers.retain(|w| !w.is_finished());
                workers.push(worker);
                self.pending = Some(rx);
            }
            Err(e) => self.error = Some(format!("Cannot start external diff: {e}")),
        }
    }

    pub fn poll(&mut self) {
        let Some(rx) = &self.pending else { return };
        match rx.try_recv() {
            Ok(Ok(())) => (),
            Ok(Err(err)) => self.error = Some(err.to_string()),
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.error = Some("External viewer stopped unexpectedly".into())
            }
        }
        self.pending = None;
    }
}

fn launch(cmd: &mut Command) -> io::Result<()> {
    // FileMerge inherits opendiff's stdout. As in Git's opendiff driver,
    // drain the pipe to EOF even if the launcher exits immediately.
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let drain = io::copy(&mut child.stdout.take().unwrap(), &mut io::sink());
    let status = child.wait()?;
    drain?;
    if !status.success() {
        return Err(io::Error::new(io::ErrorKind::Other, status.to_string()));
    }
    Ok(())
}

#[test]
fn viewer_drains_output_and_reports_failure() {
    let start = std::time::Instant::now();
    launch(Command::new("sh").args(["-c", "(sleep 0.1; printf 'viewer output') &"])).unwrap();
    assert!(start.elapsed() >= std::time::Duration::from_millis(90));
    assert!(launch(Command::new("sh").args(["-c", "exit 7"]))
        .unwrap_err()
        .to_string()
        .contains('7'));
    assert!(launch(&mut Command::new("/nonexistent/dfl-viewer")).is_err());
}
