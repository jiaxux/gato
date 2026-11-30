//! macOS-specific process utilities

use std::collections::HashMap;
use std::ffi::CString;
use std::process::Command;
use std::sync::OnceLock;

pub(super) use super::unix::{
    configure_process_group, kill_process_group, terminate_process_group,
};

/// Build `(children_map, parent_map)` by parsing `ps` output once.
pub(super) fn build_process_maps() -> (HashMap<u32, Vec<u32>>, HashMap<u32, u32>) {
    let mut children_map: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut parent_map: HashMap<u32, u32> = HashMap::new();

    let Ok(output) = Command::new("ps").args(["-o", "pid=,ppid=", "-A"]).output() else {
        return (children_map, parent_map);
    };

    if !output.status.success() {
        return (children_map, parent_map);
    }

    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut parts = line.split_whitespace();
        if let (Some(pid_str), Some(ppid_str)) = (parts.next(), parts.next()) {
            if let (Ok(child_pid), Ok(ppid)) = (pid_str.parse::<u32>(), ppid_str.parse::<u32>()) {
                children_map.entry(ppid).or_default().push(child_pid);
                parent_map.insert(child_pid, ppid);
            }
        }
    }

    (children_map, parent_map)
}

/// One `ps -A -ww -E -o command=` fork deciding, for each candidate `i`,
/// whether a live process belongs to it: a whitespace-delimited token exactly
/// equals `env_needles[i]` (anchored, matching the `KEY=VAL` env tokens `-E`
/// appends), or the line contains `cmdline_needles[i]`. `-ww` disables column
/// truncation; `-E` appends each owner-owned process's environment. If a `ps`
/// build rejects `-E`, the call fails closed to all `false` and recovery falls
/// back to the ledger. Best-effort: a failed `ps` yields all `false`.
pub(super) fn processes_matching(
    env_needles: &[String],
    cmdline_needles: &[Option<String>],
) -> Vec<bool> {
    let n = env_needles.len();
    let mut found = vec![false; n];
    if n == 0 {
        return found;
    }
    let Ok(output) = Command::new("ps")
        .args(["-A", "-ww", "-E", "-o", "command="])
        .output()
    else {
        return found;
    };
    if !output.status.success() {
        return found;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    match_ps_lines(&text, env_needles, cmdline_needles, &mut found);
    found
}

/// Pure line matcher for `ps -A -ww -E -o command=` output. Indexes the small
/// `env_needles` slice once (instead of allocating a per-line `HashSet` of
/// every process's environment) and exits early once every candidate matches.
fn match_ps_lines(
    text: &str,
    env_needles: &[String],
    cmdline_needles: &[Option<String>],
    found: &mut [bool],
) {
    let n = found.len();
    let mut env_index: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut cmd_indices: Vec<(usize, &str)> = Vec::new();
    let mut remaining = 0usize;
    for i in 0..n {
        let mut matchable = false;
        if !env_needles[i].is_empty() {
            env_index
                .entry(env_needles[i].as_str())
                .or_default()
                .push(i);
            matchable = true;
        }
        if let Some(needle) = cmdline_needles[i].as_deref().filter(|s| !s.is_empty()) {
            cmd_indices.push((i, needle));
            matchable = true;
        }
        if matchable {
            remaining += 1;
        }
    }
    if remaining == 0 {
        return;
    }

    for line in text.lines() {
        if remaining == 0 {
            break;
        }
        if !env_index.is_empty() {
            for token in line.split_whitespace() {
                if let Some(indices) = env_index.get(token) {
                    for &i in indices {
                        if !found[i] {
                            found[i] = true;
                            remaining -= 1;
                        }
                    }
                    if remaining == 0 {
                        break;
                    }
                }
            }
        }
        if remaining == 0 {
            break;
        }
        for &(i, needle) in &cmd_indices {
            if !found[i] && line.contains(needle) {
                found[i] = true;
                remaining -= 1;
                if remaining == 0 {
                    break;
                }
            }
        }
    }
}

/// Sample system memory using direct `sysctlbyname` syscalls (with cached
/// `hw.memsize`) plus `vm_stat` for reclaimable pages. PSI has no macOS
/// analogue and stays `None`.
pub(super) fn sample_memory() -> super::metrics::MemorySample {
    // Require both figures: total comes from a reliable sysctl but available is
    // parsed from vm_stat, so a vm_stat failure alone would otherwise read as a
    // false 100%. Report "unknown" (0/0) unless both are present.
    let (total_bytes, available_bytes) = match (
        cached_total_memory_bytes(),
        read_vm_stat().and_then(|s| parse_vm_stat_available(&s)),
    ) {
        (Some(total), Some(available)) => (total, available),
        _ => (0, 0),
    };

    super::metrics::MemorySample {
        total_bytes,
        available_bytes,
        psi_mem_some_avg10: None,
        psi_io_some_avg10: None,
        macos_pressure_level: sysctl_i32("kern.memorystatus_vm_pressure_level")
            .and_then(|v| u8::try_from(v).ok()),
    }
}

/// Sample host load average and swap usage via direct syscalls (`getloadavg` +
/// `sysctlbyname("vm.swapusage")`) with zero subprocess forks. Total CPU is
/// folded into [`process_snapshot_with_cpu`] so a single `ps` invocation serves
/// both host CPU and per-agent accounting.
pub(super) fn sample_system() -> super::metrics::SystemReading {
    let load = get_load_average();
    let swap = sysctl_swapusage().unwrap_or((0, 0));
    (None, None, load, swap)
}

pub(super) fn process_snapshot_with_cpu() -> (Vec<super::metrics::ProcessRecord>, Option<f64>) {
    let Ok(output) = Command::new("ps")
        .args(["-axo", "pid=,ppid=,rss=,%cpu=,time=,lstart="])
        .output()
    else {
        return (Vec::new(), None);
    };
    if !output.status.success() {
        return (Vec::new(), None);
    }
    let mut records = Vec::new();
    let mut total_cpu_percent = 0.0f64;
    let mut saw_cpu = false;
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Some((record, cpu_pct)) = parse_process_record_with_cpu(line) {
            total_cpu_percent += cpu_pct;
            saw_cpu = true;
            records.push(record);
        }
    }
    let cpu_fraction = saw_cpu.then(|| {
        let cpus = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1);
        (total_cpu_percent / 100.0 / cpus as f64).clamp(0.0, 1.0)
    });
    (records, cpu_fraction)
}

