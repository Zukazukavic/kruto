//! The kernel's records of graphics-driver faults of this process, for the
//! report of a wait for the card that does not end
//! (`crate::host::await_fence`).
//!
//! This fork's earlier base watched Windows' event log for display-driver
//! errors here; the VIctory-NVIDIA base has no such watch, so on Windows
//! nothing is read. On Linux the kernel log is read when asked.

/// When [`start`] ran: the run's beginning, for [`kernel_lines`].
static STARTED: std::sync::OnceLock<std::time::SystemTime> = std::sync::OnceLock::new();

/// Notes the run's beginning (when the host device is made).
pub(crate) fn start() {
    let _ = STARTED.set(std::time::SystemTime::now());
}

/// The kernel's records of graphics-driver faults of this process since
/// the run began, and those around them ([`around`]); `None` if they
/// cannot be read. On Linux: the kernel log
/// through `journalctl -k` (the kernel's own `/dev/kmsg` is closed to users
/// when `kernel.dmesg_restrict` is 1, as on this machine), the lines of the
/// NVIDIA, AMD and Intel kernel drivers that name this process. Runs 3, 4
/// and 5 of 2026-11-27 each have NVIDIA "Xid 13 ... MMU Fault" lines for
/// their process from the moment their card stopped, and nothing in our
/// log. On Windows: not read (`None`).
///
/// With this process's lines come the graphics-driver lines that name no
/// process at all from the first of them on (NVIDIA writes some lines of a
/// fault without a pid): every such line around the stall, for its report.
/// Lines of other processes are left out; [`ours_count`] counts this
/// process's.
pub(crate) fn kernel_lines() -> Option<Vec<String>> {
    #[cfg(windows)]
    {
        None
    }
    #[cfg(not(windows))]
    {
        let since = STARTED
            .get()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs().saturating_sub(1));
        let out = std::process::Command::new("journalctl")
            .args(["-k", "-q", "--no-pager", "-o", "short-precise", &format!("--since=@{since}")])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        out.status.success().then(|| around(&String::from_utf8_lossy(&out.stdout), std::process::id()))
    }
}

/// How many of `lines` name this process ([`kernel_lines`] has others).
pub(crate) fn ours_count(lines: &[String]) -> usize {
    let pid = std::process::id();
    lines.iter().filter(|l| names(l, pid)).count()
}

/// Kernel lines for a report: all of them (up to `most`, then how many
/// more), one to a line.
pub(crate) fn listed(lines: &[String], most: usize) -> String {
    use std::fmt::Write;
    if lines.is_empty() {
        return "none".into();
    }
    let mut text = format!("{} lines:", lines.len());
    for line in lines.iter().take(most) {
        let _ = write!(text, "\n    {line}");
    }
    if lines.len() > most {
        let _ = write!(text, "\n    ... and {} more", lines.len() - most);
    }
    text
}

fn driver(l: &str) -> bool {
    ["NVRM", "amdgpu", "i915", " xe "].iter().any(|d| l.contains(d))
}

/// Whether a kernel line names process `pid` ("pid=N," in NVIDIA's Xid
/// lines, "pid N" in amdgpu's).
fn names(l: &str, pid: u32) -> bool {
    let words = words(l);
    words.windows(2).any(|w| w[0] == "pid" && w[1] == pid.to_string())
}

/// Whether a kernel line names any process.
fn names_any(l: &str) -> bool {
    words(l).iter().any(|&w| w == "pid")
}

fn words(l: &str) -> Vec<&str> {
    l.split(|c: char| c.is_whitespace() || c == ',' || c == '=' || c == ':').collect()
}

/// Of kernel log lines, those of a graphics kernel driver that name the
/// process `pid` ("pid=N," in NVIDIA's Xid lines, "pid N" in amdgpu's).
#[cfg(test)]
fn ours(log: &str, pid: u32) -> Vec<String> {
    log.lines().filter(|l| driver(l) && names(l, pid)).map(str::to_owned).collect()
}

