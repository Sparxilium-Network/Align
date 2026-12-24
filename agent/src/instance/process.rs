//! Supervision of one Java server child process.

use std::{
    collections::VecDeque,
    path::Path,
    process::Stdio,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use regex::Regex;
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader},
    process::{ChildStdin, Command},
    sync::{mpsc, watch},
};

use crate::text::logs::{self, Level};

/// Paper/Folia: `Done (12.3s)! For help, type "help"`. Velocity: `[INFO]: Done (1.27s)!`.
static DONE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"Done \([0-9.,]+s\)! For help, type "help"|INFO\]: Done \([0-9.,]+s\)!\s*$"#).unwrap()
});

/// Live console lines kept per running instance (with color codes; see `tail_raw`).
pub const RECENT_LINES: usize = 1000;
const BOOT_LINES: usize = 20_000;

pub struct ProcHandle {
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    kill_tx: mpsc::Sender<()>,
    killed: AtomicBool,
    exited: watch::Receiver<Option<String>>,
    ready: watch::Receiver<bool>,
    /// Every output line until the server reported it finished booting.
    pub boot_lines: Arc<Mutex<Vec<String>>>,
    /// Ring buffer of the latest output lines, as printed (may contain ANSI colors).
    pub recent: Arc<Mutex<VecDeque<String>>>,
    pub started: Instant,
    /// OS process id of the java process (for resource usage).
    pub pid: Option<u32>,
    /// Previous CPU-time sample (time taken, CPU ticks), for CPU usage between two reads.
    pub cpu_prev: Mutex<Option<(Instant, u64)>>,
}

pub struct SpawnSpec<'a> {
    pub java: &'a Path,
    pub dir: &'a Path,
    pub jar: &'a Path,
    pub memory: &'a str,
    /// More options for the JVM, after Align's own (see `jvm_args`).
    pub jvm_args: &'a str,
    /// Velocity rejects Paper's `--nogui` argument.
    pub velocity: bool,
    /// Extra environment variables (Velocircon RCON settings for a proxy).
    pub env: Vec<(String, String)>,
}

/// Of a longer console line, this much of the start and `LINE_END` of the end are kept. The end
/// counts: output without a line break in front of it may end with the boot message.
const MAX_LINE: usize = 32 * 1024;
const LINE_END: usize = 1024;

/// Next output line without its line break, whatever its encoding (bytes that are not UTF-8 show
/// as U+FFFD); `None` at the end. The server's output must be read to the end: a closed pipe
/// breaks its console, and a full one stops the server.
async fn next_line(r: &mut (impl AsyncBufRead + Unpin)) -> std::io::Result<Option<String>> {
    let mut line = Vec::new();
    let mut rest = Vec::new();
    let mut any = false;
    loop {
        let buf = match r.fill_buf().await {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            b => b?,
        };
        if buf.is_empty() {
            break;
        }
        any = true;
        let end = buf.iter().position(|b| *b == b'\n');
        let part = &buf[..end.unwrap_or(buf.len())];
        let (start, more) = part.split_at(part.len().min(MAX_LINE - line.len()));
        line.extend_from_slice(start);
        rest.extend_from_slice(more);
        if rest.len() > LINE_END {
            rest.drain(..rest.len() - LINE_END);
        }
        let used = part.len() + usize::from(end.is_some());
        r.consume(used);
        if end.is_some() {
            break;
        }
    }
    line.append(&mut rest);
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    Ok(any.then(|| String::from_utf8_lossy(&line).into_owned()))
}