#[cfg(test)]
fn parse_process_record(line: &str) -> Option<super::metrics::ProcessRecord> {
    let mut parts = line.split_whitespace();
    let pid = parts.next()?.parse().ok()?;
    let ppid = parts.next()?.parse().ok()?;
    let rss_bytes = parts.next()?.parse::<u64>().ok()?.saturating_mul(1024);
    let cpu_seconds = parse_ps_time(parts.next()?)?;
    let start_id = stable_process_start_id_iter(parts)?;
    Some(super::metrics::ProcessRecord {
        pid,
        ppid,
        rss_bytes,
        cpu_seconds,
        start_id,
    })
}

fn parse_process_record_with_cpu(line: &str) -> Option<(super::metrics::ProcessRecord, f64)> {
    let mut parts = line.split_whitespace();
    let pid = parts.next()?.parse().ok()?;
    let ppid = parts.next()?.parse().ok()?;
    let rss_bytes = parts.next()?.parse::<u64>().ok()?.saturating_mul(1024);
    let cpu_percent = parts.next()?.parse::<f64>().ok()?;
    let cpu_seconds = parse_ps_time(parts.next()?)?;
    let start_id = stable_process_start_id_iter(parts)?;
    Some((
        super::metrics::ProcessRecord {
            pid,
            ppid,
            rss_bytes,
            cpu_seconds,
            start_id,
        },
        cpu_percent,
    ))
}

fn stable_process_start_id_iter<'a>(mut fields: impl Iterator<Item = &'a str>) -> Option<u64> {
    let first = fields.next()?;
    let mut hash: u64 = 0xcbf29ce484222325;
    for field in std::iter::once(first).chain(fields) {
        for byte in field.bytes().chain(std::iter::once(0)) {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
        }
    }
    Some(hash)
}

