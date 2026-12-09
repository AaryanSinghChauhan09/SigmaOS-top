//! /proc-based process-table model for `top`.
//!
//! Faithful to procps-ng `top`: reads /proc/[pid]/stat, /status,
//! /proc/stat aggregate jiffies, /proc/meminfo; computes per-process
//! CPU% from jiffy deltas between two snapshots; renders a batch
//! (`top -b -n1`) style table sorted by CPU or MEM.

use std::collections::BTreeMap;
use std::path::Path;

/// Parsed /proc/[pid]/stat (fields after comm).
#[derive(Debug, Clone, PartialEq)]
pub struct ProcStat {
    pub pid: u32,
    /// comm with surrounding parens stripped.
    pub comm: String,
    pub state: char,
    pub ppid: u32,
    pub utime: u64,
    pub stime: u64,
    pub priority: i64,
    pub nice: i64,
    pub num_threads: u64,
    pub starttime: u64,
}

impl ProcStat {
    /// Parse /proc/[pid]/stat content.
    /// comm may contain spaces/parens — split after the LAST ')'.
    pub fn parse(text: &str) -> Option<Self> {
        let close = text.rfind(')')?;
        let (head, tail) = text.split_at(close + 1);
        let mut head_parts = head.split_whitespace();
        let pid: u32 = head_parts.next()?.parse().ok()?;
        let comm = head
            .trim_start_matches(&format!("{pid} "))
            .trim_start_matches('(')
            .trim_end_matches(')')
            .to_string();
        let f: Vec<&str> = tail.split_whitespace().collect();
        // f[0]=state, f[1]=ppid, ..., utime=f[11], stime=f[12]
        if f.len() < 20 {
            return None;
        }
        Some(Self {
            pid,
            comm,
            state: f[0].chars().next().unwrap_or('?'),
            ppid: f[1].parse().ok()?,
            utime: f[11].parse().ok()?,
            stime: f[12].parse().ok()?,
            priority: f[15].parse().ok()?,
            nice: f[16].parse().ok()?,
            num_threads: f[17].parse().ok()?,
            starttime: f[19].parse().ok()?,
        })
    }

    /// Total CPU jiffies consumed.
    pub fn cpu_jiffies(&self) -> u64 {
        self.utime + self.stime
    }
}

/// Parsed /proc/[pid]/status fields top cares about.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProcStatus {
    pub name: String,
    pub state: char,
    /// VmRSS in kB.
    pub rss_kb: u64,
    pub threads: u64,
    /// Uid line (real uid first).
    pub uid: u32,
    /// VmSize in kB.
    pub vsize_kb: u64,
}

impl ProcStatus {
    pub fn parse(text: &str) -> Self {
        let mut s = Self::default();
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("Name:") {
                s.name = v.trim().to_string();
            } else if let Some(v) = line.strip_prefix("State:") {
                s.state = v.trim().chars().next().unwrap_or('?');
            } else if let Some(v) = line.strip_prefix("Uid:") {
                s.uid = v
                    .split_whitespace()
                    .next()
                    .and_then(|x| x.parse().ok())
                    .unwrap_or(0);
            } else if let Some(v) = line.strip_prefix("VmRSS:") {
                // "VmRSS:    1234 kB"
                s.rss_kb = v
                    .split_whitespace()
                    .next()
                    .and_then(|x| x.parse().ok())
                    .unwrap_or(0);
            } else if let Some(v) = line.strip_prefix("VmSize:") {
                s.vsize_kb = v
                    .split_whitespace()
                    .next()
                    .and_then(|x| x.parse().ok())
                    .unwrap_or(0);
            } else if let Some(v) = line.strip_prefix("Threads:") {
                s.threads = v.trim().parse().unwrap_or(0);
            }
        }
        s
    }
}

/// Aggregate CPU jiffies from /proc/stat first line.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CpuJiffies {
    pub user: u64,
    pub nice: u64,
    pub system: u64,
    pub idle: u64,
    pub iowait: u64,
    pub irq: u64,
    pub softirq: u64,
    pub steal: u64,
}

