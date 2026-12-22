use std::collections::VecDeque;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use eframe::egui;
use russh::ChannelMsg;

use crate::session::runtime;
use crate::sftp::SshHandle;

const POLL_INTERVAL: Duration = Duration::from_secs(3);
/// Keep ~5 minutes of samples (3s interval) for sparklines.
pub const MONITOR_HISTORY_LEN: usize = 100;
/// Thresholds for status-bar load warnings (percent).
pub const WARN_CPU_PCT: f32 = 90.0;
pub const WARN_MEM_PCT: f32 = 90.0;
pub const WARN_DISK_PCT: u8 = 90;

const PROBE_CMD: &str = r#"sh -c 'echo "---CPU---"; head -n 1 /proc/stat 2>/dev/null; echo "---MEM---"; awk "/^(MemTotal|MemAvailable):/{print \$1,\$2}" /proc/meminfo 2>/dev/null; echo "---LOAD---"; cat /proc/loadavg 2>/dev/null; echo "---DISK---"; df -kP / 2>/dev/null | tail -n 1; echo "---NET---"; awk "NR>2 && \$1!~/^lo:/{rx+=\$2;tx+=\$10} END{print rx+0,tx+0}" /proc/net/dev 2>/dev/null'"#;

#[derive(Clone, Debug, Default)]
pub struct ServerStats {
    pub cpu_pct: Option<f32>,
    pub mem_used_kb: u64,
    pub mem_total_kb: u64,
    pub disk_pct: Option<u8>,
    pub load_1m: Option<f32>,
    pub net_rx_bps: Option<f64>,
    pub net_tx_bps: Option<f64>,
}

impl ServerStats {
    pub fn mem_pct(&self) -> Option<f32> {
        if self.mem_total_kb == 0 {
            None
        } else {
            Some((self.mem_used_kb as f64 / self.mem_total_kb as f64 * 100.0) as f32)
        }
    }

    pub fn has_any(&self) -> bool {
        self.cpu_pct.is_some()
            || self.mem_total_kb > 0
            || self.disk_pct.is_some()
            || self.load_1m.is_some()
    }
}

/// Rolling history for status-bar sparklines (CPU%, memory%, net rx/tx bytes/s).
#[derive(Clone, Default)]
pub struct MonitorHistory {
    pub cpu: VecDeque<f32>,
    pub mem: VecDeque<f32>,
    pub rx: VecDeque<f32>,
    pub tx: VecDeque<f32>,
}

impl MonitorHistory {
    pub fn push(&mut self, stats: &ServerStats) {
        fn push_capped(q: &mut VecDeque<f32>, v: f32) {
            q.push_back(v);
            while q.len() > MONITOR_HISTORY_LEN {
                q.pop_front();
            }
        }
        if let Some(cpu) = stats.cpu_pct {
            push_capped(&mut self.cpu, cpu);
        }
        if let Some(mem) = stats.mem_pct() {
            push_capped(&mut self.mem, mem);
        }
        if let Some(rx) = stats.net_rx_bps {
            push_capped(&mut self.rx, rx as f32);
        }
        if let Some(tx) = stats.net_tx_bps {
            push_capped(&mut self.tx, tx as f32);
        }
    }

    /// Returns a short warning label when CPU / memory / disk cross the warning thresholds.
    pub fn warning(stats: &ServerStats) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        if let Some(cpu) = stats.cpu_pct
            && cpu >= WARN_CPU_PCT
        {
            parts.push(format!("CPU {cpu:.0}%"));
        }
        if let Some(mem) = stats.mem_pct()
            && mem >= WARN_MEM_PCT
        {
            parts.push(format!("MEM {mem:.0}%"));
        }
        if let Some(disk) = stats.disk_pct
            && disk >= WARN_DISK_PCT
        {
            parts.push(format!("DISK {disk}%"));
        }
        if parts.is_empty() {
            None
        } else {
            Some(format!("{} 高负载", parts.join(" / ")))
        }
    }
}

pub struct MonitorMsg {
    pub tab_id: u64,
    pub stats: ServerStats,
}

pub struct TabMonitor {
    pub stats: Option<ServerStats>,
    pub history: MonitorHistory,
    stop_tx: tokio::sync::watch::Sender<bool>,
}