fn cached_total_memory_bytes() -> Option<u64> {
    static TOTAL: OnceLock<Option<u64>> = OnceLock::new();
    *TOTAL.get_or_init(|| sysctl_u64("hw.memsize"))
}

fn sysctl_u64(key: &str) -> Option<u64> {
    let name = CString::new(key).ok()?;
    let mut value: u64 = 0;
    let mut size = std::mem::size_of::<u64>();
    // SAFETY: `name` is NUL-terminated; `value` has `size` writable bytes.
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&mut value as *mut u64).cast::<libc::c_void>(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0 && size == std::mem::size_of::<u64>()).then_some(value)
}

fn sysctl_i32(key: &str) -> Option<i32> {
    let name = CString::new(key).ok()?;
    let mut value: i32 = 0;
    let mut size = std::mem::size_of::<i32>();
    // SAFETY: `name` is NUL-terminated; `value` has `size` writable bytes.
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&mut value as *mut i32).cast::<libc::c_void>(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0 && size == std::mem::size_of::<i32>()).then_some(value)
}

fn sysctl_cstr(key: &str) -> Option<String> {
    let name = CString::new(key).ok()?;
    let mut size: usize = 0;
    // SAFETY: querying required buffer size with NULL oldp.
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || size == 0 || size > 4096 {
        return None;
    }
    let mut buf = vec![0u8; size];
    // SAFETY: `buf` has `size` writable bytes.
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buf.as_mut_ptr().cast::<libc::c_void>(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return None;
    }
    let slice = &buf[..size.min(buf.len())];
    let nul = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    let s = std::str::from_utf8(&slice[..nul]).ok()?.trim();
    (!s.is_empty()).then(|| s.to_string())
}

fn get_load_average() -> Option<[f64; 3]> {
    let mut avg = [0.0f64; 3];
    // SAFETY: `avg` holds 3 `f64` entries.
    let rc = unsafe { libc::getloadavg(avg.as_mut_ptr(), 3) };
    (rc == 3).then_some(avg)
}

/// Mirror of Darwin `<sys/sysctl.h>` `struct xsw_usage` returned by
/// `sysctlbyname("vm.swapusage")`.
#[repr(C)]
struct XswUsage {
    xsu_total: u64,
    xsu_avail: u64,
    xsu_used: u64,
    xsu_pagesize: u32,
    xsu_encrypted: u32,
}

fn sysctl_swapusage() -> Option<(u64, u64)> {
    let name = CString::new("vm.swapusage").ok()?;
    let mut usage = XswUsage {
        xsu_total: 0,
        xsu_avail: 0,
        xsu_used: 0,
        xsu_pagesize: 0,
        xsu_encrypted: 0,
    };
    let mut size = std::mem::size_of::<XswUsage>();
    // SAFETY: `name` is NUL-terminated; `usage` matches Darwin `struct xsw_usage`.
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&mut usage as *mut XswUsage).cast::<libc::c_void>(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0 && size == std::mem::size_of::<XswUsage>())
        .then_some((usage.xsu_total, usage.xsu_used))
}

fn parse_ps_time(value: &str) -> Option<f64> {
    let (days, clock) = if let Some((days, clock)) = value.split_once('-') {
        (days.parse::<f64>().ok()?, clock)
    } else {
        (0.0, value)
    };
    let mut parts = clock.split(':');
    let first: f64 = parts.next()?.parse().ok()?;
    let second: f64 = parts.next()?.parse().ok()?;
    let seconds = match (parts.next(), parts.next()) {
        (None, _) => first * 60.0 + second,
        (Some(third_str), None) => {
            let third: f64 = third_str.parse().ok()?;
            first * 3600.0 + second * 60.0 + third
        }
        (Some(_), Some(_)) => return None,
    };
    Some(days * 86_400.0 + seconds)
}