impl CpuJiffies {
    /// Parse the `cpu  ...` aggregate line of /proc/stat.
    pub fn parse(text: &str) -> Option<Self> {
        let line = text.lines().find(|l| l.starts_with("cpu "))?;
        let nums: Vec<u64> = line
            .split_whitespace()
            .skip(1)
            .filter_map(|x| x.parse().ok())
            .collect();
        if nums.len() < 4 {
            return None;
        }
        Some(Self {
            user: nums[0],
            nice: nums.get(1).copied().unwrap_or(0),
            system: nums[2],
            idle: nums[3],
            iowait: nums.get(4).copied().unwrap_or(0),
            irq: nums.get(5).copied().unwrap_or(0),
            softirq: nums.get(6).copied().unwrap_or(0),
            steal: nums.get(7).copied().unwrap_or(0),
        })
    }

    /// Total jiffies across all states.
    pub fn total(&self) -> u64 {
        self.user
            + self.nice
            + self.system
            + self.idle
            + self.iowait
            + self.irq
            + self.softirq
            + self.steal
    }

    /// Jiffies spent not idle (busy).
    pub fn busy(&self) -> u64 {
        self.total() - self.idle - self.iowait
    }

    /// Delta between two samples.
    pub fn delta(&self, prev: &Self) -> Self {
        Self {
            user: self.user - prev.user,
            nice: self.nice - prev.nice,
            system: self.system - prev.system,
            idle: self.idle - prev.idle,
            iowait: self.iowait - prev.iowait,
            irq: self.irq - prev.irq,
            softirq: self.softirq - prev.softirq,
            steal: self.steal - prev.steal,
        }
    }
}

/// /proc/meminfo subset.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MemInfo {
    pub total_kb: u64,
    pub free_kb: u64,
    pub available_kb: u64,
    pub buffers_kb: u64,
    pub cached_kb: u64,
    pub swap_total_kb: u64,
    pub swap_free_kb: u64,
}

impl MemInfo {
    pub fn parse(text: &str) -> Self {
        let mut m = Self::default();
        for line in text.lines() {
            let mut it = line.split_whitespace();
            let Some(key) = it.next() else { continue };
            let val: u64 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
            match key.trim_end_matches(':') {
                "MemTotal" => m.total_kb = val,
                "MemFree" => m.free_kb = val,
                "MemAvailable" => m.available_kb = val,
                "Buffers" => m.buffers_kb = val,
                "Cached" => m.cached_kb = val,
                "SwapTotal" => m.swap_total_kb = val,
                "SwapFree" => m.swap_free_kb = val,
                _ => {}
            }
        }
        m
    }

    /// % of memory used (top-style: (total - free) / total).
    pub fn used_pct(&self) -> f64 {
        if self.total_kb == 0 {
            return 0.0;
        }
        (self.total_kb - self.free_kb) as f64 * 100.0 / self.total_kb as f64
    }
}

/// One row in the top process table.
#[derive(Debug, Clone, PartialEq)]
pub struct ProcRow {
    pub pid: u32,
    pub user: String,
    pub pr: i64,
    pub ni: i64,
    pub state: char,
    pub cpu_pct: f64,
    pub mem_pct: f64,
    pub vsize_kb: u64,
    pub rss_kb: u64,
    pub threads: u64,
    pub comm: String,
}

