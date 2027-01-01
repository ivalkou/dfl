//! Export each selection off the live console lock. The GUI may outlive DFL.
use dfl::{
    error::{Error, Result},
    isolation::external_diff,
};
use std::{
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        mpsc::{self, Receiver, TryRecvError},
        Mutex,
    },
    thread::JoinHandle,
};

// Finish in-flight exports on exit, never wait for the viewer or its pipes.
static EXPORTS: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());

pub(crate) fn finish_viewers() {
    for worker in EXPORTS.lock().unwrap().drain(..) {
        let _ = worker.join();
    }
}

#[derive(Default)]
pub(super) struct Viewer {
    pending: Vec<Receiver<Result<()>>>,
    pub error: Option<String>,
}

impl Viewer {
    pub fn waiting(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn open(&mut self, run: PathBuf, selected: String, argv: Vec<String>) {
        let mut exports = EXPORTS.lock().unwrap();
        exports.retain(|w| !w.is_finished());
        // Bound simultaneous workspace scans, not open comparison windows.
        if exports.len() >= 4 {
            self.error = Some("External diff exports busy; try again shortly".into());
            return;
        }
        let (tx, rx) = mpsc::channel();
        match std::thread::Builder::new().spawn(move || {
            let result = external_diff(&run, &selected).and_then(|snapshot| {
                let mut cmd = Command::new(&argv[0]);
                for arg in &argv[1..] {
                    match arg.as_str() {
                        "{{before}}" => cmd.arg(&snapshot.before),
                        "{{after}}" => cmd.arg(&snapshot.after),
                        _ => cmd.arg(arg),
                    };
                }
                let child = launch(&mut cmd)?;
                snapshot.persist();
                Ok(child)
            });
            match result {
                Ok(mut child) => {
                    std::thread::spawn(move || {
                        let result = child
                            .wait()
                            .map_err(|e| Error::runtime(format!("External viewer: {e}"), None))
                            .and_then(|status| {
                                if status.success() {
                                    Ok(())
                                } else {
                                    Err(Error::runtime(
                                        format!("External viewer failed: {status}"),
                                        None,
                                    ))
                                }
                            });
                        let _ = tx.send(result);
                    });
                }
                Err(err) => {
                    let _ = tx.send(Err(err));
                }
            }
        }) {
            Ok(worker) => {
                exports.push(worker);
                self.pending.push(rx);
            }
            Err(e) => self.error = Some(format!("Cannot start external diff: {e}")),
        }
    }

    pub fn poll(&mut self) {
        self.pending.retain(|rx| {
            match rx.try_recv() {
                Ok(Ok(())) => (),
                Ok(Err(err)) => self.error = Some(err.to_string()),
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => {
                    self.error = Some("External diff export stopped unexpectedly".into())
                }
            }
            false
        });
    }
}

fn launch(cmd: &mut Command) -> Result<Child> {
    cmd.process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| {
            Error::runtime(
                format!(
                    "Cannot open external diff with {}: {e}",
                    cmd.get_program().to_string_lossy()
                ),
                None,
            )
        })
}

#[test]
fn missing_viewer_reports_spawn_failure() {
    assert!(launch(&mut Command::new("/nonexistent/dfl-viewer")).is_err());
}