fn read_vm_stat() -> Option<String> {
    let out = Command::new("vm_stat").output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Derive "available" bytes from `vm_stat`: (free + inactive) pages times the
/// reported page size. Inactive pages are reclaimable, so this mirrors the
/// spirit of Linux `MemAvailable`. It is an approximation, which is why macOS
/// leans on the native pressure level for its band rather than this number.
fn parse_vm_stat_available(vm_stat: &str) -> Option<u64> {
    let page_size = parse_vm_stat_page_size(vm_stat)?;
    let free = parse_vm_stat_pages(vm_stat, "Pages free")?;
    let inactive = parse_vm_stat_pages(vm_stat, "Pages inactive")?;
    Some((free + inactive).saturating_mul(page_size))
}

/// The page size from the `vm_stat` header: `Mach Virtual Memory Statistics:
/// (page size of 16384 bytes)`.
fn parse_vm_stat_page_size(vm_stat: &str) -> Option<u64> {
    let line = vm_stat.lines().next()?;
    let after = line.split("page size of").nth(1)?;
    after.split_whitespace().next()?.parse().ok()
}

/// A `vm_stat` page-count line like `Pages free:    123456.` (trailing period).
fn parse_vm_stat_pages(vm_stat: &str, key: &str) -> Option<u64> {
    for line in vm_stat.lines() {
        let Some((name, rest)) = line.split_once(':') else {
            continue;
        };
        if name.trim() != key {
            continue;
        }
        return rest.trim().trim_end_matches('.').parse().ok();
    }
    None
}

/// Per-boot identity from `kern.bootsessionuuid`: a UUID fixed for the boot's
/// lifetime. Read directly via `sysctlbyname` and cached once per process.
pub(super) fn boot_id() -> Option<String> {
    static ID: OnceLock<Option<String>> = OnceLock::new();
    ID.get_or_init(|| sysctl_cstr("kern.bootsessionuuid"))
        .clone()
}

/// Get the foreground process group leader for a shell PID
pub fn get_foreground_pid(shell_pid: u32) -> Option<u32> {
    // Use ps to get the foreground process group
    // ps -o tpgid= -p <pid> gives us the terminal foreground process group ID
    let output = Command::new("ps")
        .args(["-o", "tpgid=", "-p", &shell_pid.to_string()])
        .output()
        .ok()?;

    if !output.status.success() {
        return Some(shell_pid);
    }

    let tpgid: i32 = String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .ok()?;

    if tpgid <= 0 {
        return Some(shell_pid);
    }

    // Find a process in the foreground group
    find_process_in_group(tpgid as u32).or(Some(shell_pid))
}

/// Find a process belonging to the given process group
fn find_process_in_group(pgrp: u32) -> Option<u32> {
    // Use ps to find processes in this group
    // ps -o pid=,pgid= -A lists all processes with their PIDs and PGIDs
    let output = Command::new("ps")
        .args(["-o", "pid=,pgid=", "-A"])
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut parts = line.split_whitespace();
        if let (Some(pid_str), Some(pgid_str)) = (parts.next(), parts.next()) {
            if let (Ok(pid), Ok(proc_pgrp)) = (pid_str.parse::<u32>(), pgid_str.parse::<u32>()) {
                if proc_pgrp == pgrp {
                    return Some(pid);
                }
            }
        }
    }

    None
}

/// Prevents user-idle system sleep by holding a `caffeinate` child. `-i`
/// inhibits system idle sleep only, so the display still sleeps normally.
#[cfg(feature = "serve")]
pub(super) struct CaffeinateInhibitor {
    child: Option<std::process::Child>,
}

#[cfg(feature = "serve")]
impl CaffeinateInhibitor {
    pub(super) fn new() -> Self {
        Self { child: None }
    }