impl TabMonitor {
    pub fn start(
        handle: SshHandle,
        tab_id: u64,
        tx: Sender<MonitorMsg>,
        ctx: egui::Context,
    ) -> Self {
        let (stop_tx, mut stop_rx) = tokio::sync::watch::channel(false);
        runtime().spawn(async move {
            let mut prev_cpu: Option<(u64, u64)> = None;
            let mut prev_net: Option<(u64, u64, Instant)> = None;

            loop {
                if *stop_rx.borrow() {
                    break;
                }
                match run_probe(&handle).await {
                    Ok(output) => {
                        let now = Instant::now();
                        let parsed = parse_probe(&output, &mut prev_cpu, &mut prev_net, now);
                        if parsed.has_any() {
                            if tx.send(MonitorMsg { tab_id, stats: parsed }).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                        }
                    }
                    Err(_) => {
                        // Connection closed or exec unavailable; stop polling quietly.
                        break;
                    }
                }

                tokio::select! {
                    _ = stop_rx.changed() => {
                        if *stop_rx.borrow() {
                            break;
                        }
                    }
                    _ = tokio::time::sleep(POLL_INTERVAL) => {}
                }
            }
        });

        Self {
            stats: None,
            history: MonitorHistory::default(),
            stop_tx,
        }
    }
}

impl Drop for TabMonitor {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(true);
    }
}