/// [`ours`], and from the first of them on the driver lines that name no
/// process.
#[cfg_attr(windows, allow(dead_code))]
fn around(log: &str, pid: u32) -> Vec<String> {
    let mut seen = false;
    log.lines()
        .filter(|l| {
            if !driver(l) {
                return false;
            }
            if names(l, pid) {
                seen = true;
                return true;
            }
            seen && !names_any(l)
        })
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lines of run 4 (pid 674557) are this process's; another
    /// process's, and lines of other drivers, are not.
    #[test]
    fn kernel_lines_of_this_process_are_picked() {
        let log = "Nov 27 14:22:03.928164 host kernel: NVRM: Xid (PCI:0000:01:00): 13, pid=674557, name=nativ64-main, Graphics SM Warp Exception on (GPC 0, TPC 4, SM 1): MMU Fault\n\
                   Nov 27 14:22:03.979156 host kernel: NVRM: Xid (PCI:0000:01:00): 13, pid=674557, name=nativ64-main, Graphics Exception: channel 0x00000034, Class 0000ce97, Offset 00000000, Data 00000000\n\
                   Nov 27 14:27:09.794151 host kernel: NVRM: Xid (PCI:0000:01:00): 13, pid=715547, name=nativ64-main, Graphics Exception: channel 0x00000033\n\
                   Nov 27 14:28:00.000000 host kernel: amdgpu 0000:7c:00.0: amdgpu:  Process nativ64-run pid 674557 thread nativ64-main pid 674560\n\
                   Nov 27 14:28:00.000001 host kernel: usb 1-2: new device, pid=674557\n\
                   Nov 27 14:28:00.000002 host kernel: NVRM: Xid (PCI:0000:01:00): 13, pid=6745570, name=other\n";
        let picked = ours(log, 674557);
        assert_eq!(picked.len(), 3, "{picked:#?}");
        assert!(picked[0].contains("MMU Fault"));
        assert!(picked[2].contains("amdgpu"));
        assert!(ours(log, 1).is_empty());
    }

    /// Lines that name no process are kept from this process's first on:
    /// an NVIDIA line before it, and other processes' lines, are not.
    #[test]
    fn lines_without_a_process_around_the_stall_are_kept() {
        let log = "Nov 27 17:00:30.000000 host kernel: NVRM: GPU at PCI:0000:01:00: GPU-1234\n\
                   Nov 27 17:00:31.893154 host kernel: NVRM: Xid (PCI:0000:01:00): 13, pid=2066524, name=nativ64-main, Graphics SM Warp Exception on (GPC 8, TPC 4, SM 0): MMU Fault\n\
                   Nov 27 17:00:31.893200 host kernel: NVRM: Xid (PCI:0000:01:00): 13, pid=99, name=other, Graphics Exception\n\
                   Nov 27 17:00:31.893265 host kernel: NVRM: GPU at PCI:0000:01:00: GPU-1234, channel 0x35 reset\n\
                   Nov 27 17:00:32.557159 host kernel: NVRM: Xid (PCI:0000:01:00): 31, pid=2066524, name=nativ64-main, channel 0x00000035, MMU Fault\n";
        let picked = around(log, 2066524);
        assert_eq!(picked.len(), 3, "{picked:#?}");
        assert!(picked[0].contains("Xid (PCI:0000:01:00): 13, pid=2066524"));
        assert!(picked[1].contains("channel 0x35 reset"));
        assert!(picked[2].contains(": 31,"));
        let text = listed(&picked, 2);
        assert!(text.starts_with("3 lines:"), "{text}");
        assert!(text.contains("\n    Nov 27 17:00:31.893154"), "{text}");
        assert!(text.contains("... and 1 more"), "{text}");
        assert_eq!(listed(&[], 5), "none");
    }
}