impl ProcRow {
    /// Build row from stat+status, cpu% from jiffy deltas.
    pub fn new(
        stat: &ProcStat,
        status: &ProcStatus,
        uid_name: &str,
        cpu_delta_jiffies: u64,
        total_delta_jiffies: u64,
        mem: &MemInfo,
    ) -> Self {
        let cpu_pct = if total_delta_jiffies == 0 {
            0.0
        } else {
            cpu_delta_jiffies as f64 * 100.0 / total_delta_jiffies as f64
        };
        let mem_pct = if mem.total_kb == 0 {
            0.0
        } else {
            status.rss_kb as f64 * 100.0 / mem.total_kb as f64
        };
        Self {
            pid: stat.pid,
            user: uid_name.to_string(),
            pr: stat.priority,
            ni: stat.nice,
            state: stat.state,
            cpu_pct,
            mem_pct,
            vsize_kb: status.vsize_kb,
            rss_kb: status.rss_kb,
            threads: status.threads.max(stat.num_threads),
            comm: if stat.comm.is_empty() {
                status.name.clone()
            } else {
                stat.comm.clone()
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Cpu,
    Mem,
    Pid,
}

/// Sort rows like top does (descending for cpu/mem, ascending pid).
pub fn sort_rows(rows: &mut [ProcRow], key: SortKey) {
    match key {
        SortKey::Cpu => {
            rows.sort_by(|a, b| b.cpu_pct.total_cmp(&a.cpu_pct).then(a.pid.cmp(&b.pid)))
        }
        SortKey::Mem => {
            rows.sort_by(|a, b| b.mem_pct.total_cmp(&a.mem_pct).then(a.pid.cmp(&b.pid)))
        }
        SortKey::Pid => rows.sort_by_key(|r| r.pid),
    }
}

/// Render batch-mode (`top -b -n1`) style table.
pub fn render_batch(rows: &[ProcRow], cpu: &CpuJiffies, mem: &MemInfo, ncpus: usize) -> String {
    let mut out = String::new();
    let busy_pct = if cpu.total() == 0 {
        0.0
    } else {
        cpu.busy() as f64 * 100.0 / cpu.total() as f64
    };
    out.push_str(&format!(
        "top - {} up,  load average: {:.2}, {:.2}, {:.2}\n",
        "batch", 0.0, 0.0, 0.0
    ));
    out.push_str(&format!(
        "Tasks: {} total,   1 running, {} sleeping,   0 stopped,   0 zombie\n",
        rows.len(),
        rows.iter().filter(|r| r.state == 'S').count()
    ));
    out.push_str(&format!(
        "%Cpu(s): {:.1} us, {:.1} sy, {:.1} ni, {:.1} id, {:.1} wa, {:.1} hi, {:.1} si, {:.1} st\n",
        cpu.user as f64 * 100.0 / cpu.total().max(1) as f64,
        cpu.system as f64 * 100.0 / cpu.total().max(1) as f64,
        cpu.nice as f64 * 100.0 / cpu.total().max(1) as f64,
        cpu.idle as f64 * 100.0 / cpu.total().max(1) as f64,
        cpu.iowait as f64 * 100.0 / cpu.total().max(1) as f64,
        cpu.irq as f64 * 100.0 / cpu.total().max(1) as f64,
        cpu.softirq as f64 * 100.0 / cpu.total().max(1) as f64,
        cpu.steal as f64 * 100.0 / cpu.total().max(1) as f64,
    ));
    out.push_str(&format!(
        "MiB Mem : {:8.1} total, {:8.1} free, {:8.1} used, {:8.1} buff/cache\n",
        mem.total_kb as f64 / 1024.0,
        mem.free_kb as f64 / 1024.0,
        (mem.total_kb - mem.free_kb) as f64 / 1024.0,
        (mem.buffers_kb + mem.cached_kb) as f64 / 1024.0,
    ));
    out.push_str(&format!(
        "MiB Swap: {:8.1} total, {:8.1} free, {:8.1} used. {} cpu{}\n",
        mem.swap_total_kb as f64 / 1024.0,
        mem.swap_free_kb as f64 / 1024.0,
        (mem.swap_total_kb - mem.swap_free_kb) as f64 / 1024.0,
        ncpus,
        if ncpus == 1 { "" } else { "s" }
    ));
    let _ = busy_pct;
    out.push_str("  PID USER      PR  NI    VIRT    RES    SHR S  %CPU  %MEM     TIME+ COMMAND\n");
    for r in rows {
        out.push_str(&format!(
            "{:>5} {:<8} {:>2} {:>3} {:>9.1}m {:>8.1}m {:>8.1}m {} {:>6.1} {:>6.1} {:>10} {}\n",
            r.pid,
            r.user,
            r.pr,
            r.ni,
            r.vsize_kb as f64 / 1024.0,
            r.rss_kb as f64 / 1024.0,
            0.0f64,
            r.state,
            r.cpu_pct,
            r.mem_pct,
            "0:00.00",
            r.comm,
        ));
    }
    out
}

/// Snapshot of /proc for one pass. For real CPU% you need two passes;
/// this model takes prev aggregates to compute deltas.
pub struct Snapshot {
    pub rows: Vec<ProcRow>,
    pub cpu: CpuJiffies,
    pub mem: MemInfo,
}

/// Parse /etc/passwd into uid -> name map.
pub fn parse_passwd(text: &str) -> BTreeMap<u32, String> {
    let mut m = BTreeMap::new();
    for line in text.lines() {
        let mut f = line.split(':');
        let (Some(name), Some(uid)) = (f.next(), f.next()) else {
            continue;
        };
        if let Ok(u) = uid.parse::<u32>() {
            m.insert(u, name.to_string());
        }
    }
    m
}

/// Load a snapshot from a procfs root (real /proc or fixture dir).
/// `prev_cpu`/`prev_jiffies` enable CPU% deltas; pass None for first pass
/// (cpu% will be 0). `passwd` maps uid -> login name (empty => numeric uid).
pub fn load_snapshot(
    proc_root: &Path,
    prev_cpu: Option<&CpuJiffies>,
    prev_jiffies: &BTreeMap<u32, u64>,
    passwd: &BTreeMap<u32, String>,
) -> io::Result<Snapshot> {
    let cpu_text = std::fs::read_to_string(proc_root.join("stat"))?;
    let cpu = CpuJiffies::parse(&cpu_text).unwrap_or_default();
    let total_delta = match prev_cpu {
        Some(p) => cpu.delta(p).total(),
        None => 0,
    };

    let mem_text = std::fs::read_to_string(proc_root.join("meminfo"))?;
    let mem = MemInfo::parse(&mem_text);

    let mut rows = Vec::new();
    let mut cur_jiffies = BTreeMap::new();
    for ent in std::fs::read_dir(proc_root)? {
        let ent = ent?;
        let name = ent.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let pid: u32 = match name.parse() {
            Ok(p) => p,
            Err(_) => continue,
        };
        let pdir = ent.path();
        let stat_text = match std::fs::read_to_string(pdir.join("stat")) {
            Ok(t) => t,
            Err(_) => continue,
        };
        let Some(stat) = ProcStat::parse(&stat_text) else {
            continue;
        };
        let status_text = std::fs::read_to_string(pdir.join("status")).unwrap_or_default();
        let status = ProcStatus::parse(&status_text);
        let cpu_j = stat.cpu_jiffies();
        cur_jiffies.insert(pid, cpu_j);
        let delta = match prev_jiffies.get(&pid) {
            Some(p) => cpu_j.saturating_sub(*p),
            None => 0,
        };
        let uname = passwd
            .get(&status.uid)
            .cloned()
            .unwrap_or_else(|| status.uid.to_string());
        rows.push(ProcRow::new(
            &stat,
            &status,
            &uname,
            delta,
            total_delta,
            &mem,
        ));
    }
    // caller sorts
    Ok(Snapshot { rows, cpu, mem })
}

use std::io;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stat_with_parens_comm() {
        // comm contains spaces and parens
        let text = "1234 (weird (name) proc) S 1 1234 1234 0 -1 4194304 100 0 0 0 50 25 0 0 20 0 3 0 99999 1000000 2000 18446744073709551615 1 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0";
        let s = ProcStat::parse(text).unwrap();
        assert_eq!(s.pid, 1234);
        assert_eq!(s.comm, "weird (name) proc");
        assert_eq!(s.state, 'S');
        assert_eq!(s.ppid, 1);
        assert_eq!(s.utime, 50);
        assert_eq!(s.stime, 25);
        assert_eq!(s.num_threads, 3);
    }

    #[test]
    fn parses_status() {
        let text = "Name:\tinit\nState:\tS (sleeping)\nUid:\t0\t0\t0\t0\nVmSize:\t  1234 kB\nVmRSS:\t   567 kB\nThreads:\t1\n";
        let s = ProcStatus::parse(text);
        assert_eq!(s.name, "init");
        assert_eq!(s.state, 'S');
        assert_eq!(s.uid, 0);
        assert_eq!(s.rss_kb, 567);
        assert_eq!(s.vsize_kb, 1234);
        assert_eq!(s.threads, 1);
    }

    #[test]
    fn parses_proc_stat_cpu() {
        let text = "cpu  100 20 300 1000 50 10 5 2\ncpu0 50 10 150 500 25 5 2 1\n";
        let c = CpuJiffies::parse(text).unwrap();
        assert_eq!(c.user, 100);
        assert_eq!(c.idle, 1000);
        assert_eq!(c.total(), 1487);
        let d = c.delta(&CpuJiffies {
            user: 50,
            nice: 10,
            system: 150,
            idle: 500,
            iowait: 25,
            irq: 5,
            softirq: 2,
            steal: 1,
        });
        assert_eq!(d.user, 50);
        assert_eq!(d.total(), 744);
    }

    #[test]
    fn parses_meminfo() {
        let text = "MemTotal:       16384000 kB\nMemFree:         2048000 kB\nMemAvailable:    8192000 kB\nBuffers:          512000 kB\nCached:          4096000 kB\nSwapTotal:       2048000 kB\nSwapFree:        1024000 kB\n";
        let m = MemInfo::parse(text);
        assert_eq!(m.total_kb, 16384000);
        assert_eq!(m.available_kb, 8192000);
        assert!((m.used_pct() - 87.5).abs() < 0.01);
    }

    #[test]
    fn cpu_pct_from_deltas() {
        let stat = ProcStat::parse("100 (p) R 1 100 100 0 -1 4194304 0 0 0 0 80 20 0 0 20 0 1 0 999 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0").unwrap();
        let status = ProcStatus::parse(
            "Name:\tp\nState:\tR\nVmRSS:\t100 kB\nVmSize:\t200 kB\nThreads:\t1\n",
        );
        let mem = MemInfo {
            total_kb: 1000,
            ..Default::default()
        };
        let row = ProcRow::new(&stat, &status, "root", 50, 200, &mem);
        assert!((row.cpu_pct - 25.0).abs() < 0.01);
        assert!((row.mem_pct - 10.0).abs() < 0.01);
    }

    #[test]
    fn sorts_by_cpu_desc() {
        let mut rows = vec![
            ProcRow {
                pid: 1,
                user: "a".into(),
                pr: 20,
                ni: 0,
                state: 'S',
                cpu_pct: 1.0,
                mem_pct: 5.0,
                vsize_kb: 0,
                rss_kb: 0,
                threads: 1,
                comm: "a".into(),
            },
            ProcRow {
                pid: 2,
                user: "b".into(),
                pr: 20,
                ni: 0,
                state: 'R',
                cpu_pct: 50.0,
                mem_pct: 1.0,
                vsize_kb: 0,
                rss_kb: 0,
                threads: 1,
                comm: "b".into(),
            },
        ];
        sort_rows(&mut rows, SortKey::Cpu);
        assert_eq!(rows[0].pid, 2);
        sort_rows(&mut rows, SortKey::Pid);
        assert_eq!(rows[0].pid, 1);
    }

    #[test]
    fn renders_batch_table() {
        let cpu = CpuJiffies {
            user: 50,
            nice: 0,
            system: 30,
            idle: 800,
            iowait: 10,
            irq: 5,
            softirq: 3,
            steal: 2,
        };
        let mem = MemInfo {
            total_kb: 100000,
            free_kb: 25000,
            available_kb: 50000,
            buffers_kb: 1000,
            cached_kb: 2000,
            swap_total_kb: 8000,
            swap_free_kb: 4000,
        };
        let row = ProcRow {
            pid: 42,
            user: "root".into(),
            pr: 20,
            ni: 0,
            state: 'S',
            cpu_pct: 12.5,
            mem_pct: 3.0,
            vsize_kb: 2048,
            rss_kb: 512,
            threads: 4,
            comm: "init".into(),
        };
        let out = render_batch(&[row], &cpu, &mem, 4);
        assert!(out.contains("%Cpu(s)"));
        assert!(out.contains("MiB Mem"));
        assert!(out.contains("init"));
        assert!(out.contains("42"));
    }
}
