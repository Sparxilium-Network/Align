//! Resource usage of running instances (read from /proc). Used by the GUI's status view.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use serde::Serialize;

use super::{Instance, Kind, Manager, Status, process::ProcHandle};

#[derive(Debug, Serialize)]
pub struct InstanceStats {
    pub name: String,
    pub kind: Kind,
    pub status: Status,
    /// Configured heap (-Xmx), e.g. "2G".
    pub memory: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uptime_secs: Option<u64>,
    /// CPU use since the previous read (100 = one full core). The first read after a start
    /// is the average since the process started.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_percent: Option<f64>,
    /// Resident memory of the java process (heap + JVM overhead).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rss_mb: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threads: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct HostStats {
    pub cpus: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load_avg: Option<[f64; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mem_total_mb: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mem_available_mb: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct StatsReport {
    pub host: HostStats,
    pub instances: Vec<InstanceStats>,
}

/// `utime + stime` (in clock ticks) and the thread count from /proc/<pid>/stat.
pub fn parse_proc_stat(stat: &str) -> Option<(u64, u32)> {
    // The command name (field 2) is in parentheses and may contain spaces.
    let rest = &stat[stat.rfind(')')? + 1..];
    let f: Vec<&str> = rest.split_whitespace().collect();
    // f[0] is field 3 (state): utime = field 14, stime = 15, num_threads = 20.
    let utime: u64 = f.get(11)?.parse().ok()?;
    let stime: u64 = f.get(12)?.parse().ok()?;
    let threads: u32 = f.get(17)?.parse().ok()?;
    Some((utime + stime, threads))
}

/// Value in kB of a `Key:   123 kB` line (/proc/<pid>/status, /proc/meminfo).
pub fn kb_field(text: &str, key: &str) -> Option<u64> {
    text.lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

#[cfg(unix)]
fn clock_ticks() -> f64 {
    // SAFETY: sysconf has no preconditions.
    let t = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if t > 0 { t as f64 } else { 100.0 }
}

#[cfg(not(unix))]
fn clock_ticks() -> f64 {
    100.0
}

fn proc_usage(p: &ProcHandle) -> (Option<f64>, Option<f64>, Option<u32>) {
    let Some(pid) = p.pid else { return (None, None, None) };
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok();
    let rss = std::fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()
        .and_then(|s| kb_field(&s, "VmRSS"))
        .map(|kb| (kb as f64 / 1024.0 * 10.0).round() / 10.0);
    let Some((ticks, threads)) = stat.as_deref().and_then(parse_proc_stat) else {
        return (None, rss, None);
    };
    let now = Instant::now();
    let prev = p.cpu_prev.lock().unwrap().replace((now, ticks));
    let (since, base) = match prev {
        Some((t, b)) if now.duration_since(t) >= Duration::from_millis(200) && ticks >= b => (t, b),
        _ => (p.started, 0),
    };
    let secs = now.duration_since(since).as_secs_f64();
    let cpu = (secs > 0.0).then(|| {
        let pct = (ticks - base) as f64 / clock_ticks() / secs * 100.0;
        (pct * 10.0).round() / 10.0
    });
    (cpu, rss, Some(threads))
}

fn host() -> HostStats {
    let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    let load_avg = std::fs::read_to_string("/proc/loadavg").ok().and_then(|s| {
        let v: Vec<f64> = s.split_whitespace().take(3).filter_map(|x| x.parse().ok()).collect();
        (v.len() == 3).then(|| [v[0], v[1], v[2]])
    });
    let mem = std::fs::read_to_string("/proc/meminfo").ok();
    let mb = |k| mem.as_deref().and_then(|m| kb_field(m, k)).map(|kb| kb / 1024);
    HostStats {
        cpus,
        load_avg,
        mem_total_mb: mb("MemTotal"),
        mem_available_mb: mb("MemAvailable"),
    }
}

impl Manager {
    async fn instance_stats(&self, inst: &Arc<Instance>) -> InstanceStats {
        let m = inst.meta();
        let status = inst.status();
        let mut s = InstanceStats {
            name: m.name.clone(),
            kind: m.kind,
            status,
            memory: m.memory.clone(),
            pid: None,
            uptime_secs: None,
            cpu_percent: None,
            rss_mb: None,
            threads: None,
        };
        if let Some(p) = inst.proc().filter(|p| !p.has_exited()) {
            s.pid = p.pid;
            s.uptime_secs = Some(p.started.elapsed().as_secs());
            (s.cpu_percent, s.rss_mb, s.threads) = proc_usage(&p);
        }
        s
    }

    /// Host memory/load and per-instance CPU and memory.
    pub async fn stats(&self) -> StatsReport {
        let all = self.all();
        let instances = futures::future::join_all(all.iter().map(|i| self.instance_stats(i))).await;
        StatsReport { host: host(), instances }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_stat_fields() {
        let stat = "1234 (java (x)) S 1 1234 1234 0 -1 4194560 100 0 0 0 250 50 0 0 20 0 42 0 9999 0 0";
        assert_eq!(parse_proc_stat(stat), Some((300, 42)));
    }

    #[test]
    fn kb_lines() {
        let s = "Name:\tjava\nVmRSS:\t  204800 kB\nThreads:\t42\n";
        assert_eq!(kb_field(s, "VmRSS"), Some(204800));
        assert_eq!(kb_field(s, "VmSwap"), None);
    }
}