async fn run_probe(handle: &SshHandle) -> Result<String, ()> {
    let mut channel = handle.channel_open_session().await.map_err(|_| ())?;
    channel.exec(true, PROBE_CMD).await.map_err(|_| ())?;

    let mut out = Vec::new();
    let deadline = tokio::time::sleep(Duration::from_secs(4));
    tokio::pin!(deadline);

    loop {
        tokio::select! {
            _ = &mut deadline => break,
            msg = channel.wait() => {
                match msg {
                    Some(ChannelMsg::Data { data }) => {
                        out.extend_from_slice(&data);
                        if out.len() > 16 * 1024 {
                            break;
                        }
                    }
                    Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => break,
                    _ => {}
                }
            }
        }
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

pub fn parse_probe(
    output: &str,
    prev_cpu: &mut Option<(u64, u64)>,
    prev_net: &mut Option<(u64, u64, Instant)>,
    now: Instant,
) -> ServerStats {
    let mut stats = ServerStats::default();
    let mut section = "";
    let mut mem_total = 0u64;
    let mut mem_avail = 0u64;

    for raw in output.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("---") && line.ends_with("---") {
            section = line;
            continue;
        }
        match section {
            "---CPU---" => {
                if let Some(rest) = line.strip_prefix("cpu") {
                    let nums: Vec<u64> = rest
                        .split_whitespace()
                        .filter_map(|s| s.parse::<u64>().ok())
                        .collect();
                    if nums.len() >= 4 {
                        let idle = nums[3] + nums.get(4).copied().unwrap_or(0);
                        let total: u64 = nums.iter().sum();
                        if let Some((pt, pi)) = *prev_cpu {
                            let dt = total.saturating_sub(pt);
                            let di = idle.saturating_sub(pi);
                            if dt > 0 {
                                let busy = dt.saturating_sub(di);
                                stats.cpu_pct =
                                    Some((busy as f64 / dt as f64 * 100.0).clamp(0.0, 100.0) as f32);
                            }
                        }
                        *prev_cpu = Some((total, idle));
                    }
                }
            }
            "---MEM---" => {
                let mut parts = line.split_whitespace();
                if let (Some(k), Some(v)) = (parts.next(), parts.next())
                    && let Ok(kb) = v.parse::<u64>() {
                        if k.starts_with("MemTotal") {
                            mem_total = kb;
                        } else if k.starts_with("MemAvailable") {
                            mem_avail = kb;
                        }
                    }
            }
            "---LOAD---" => {
                if let Some(first) = line.split_whitespace().next()
                    && let Ok(load) = first.parse::<f32>() {
                        stats.load_1m = Some(load);
                    }
            }
            "---DISK---" => {
                // Filesystem 1024-blocks Used Available Capacity Mounted
                for token in line.split_whitespace() {
                    if let Some(pct_str) = token.strip_suffix('%')
                        && let Ok(pct) = pct_str.parse::<u8>() {
                            stats.disk_pct = Some(pct.min(100));
                            break;
                        }
                }
            }
            "---NET---" => {
                let mut parts = line.split_whitespace();
                if let (Some(rx_s), Some(tx_s)) = (parts.next(), parts.next())
                    && let (Ok(rx), Ok(tx)) = (rx_s.parse::<u64>(), tx_s.parse::<u64>()) {
                        if let Some((prx, ptx, prev_t)) = *prev_net {
                            let secs = now.saturating_duration_since(prev_t).as_secs_f64();
                            if secs > 0.05 {
                                stats.net_rx_bps = Some(rx.saturating_sub(prx) as f64 / secs);
                                stats.net_tx_bps = Some(tx.saturating_sub(ptx) as f64 / secs);
                            }
                        }
                        *prev_net = Some((rx, tx, now));
                    }
            }
            _ => {}
        }
    }

    if mem_total > 0 {
        stats.mem_total_kb = mem_total;
        stats.mem_used_kb = mem_total.saturating_sub(mem_avail);
    }

    stats
}

pub fn format_rate(bps: f64) -> String {
    if bps >= 1024.0 * 1024.0 {
        format!("{:.1}M/s", bps / (1024.0 * 1024.0))
    } else if bps >= 1024.0 {
        format!("{:.0}K/s", bps / 1024.0)
    } else {
        format!("{:.0}B/s", bps)
    }
}

pub fn format_kb_as_gb(kb: u64) -> String {
    let gb = kb as f64 / (1024.0 * 1024.0);
    if gb >= 10.0 {
        format!("{gb:.0}G")
    } else {
        format!("{gb:.1}G")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_linux_probe_computes_deltas() {
        let sample1 = "\
---CPU---
cpu  1000 0 200 8800 0 0 0 0 0 0
---MEM---
MemTotal: 8388608
MemAvailable: 4194304
---LOAD---
0.42 0.35 0.28 1/200 1234
---DISK---
/dev/sda1 50000000 17000000 33000000 34% /
---NET---
100000 50000
";
        let sample2 = "\
---CPU---
cpu  1250 0 250 9500 0 0 0 0 0 0
---MEM---
MemTotal: 8388608
MemAvailable: 4194304
---LOAD---
0.50 0.36 0.29 2/201 1235
---DISK---
/dev/sda1 50000000 17000000 33000000 34% /
---NET---
304800 152400
";
        let t0 = Instant::now();
        let mut prev_cpu = None;
        let mut prev_net = None;
        let s1 = parse_probe(sample1, &mut prev_cpu, &mut prev_net, t0);
        assert_eq!(s1.cpu_pct, None);
        assert_eq!(s1.disk_pct, Some(34));
        assert!((s1.mem_pct().unwrap() - 50.0).abs() < 0.1);
        assert!((s1.load_1m.unwrap() - 0.42).abs() < 0.01);

        let t1 = t0 + Duration::from_secs(2);
        let s2 = parse_probe(sample2, &mut prev_cpu, &mut prev_net, t1);
        // dt = 1000, di = 700 => 30% CPU
        assert!((s2.cpu_pct.unwrap() - 30.0).abs() < 0.2);
        // rx delta = 204800 / 2 = 102400 B/s = 100K/s
        assert_eq!(format_rate(s2.net_rx_bps.unwrap()), "100K/s");
    }

    #[test]
    fn history_is_capped_and_warning_detects_high_load() {
        let mut h = MonitorHistory::default();
        let mut s = ServerStats {
            cpu_pct: Some(30.0),
            mem_used_kb: 50,
            mem_total_kb: 100,
            disk_pct: Some(40),
            ..Default::default()
        };
        assert_eq!(MonitorHistory::warning(&s), None);
        for i in 0..(MONITOR_HISTORY_LEN + 25) {
            s.cpu_pct = Some((i % 100) as f32);
            h.push(&s);
        }
        assert_eq!(h.cpu.len(), MONITOR_HISTORY_LEN);
        assert_eq!(h.mem.len(), MONITOR_HISTORY_LEN);
        s.cpu_pct = Some(95.0);
        s.mem_used_kb = 95;
        s.disk_pct = Some(91);
        let warn = MonitorHistory::warning(&s).expect("should warn");
        assert!(warn.contains("CPU"));
        assert!(warn.contains("MEM"));
        assert!(warn.contains("DISK"));
        // Only one metric over threshold still warns.
        s.mem_used_kb = 95;
        s.cpu_pct = Some(10.0);
        s.disk_pct = Some(10);
        let warn = MonitorHistory::warning(&s).expect("should warn for memory");
        assert!(!warn.contains("CPU"));
        assert!(warn.contains("MEM"));
        // All metrics low -> no warning.
        s.mem_used_kb = 10;
        assert_eq!(MonitorHistory::warning(&s), None);
    }
}