fn pump<R: AsyncRead + Unpin + Send + 'static>(
    r: R,
    ready_tx: Arc<watch::Sender<bool>>,
    boot: Arc<Mutex<Vec<String>>>,
    recent: Arc<Mutex<VecDeque<String>>>,
) {
    tokio::spawn(async move {
        let mut r = BufReader::new(r);
        while let Ok(Some(raw)) = next_line(&mut r).await {
            let line = crate::util::strip_colors(&raw);
            {
                let mut rc = recent.lock().unwrap();
                if rc.len() >= RECENT_LINES {
                    rc.pop_front();
                }
                rc.push_back(raw);
            }
            if !*ready_tx.borrow() {
                {
                    let mut b = boot.lock().unwrap();
                    if b.len() < BOOT_LINES {
                        b.push(line.clone());
                    }
                }
                if DONE_RE.is_match(&line) {
                    let _ = ready_tx.send(true);
                }
            }
        }
    });
}

impl ProcHandle {
    /// Start the server. `on_exit` runs once the process has ended (before waiters wake).
    pub fn spawn(
        spec: SpawnSpec<'_>,
        on_exit: impl FnOnce(String) + Send + 'static,
    ) -> Result<Arc<Self>> {
        let mut cmd = Command::new(spec.java);
        cmd.current_dir(spec.dir)
            .arg(format!("-Xms{}", spec.memory))
            .arg(format!("-Xmx{}", spec.memory))
            .arg("-Dterminal.jline=false")
            // Colors on stdout even though it is a pipe; the GUI shows them (logs_tail colors=true).
            // Everything else strips them; latest.log is written without them by the server.
            // terminal.ansi forces them in TerminalConsoleAppender (Velocity, older Paper); Paper
            // and Folia 26.x (Pearl console, kyori ansi) only follow net.kyori.ansi.colorLevel
            // when there is no terminal, as in the container.
            .arg("-Dterminal.ansi=true")
            .arg("-Dnet.kyori.ansi.colorLevel=indexed256")
            .args(spec.jvm_args.split_whitespace())
            .arg("-jar")
            .arg(spec.jar)
            .args(if spec.velocity { None } else { Some("--nogui") })
            .envs(spec.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .with_context(|| format!("cannot start java ({})", spec.java.display()))?;

        let (ready_tx, ready_rx) = watch::channel(false);
        let ready_tx = Arc::new(ready_tx);
        let (exit_tx, exit_rx) = watch::channel(None);
        let (kill_tx, mut kill_rx) = mpsc::channel::<()>(1);
        let boot_lines = Arc::new(Mutex::new(Vec::new()));
        let recent = Arc::new(Mutex::new(VecDeque::new()));

        if let Some(out) = child.stdout.take() {
            pump(out, ready_tx.clone(), boot_lines.clone(), recent.clone());
        }
        if let Some(err) = child.stderr.take() {
            pump(err, ready_tx.clone(), boot_lines.clone(), recent.clone());
        }
        let stdin = child.stdin.take();
        let pid = child.id();

        tokio::spawn(async move {
            let status = tokio::select! {
                s = child.wait() => s,
                _ = kill_rx.recv() => {
                    let _ = child.start_kill();
                    child.wait().await
                }
            };
            let desc = match status {
                Ok(s) => match s.code() {
                    Some(c) => format!("exit code {c}"),
                    None => "killed by signal".to_string(),
                },
                Err(e) => format!("wait failed: {e}"),
            };
            on_exit(desc.clone());
            let _ = exit_tx.send(Some(desc));
        });

        Ok(Arc::new(Self {
            stdin: tokio::sync::Mutex::new(stdin),
            kill_tx,
            killed: AtomicBool::new(false),
            exited: exit_rx,
            ready: ready_rx,
            boot_lines,
            recent,
            started: Instant::now(),
            pid,
            cpu_prev: Mutex::new(None),
        }))
    }

    pub async fn send_line(&self, line: &str) -> Result<()> {
        let mut g = self.stdin.lock().await;
        let stdin = g.as_mut().context("stdin closed")?;
        stdin.write_all(format!("{line}\n").as_bytes()).await?;
        stdin.flush().await?;
        Ok(())
    }

    pub fn kill(&self) {
        self.killed.store(true, Ordering::Relaxed);
        let _ = self.kill_tx.try_send(());
    }

    /// It was told to end at once rather than stopping by itself.
    pub fn was_killed(&self) -> bool {
        self.killed.load(Ordering::Relaxed)
    }

    /// Resolves once the server reported it finished booting; never, if the process ended
    /// first (the sender is gone then, which must not count as ready).
    pub async fn wait_ready(&self) {
        let mut rx = self.ready.clone();
        if rx.wait_for(|v| *v).await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    pub async fn wait_exit(&self) -> String {
        let mut rx = self.exited.clone();
        match rx.wait_for(|v| v.is_some()).await {
            Ok(v) => v.clone().unwrap_or_default(),
            Err(_) => "exited".to_string(),
        }
    }

    pub fn has_exited(&self) -> bool {
        self.exited.borrow().is_some()
    }

    /// Graceful stop via console `stop`, falling back to kill after `grace`.
    /// Paper drops a `stop` that it reads before the world is loaded, so a server that finishes
    /// booting meanwhile is told again, with the full time to save.
    /// Returns (forced, exit description).
    pub async fn stop(&self, grace: Duration) -> (bool, String) {
        if self.has_exited() {
            return (false, self.wait_exit().await);
        }
        let booting = !*self.ready.borrow();
        let _ = self.send_line("stop").await;
        if booting {
            tokio::select! {
                d = self.wait_exit() => return (self.was_killed(), d),
                _ = self.wait_ready() => { let _ = self.send_line("stop").await; }
                _ = tokio::time::sleep(grace) => {
                    tracing::warn!("server neither stopped nor finished booting within {grace:?}; killing");
                    self.kill();
                }
            }
        }
        match tokio::time::timeout(grace, self.wait_exit()).await {
            Ok(d) => (self.was_killed(), d),
            Err(_) => {
                tracing::warn!("server did not stop within {grace:?}; killing");
                self.kill();
                (true, self.wait_exit().await)
            }
        }
    }

    /// Error entries (with short stack traces) and warning count from the boot output.
    pub fn boot_summary(&self, max_errors: usize) -> (Vec<String>, usize, usize) {
        let text = self.boot_lines.lock().unwrap().join("\n");
        let entries = logs::entries(&text);
        let errs: Vec<_> = entries.iter().filter(|e| e.level == Level::Error).collect();
        let warns = entries.iter().filter(|e| e.level == Level::Warn).count();
        let list = errs
            .iter()
            .take(max_errors)
            .map(|e| logs::shorten(e, 8))
            .collect();
        (list, errs.len(), warns)
    }

    pub fn boot_text(&self) -> String {
        self.boot_lines.lock().unwrap().join("\n")
    }

    /// Last `n` console lines without color codes.
    pub fn tail(&self, n: usize) -> Vec<String> {
        self.tail_raw(n).iter().map(|l| crate::util::strip_colors(l)).collect()
    }

    /// Last `n` console lines as printed, with ANSI color codes.
    pub fn tail_raw(&self, n: usize) -> Vec<String> {
        let r = self.recent.lock().unwrap();
        r.iter().skip(r.len().saturating_sub(n)).cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn any_output_is_read_to_the_end() {
        let mut data = b"big5: \xa4\xa4\xff\r\n\n".to_vec();
        data.extend(std::iter::repeat_n(b'x', MAX_LINE * 3));
        data.extend(b"Done\nno line break");
        let mut r = BufReader::with_capacity(1000, &data[..]);
        let mut lines = vec![];
        while let Some(l) = next_line(&mut r).await.unwrap() {
            lines.push(l);
        }
        assert!(lines[0].starts_with("big5: \u{fffd}") && !lines[0].ends_with('\r'));
        assert_eq!((lines[1].as_str(), lines[2].len()), ("", MAX_LINE + LINE_END));
        assert!(lines[2].ends_with("xDone"));
        assert_eq!(lines[3..], ["no line break"]);
    }
}