    fn release_inner(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(feature = "serve")]
impl Drop for CaffeinateInhibitor {
    fn drop(&mut self) {
        self.release_inner();
    }
}

#[cfg(feature = "serve")]
impl super::SleepInhibit for CaffeinateInhibitor {
    fn acquire(&mut self) -> anyhow::Result<()> {
        self.release_inner();
        if super::sleep_inhibit_unavailable() {
            return Ok(());
        }
        // `-w <daemon_pid>` makes caffeinate exit when the daemon exits, so
        // the assertion is released even on `std::process::exit`, a panic,
        // OOM, or `kill -9`, none of which run a `Drop`.
        let child = match Command::new("caffeinate")
            .args(["-i", "-w", &std::process::id().to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                super::latch_sleep_inhibit_unavailable(
                    "caffeinate not found; OS sleep will not be inhibited on this host",
                );
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        };
        self.child = Some(child);
        Ok(())
    }

    fn release(&mut self) {
        self.release_inner();
    }

    fn is_held_alive(&mut self) -> bool {
        super::sleep_inhibit_child_held_alive(
            &mut self.child,
            "caffeinate exited unexpectedly; OS sleep will not be inhibited on this host",
        )
    }
}

#[cfg(test)]
mod memory_tests {
    use super::*;

    const VM_STAT: &str = "\
Mach Virtual Memory Statistics: (page size of 16384 bytes)
Pages free:                              123456.
Pages active:                            654321.
Pages inactive:                          200000.
Pages speculative:                        10000.
Pages wired down:                        300000.
";

    #[test]
    fn test_parse_vm_stat_available() {
        assert_eq!(parse_vm_stat_page_size(VM_STAT), Some(16384));
        assert_eq!(parse_vm_stat_pages(VM_STAT, "Pages free"), Some(123456));
        assert_eq!(parse_vm_stat_pages(VM_STAT, "Pages inactive"), Some(200000));
        // available = (free + inactive) * page_size
        assert_eq!(
            parse_vm_stat_available(VM_STAT),
            Some((123456 + 200000) * 16384)
        );
        assert_eq!(parse_vm_stat_pages(VM_STAT, "Pages nonexistent"), None);
    }

    #[test]
    fn process_record_parses_stable_identity_and_cpu_time() {
        let time_cases = [
            ("03:04", Some(184.0)),
            ("02:03:04", Some(7_384.0)),
            ("1-02:03:04", Some(93_784.0)),
            ("1-02:x:04", None),
            ("1-02:03:bad", None),
        ];
        for (value, expected) in time_cases {
            assert_eq!(parse_ps_time(value), expected, "CPU time {value}");
        }

        let line = "42 1 512 1-02:03:04 Thu Aug 13 12:34:56 2026";
        let record = parse_process_record(line).unwrap();
        assert_eq!(record.cpu_seconds, 93_784.0);
        assert_ne!(record.start_id, 0);
        assert_eq!(
            record.start_id,
            parse_process_record(line).unwrap().start_id
        );

        let with_cpu = "42 1 512 12.5 1-02:03:04 Thu Aug 13 12:34:56 2026";
        let (rec_cpu, cpu_pct) = parse_process_record_with_cpu(with_cpu).unwrap();
        assert_eq!(rec_cpu.pid, 42);
        assert_eq!(rec_cpu.start_id, record.start_id);
        assert!((cpu_pct - 12.5).abs() < 1e-9);
    }

    #[test]
    fn match_ps_lines_matches_env_and_cmdline_and_exits_early() {
        let output = "\
/bin/zsh AOE_INSTANCE_ID=inst-a OTHER=1
/usr/bin/node --resume sid-beta-12345
/bin/sleep 30 AOE_INSTANCE_ID=inst-a-extra
";
        let env = vec![
            "AOE_INSTANCE_ID=inst-a".to_string(),
            String::new(),
            "AOE_INSTANCE_ID=missing".to_string(),
        ];
        let cmd = vec![None, Some("sid-beta-12345".to_string()), None];
        let mut found = vec![false; 3];
        match_ps_lines(output, &env, &cmd, &mut found);
        assert_eq!(found, vec![true, true, false]);
    }

    #[test]
    fn direct_macos_syscalls_return_valid_host_readings() {
        let total_mem = cached_total_memory_bytes().expect("hw.memsize");
        assert!(total_mem > 0);
        let load = get_load_average().expect("getloadavg");
        assert!(load.iter().all(|v| v.is_finite() && *v >= 0.0));
        let swap = sysctl_swapusage().expect("vm.swapusage");
        assert!(swap.1 <= swap.0 || swap.0 == 0);
    }
}
