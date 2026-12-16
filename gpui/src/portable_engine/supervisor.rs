//! Own the process until it is reaped. This thread never reads or writes a
//! child pipe, so it can enforce deadlines even when the audio pump blocks.
use super::*;
use std::process::ExitStatus;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};

pub(super) const STARTUP: Duration = Duration::from_secs(180);
pub(super) const DRAIN: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Starting(Instant),
    Running,
    Draining(Instant),
}
#[derive(Clone, Copy)]
enum Signal {
    Probe(Instant),
    Ready,
    Drain(Instant),
    Abort,
}
impl Phase {
    fn transition(self, signal: Signal) -> Option<Self> {
        match (self, signal) {
            (Self::Running, Signal::Probe(t)) => Some(Self::Starting(t)),
            (_, Signal::Abort) => None,
            (Self::Starting(_), Signal::Ready) => Some(Self::Running),
            (Self::Draining(a), Signal::Drain(b)) => Some(Self::Draining(a.min(b))),
            (_, Signal::Drain(t)) => Some(Self::Draining(t)),
            _ => Some(self),
        }
    }
    fn expired(self, now: Instant) -> bool {
        match self {
            Self::Starting(t) => now.duration_since(t) >= STARTUP,
            Self::Draining(t) => now.duration_since(t) >= DRAIN,
            Self::Running => false,
        }
    }
}

pub(super) struct Process {
    tx: Sender<Signal>,
    monitor: Option<JoinHandle<Result<ExitStatus, String>>>,
    readers: Vec<JoinHandle<()>>,
}
impl Process {
    pub fn own(
        mut child: Child,
        state: Arc<Mutex<EngineState>>,
        worker: bool,
        failed: Arc<AtomicBool>,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let monitor = thread::spawn(move || {
            let mut phase = if worker {
                Phase::Starting(Instant::now())
            } else {
                Phase::Running
            };
            let result = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break Ok(status),
                    Err(e) => break Err(format!("Helper wait failed: {e}")),
                    _ => {}
                }
                let stop = {
                    let s = state.lock().unwrap();
                    s.cancelled
                        .load(Ordering::Acquire)
                        .then_some(s.activity_started)
                };
                if failed.load(Ordering::Acquire) {
                    break Err("Session interrupted.".into());
                }
                if let Some(t) = stop {
                    if !worker {
                        break Err("Capture cancelled".into());
                    }
                    phase = phase.transition(Signal::Drain(t)).unwrap();
                }
                if phase.expired(Instant::now()) {
                    break Err(match phase {
                        Phase::Starting(_) => "Inference worker startup exceeded 180 seconds.",
                        _ => "Processing interrupted. Transcript may be incomplete.",
                    }
                    .into());
                }
                match rx.recv_timeout(Duration::from_millis(10)) {
                    Ok(signal) => match phase.transition(signal) {
                        Some(next) => phase = next,
                        None => break Err("Helper cancelled".into()),
                    },
                    Err(RecvTimeoutError::Disconnected) => break Err("Supervisor closed".into()),
                    Err(RecvTimeoutError::Timeout) => {}
                }
            };
            // Each helper has a dedicated process group on Unix. A descendant
            // retaining a pipe must not keep the readers alive after parent exit.
            #[cfg(unix)]
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            if result.is_err() {
                #[cfg(windows)]
                {
                    let mut kill = Command::new("taskkill");
                    configure_hidden(&mut kill);
                    let _ = kill
                        .args(["/PID", &child.id().to_string(), "/T", "/F"])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                }
                let _ = child.kill();
                let _ = child.wait();
            }
            if worker && !matches!(phase, Phase::Draining(_)) {
                failed.store(true, Ordering::Release);
            }
            result
        });
        Self {
            tx,
            monitor: Some(monitor),
            readers: vec![],
        }
    }
    pub fn reader(&mut self, handle: JoinHandle<()>) {
        self.readers.push(handle)
    }
    pub fn startup_deadline(&self) {
        let _ = self.tx.send(Signal::Probe(Instant::now()));
    }
    pub fn ready(&self) {
        let _ = self.tx.send(Signal::Ready);
    }
    pub fn drain(&self) {
        let _ = self.tx.send(Signal::Drain(Instant::now()));
    }
    pub fn finished(&self) -> bool {
        self.monitor.as_ref().is_none_or(JoinHandle::is_finished)
    }
    pub fn wait(mut self) -> Result<ExitStatus, String> {
        let result = self
            .monitor
            .take()
            .unwrap()
            .join()
            .map_err(|_| "Process monitor stopped")?;
        for reader in self.readers.drain(..) {
            reader.join().map_err(|_| "Worker output reader stopped")?;
        }
        result
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.tx.send(Signal::Abort);
        if let Some(handle) = self.monitor.take() {
            let _ = handle.join();
        }
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deadlines_never_restart_on_late_ready_or_repeated_stop() {
        let t = Instant::now();
        let starting = Phase::Starting(t);
        assert!(starting.expired(t + STARTUP));
        let stopping = starting.transition(Signal::Drain(t)).unwrap();
        let late = stopping
            .transition(Signal::Ready)
            .unwrap()
            .transition(Signal::Drain(t + DRAIN))
            .unwrap();
        assert_eq!(stopping, late);
        assert!(late.expired(t + DRAIN));
        assert!(late.transition(Signal::Abort).is_none());
    }
}
