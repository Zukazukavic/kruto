//! The direct host's diagnostics (`victory_gpu::vulkan::diag`) on a real queue: a draw left out at
//! capture before a valid draw that must still present, then a fatal refusal after which no
//! frame presents. Each checks the counters, in the process and in `VICTORY_VK_DIAG_FILE`. The
//! second stops the queue, so it runs last; the binary is its own process.
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeMap, ptr};
use victory_gpu::{
    device,
    vulkan::{
        diag::{self, Command},
        runtime::{self, Output},
    },
};
use victory_vulkan_client::workload::diag as client;

fn present(queue: u64, resource: usize, overlay: Option<usize>, tokens: [u64; 2]) -> Result<()> {
    unsafe { runtime::present_to(queue, resource, Output::Offscreen(None), overlay, tokens) }
}
fn presented() -> Result<(u64, Vec<u8>)> {
    let (count, _, bytes) = runtime::presented_frame()?;
    Ok((count, bytes))
}
/// The summary file as written now.
fn file(path: &std::path::Path) -> Result<BTreeMap<String, String>> {
    diag::report();
    let text = std::fs::read_to_string(path).context("VICTORY_VK_DIAG_FILE not written")?;
    Ok(text
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect())
}

fn main() -> Result<()> {
    // Written again at exit, after main: kept in the target directory.
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("direct_diag-{}.txt", std::process::id()));
    // Before any thread starts, and before the host reads either variable.
    unsafe {
        std::env::set_var("VICTORY_VK_DIAG_FILE", &path);
        std::env::set_var("VICTORY_VK_DIAG_EVERY", "1");
    }
    let mut dev = ptr::null();
    let hr = unsafe {
        victory_gpu::vulkan::create_device(
            ptr::null(),
            &device::CHECKED_VERSION,
            &device::IID,
            &mut dev,
        )
    };
    if hr != 0 {
        ensure!(
            victory_gpu::vulkan::unsupported_counts()
                .contains_key("device/no matching Vulkan device"),
            "failed to create console device: {hr:#x}"
        );
        println!("SKIP direct_diag: no matching device");
        println!("Diagnostics tests: 0 passed, 0 failed, 2 skipped");
        return Ok(());
    }
    let caps = runtime::capabilities()?;
    println!("device {}", caps.identity());
    if !caps.dynamic_rendering {
        println!("SKIP direct_diag: dynamic rendering unavailable");
        println!("Diagnostics tests: 0 passed, 0 failed, 2 skipped");
        return Ok(());
    }
    ensure!(
        victory_gpu::vulkan::install_present(present),
        "a present output was installed"
    );
    let start = file(&path)?;
    ensure!(
        start.get("device").is_some_and(|d| *d == caps.identity()),
        "file device {:?}",
        start.get("device")
    );
    let mut failed = 0;
    let mut case = |name: &str, f: &mut dyn FnMut() -> Result<()>| match f() {
        Ok(()) => println!("PASS direct_diag_{name}"),
        Err(e) => {
            eprintln!("FAIL direct_diag_{name}: {e:#}");
            failed += 1;
        }
    };
    case("omitted_then_drawn", &mut || {
        let before = diag::summary();
        unsafe { client::omitted_then_drawn(dev.cast(), &mut presented)? };
        let s = diag::summary();
        ensure!(s.healthy, "the queue stopped");
        ensure!(s.book.fatal.is_none(), "fatal {:?}", s.book.fatal);
        ensure!(
            s.presents == before.presents + 2,
            "presents {} -> {}",
            before.presents,
            s.presents
        );
        ensure!(
            s.draws_attempted - before.draws_attempted == 2
                && s.draws_retained - before.draws_retained == 1,
            "draws {}/{} -> {}/{}",
            before.draws_retained,
            before.draws_attempted,
            s.draws_retained,
            s.draws_attempted
        );
        ensure!(
            s.last_frame == [2, 1, 0, 0],
            "last frame {:?}",
            s.last_frame
        );
        ensure!(
            s.lossy_frames > before.lossy_frames,
            "the frame was not marked lossy"
        );
        let reason = "execute/unreadable title memory";
        let counted = s
            .book
            .first_counted
            .as_ref()
            .context("no counted refusal")?;
        ensure!(counted.reason == reason, "first counted {counted:?}");
        ensure!(
            counted.site.command == Some(Command::Draw)
                && counted.site.queue.is_some()
                && counted.site.frame == before.presents + 1
                && counted
                    .site
                    .pipeline
                    .as_deref()
                    .is_some_and(|p| p.starts_with("vertex:") && p.contains("+pixel:")),
            "site {}",
            counted.site
        );
        let kv = file(&path)?;
        let get = |k: &str| kv.get(k).map(String::as_str).unwrap_or("");
        ensure!(
            get("queue") == "healthy"
                && get("fatal") == "-"
                && get("first_counted.reason") == reason
                && get("first_counted.command") == "draw"
                && get("draws_attempted").parse::<u64>()? > get("draws_retained").parse::<u64>()?
                && get("last_frame_draws_attempted") == "2"
                && get("last_frame_draws_retained") == "1",
            "file {kv:?}"
        );
        Ok(())
    });
    case("fatal_then_no_frame", &mut || {
        let before = diag::summary();
        unsafe { client::fatal_then_no_frame(dev.cast(), &mut presented)? };
        let s = diag::summary();
        ensure!(!s.healthy, "the queue did not stop");
        ensure!(
            s.presents == before.presents + 1,
            "presents {} -> {}",
            before.presents,
            s.presents
        );
        ensure!(
            s.refused_presents > before.refused_presents,
            "the refused present was not counted"
        );
        ensure!(
            s.draws_attempted - before.draws_attempted == 2
                && s.draws_retained == before.draws_retained,
            "draws {}/{} -> {}/{}",
            before.draws_retained,
            before.draws_attempted,
            s.draws_retained,
            s.draws_attempted
        );
        let fatal = s.book.fatal.as_ref().context("no fatal reason")?;
        let reason = "execute/copy exceeds resource";
        ensure!(fatal.reason == reason && fatal.fatal, "fatal {fatal:?}");
        ensure!(
            fatal.site.command == Some(Command::Copy)
                && fatal.site.queue.is_some()
                && fatal.site.frame == before.presents + 1,
            "site {}",
            fatal.site
        );
        // The first counted refusal stays the earlier case's.
        ensure!(
            s.book.first_counted == before.book.first_counted,
            "first counted changed to {:?}",
            s.book.first_counted
        );
        ensure!(
            victory_gpu::vulkan::finish().is_err(),
            "a stopped queue finished"
        );
        let kv = file(&path)?;
        let get = |k: &str| kv.get(k).map(String::as_str).unwrap_or("");
        ensure!(
            get("queue") == "stopped"
                && get("fatal.reason") == reason
                && get("fatal.fatal") == "1"
                && get("fatal.command") == "copy"
                && get("fatal.queue") != "-",
            "file {kv:?}"
        );
        Ok(())
    });
    println!(
        "Diagnostics tests: {} passed, {failed} failed, 0 skipped",
        2 - failed
    );
    ensure!(failed == 0, "one or more diagnostics tests failed");
    Ok(())
}
