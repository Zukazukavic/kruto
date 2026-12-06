//! Compiler-risk survey: every console compute stage in a folder
//! (`*-compute.dxbc`, the containers a capture saved) through the host
//! path, each in a child process of its own, so that a driver that crashes
//! in pipeline creation takes one child, not the survey.
//!
//! ```text
//! victory-stage-survey <folder> [--out <file.tsv>] [--logs <folder>] [--dispatch] [--timeout <seconds>]
//! ```
//!
//! Each child makes the host device as the layer does, translates the
//! stage (`victory-shader`) and makes its root signature and compute
//! pipeline (`victory_gpu::stage_probe`); with `--dispatch` it also runs
//! one group with zeroed bindings. The parent records per stage: translated
//! or refused (why), pipeline made / failed (HRESULT) / the child killed
//! by a signal or timed out, and the times; then prints the totals and the
//! stages whose child crashed. The table goes to `--out` (tab-separated),
//! each child's standard error to `--logs/<stage>.log`.

// Unix: a child killed by a signal is told apart by its exit status.
#[cfg(all(host_d3d12, unix))]
fn main() {
    survey::main();
}

#[cfg(not(all(host_d3d12, unix)))]
fn main() {
    eprintln!("victory-stage-survey: built without the host Direct3D 12 path on Linux");
    std::process::exit(2);
}

#[cfg(all(host_d3d12, unix))]
mod survey {
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const TAG: &str = "SURVEY\t";

    pub fn main() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.first().map(String::as_str) == Some("--child") {
            child(Path::new(&args[1]), args.iter().any(|a| a == "--dispatch"));
            return;
        }
        let mut folder = None;
        let mut out = None;
        let mut logs = None;
        let mut dispatch = false;
        let mut timeout = 120u64;
        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--out" => {
                    out = args.get(i + 1).map(PathBuf::from);
                    i += 1;
                }
                "--logs" => {
                    logs = args.get(i + 1).map(PathBuf::from);
                    i += 1;
                }
                "--dispatch" => dispatch = true,
                "--timeout" => {
                    timeout = args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(timeout);
                    i += 1;
                }
                other => folder = Some(PathBuf::from(other)),
            }
            i += 1;
        }
        let Some(folder) = folder else {
            eprintln!("usage: victory-stage-survey <folder> [--out <file.tsv>] [--logs <folder>] [--dispatch] [--timeout <seconds>]");
            std::process::exit(2);
        };
        parent(&folder, out.as_deref(), logs.as_deref(), dispatch, Duration::from_secs(timeout));
    }

    /// The layer's log lines (warnings and up; `VICTORY_SURVEY_LOG=info`
    /// for more) on standard error, which the parent keeps per stage.
    struct Log(tracing::Level);

    impl tracing::Subscriber for Log {
        fn enabled(&self, m: &tracing::Metadata<'_>) -> bool {
            *m.level() <= self.0
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, e: &tracing::Event<'_>) {
            struct Text(String);
            impl tracing::field::Visit for Text {
                fn record_debug(&mut self, f: &tracing::field::Field, v: &dyn std::fmt::Debug) {
                    if f.name() == "message" {
                        self.0.insert_str(0, &format!("{v:?}"));
                    } else {
                        self.0 += &format!(" {}={v:?}", f.name());
                    }
                }
            }
            let mut t = Text(String::new());
            e.record(&mut t);
            eprintln!("{} {}: {}", e.metadata().level(), e.metadata().target(), t.0);
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    /// The child: one stage, one line on stdout.
    fn child(path: &Path, dispatch: bool) {
        let level = std::env::var("VICTORY_SURVEY_LOG").ok().and_then(|l| l.parse().ok()).unwrap_or(tracing::Level::WARN);
        let _ = tracing::subscriber::set_global_default(Log(level));
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) => {
                println!("{TAG}read-error\t{e}");
                return;
            }
        };
        if let Err(e) = victory_gpu::stage_probe::device() {
            println!("{TAG}no-device\t{e}");
            return;
        }
        // Said before the pipeline is asked for: a crash in the driver then
        // still leaves what the translation made.
        let r = victory_gpu::stage_probe::compute(&bytes, dispatch);
        let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
        let (translated, hash, info) = match &r.translated {
            Ok(t) => (
                "translated".to_owned(),
                t.hash.clone(),
                format!(
                    "user data {} dwords; root cbv/srv/uav {:?}; threads {:?}; {} DXIL bytes; translated in {:.1} ms",
                    t.user_data_dwords, t.root_views, t.threads, t.dxil_bytes, t.millis
                ),
            ),
            Err(e) => ("refused".to_owned(), blake3::hash(&bytes).to_hex()[..16].to_owned(), clean(e)),
        };
        let (pipeline, detail) = match &r.pipeline {
            None => ("-".to_owned(), String::new()),
            Some(Ok(ms)) => ("created".to_owned(), format!("{ms:.1} ms")),
            Some(Err(e)) => ("failed".to_owned(), clean(e)),
        };
        let dispatched = match &r.dispatched {
            None => "-".to_owned(),
            Some(Ok(())) => "ran".to_owned(),
            Some(Err(e)) => format!("failed: {}", clean(e)),
        };
        println!("{TAG}{translated}\t{hash}\t{info}\t{pipeline}\t{detail}\t{dispatched}");
        let _ = std::io::stdout().flush();
    }

    /// The stage files, in capture order (`<n>-compute.dxbc`).
    fn stages(folder: &Path) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(folder)
            .map(|d| d.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        v.retain(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with("-compute.dxbc")));
        let number = |p: &PathBuf| {
            p.file_name().and_then(|n| n.to_str()).and_then(|n| n.split('-').next()?.parse::<u64>().ok()).unwrap_or(u64::MAX)
        };
        v.sort_by_key(|p| (number(p), p.clone()));
        v
    }

    struct Row {
        stage: String,
        translated: String,
        hash: String,
        info: String,
        pipeline: String,
        detail: String,
        dispatched: String,
        exit: String,
        seconds: f64,
    }

    fn parent(folder: &Path, out: Option<&Path>, logs: Option<&Path>, dispatch: bool, timeout: Duration) {
        use std::os::unix::process::ExitStatusExt;
        let exe = std::env::current_exe().expect("this program's path");
        let list = stages(folder);
        eprintln!("{} compute stages in {}", list.len(), folder.display());
        let mut rows = Vec::new();
        for (n, path) in list.iter().enumerate() {
            let mut cmd = Command::new(&exe);
            cmd.arg("--child").arg(path);
            if dispatch {
                cmd.arg("--dispatch");
            }
            let started = Instant::now();
            let stderr = match logs {
                Some(dir) => {
                    let _ = std::fs::create_dir_all(dir);
                    let name = format!("{}.log", path.file_name().unwrap_or_default().to_string_lossy());
                    std::fs::File::create(dir.join(name)).map(Stdio::from).unwrap_or_else(|_| Stdio::null())
                }
                None => Stdio::null(),
            };
            let mut child = cmd.stdout(Stdio::piped()).stderr(stderr).spawn().expect("a child process");
            let status = loop {
                match child.try_wait() {
                    Ok(Some(s)) => break Some(s),
                    Ok(None) if started.elapsed() > timeout => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break None;
                    }
                    Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                    Err(_) => break None,
                }
            };
            let seconds = started.elapsed().as_secs_f64();
            let mut text = String::new();
            if let Some(mut so) = child.stdout.take() {
                let _ = std::io::Read::read_to_string(&mut so, &mut text);
            }
            let exit = match status {
                None => "timeout".to_owned(),
                Some(s) => match (s.code(), s.signal()) {
                    (Some(c), _) => format!("exit {c}"),
                    (None, Some(sig)) => format!("signal {sig} ({}){}", signal_name(sig), if s.core_dumped() { ", core" } else { "" }),
                    _ => "?".to_owned(),
                },
            };
            let line = text.lines().find_map(|l| l.strip_prefix(TAG)).unwrap_or("");
            let f: Vec<&str> = line.split('\t').collect();
            let get = |i: usize| f.get(i).copied().unwrap_or("").to_owned();
            let crashed = !exit.starts_with("exit 0");
            let row = Row {
                stage: path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                translated: if f.len() > 1 { get(0) } else { "?".into() },
                hash: get(1),
                info: get(2),
                pipeline: if f.len() > 3 { get(3) } else if crashed { "child died".into() } else { "?".into() },
                detail: get(4),
                dispatched: get(5),
                exit,
                seconds,
            };
            eprintln!(
                "[{}/{}] {} {} {} {} {} ({:.2} s)",
                n + 1,
                list.len(),
                row.stage,
                row.translated,
                row.pipeline,
                row.dispatched,
                row.exit,
                row.seconds
            );
            rows.push(row);
        }
        if let Some(out) = out {
            let mut s = String::from("stage\thash\ttranslation\ttranslation detail\tpipeline\tpipeline detail\tdispatch\tchild\tseconds\n");
            for r in &rows {
                s += &format!(
                    "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{:.3}\n",
                    r.stage, r.hash, r.translated, r.info, r.pipeline, r.detail, r.dispatched, r.exit, r.seconds
                );
            }
            std::fs::write(out, s).expect("the table");
            eprintln!("table: {}", out.display());
        }
        let count = |f: &dyn Fn(&Row) -> bool| rows.iter().filter(|r| f(r)).count();
        println!("stages: {}", rows.len());
        println!("translated: {}", count(&|r| r.translated == "translated"));
        println!("refused by the translator: {}", count(&|r| r.translated == "refused"));
        println!("pipeline created: {}", count(&|r| r.pipeline == "created"));
        println!("pipeline failed (HRESULT): {}", count(&|r| r.pipeline == "failed"));
        println!("child crashed (signal): {}", count(&|r| r.exit.starts_with("signal")));
        println!("child timed out: {}", count(&|r| r.exit == "timeout"));
        println!("child exited non-zero: {}", count(&|r| r.exit.starts_with("exit") && r.exit != "exit 0"));
        if dispatch {
            println!("dispatch ran: {}", count(&|r| r.dispatched == "ran"));
            println!("dispatch failed: {}", count(&|r| r.dispatched.starts_with("failed")));
        }
        let total: f64 = rows.iter().map(|r| r.seconds).sum();
        println!("total child time: {total:.1} s");
        let crashed: Vec<&Row> = rows.iter().filter(|r| !r.exit.starts_with("exit 0")).collect();
        if crashed.is_empty() {
            println!("no child crashed");
        } else {
            println!("children that did not exit cleanly:");
            for r in crashed {
                println!("  {} (hash {}): {} [{} / {}]", r.stage, r.hash, r.exit, r.translated, r.pipeline);
            }
        }
        let mut reasons: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
        for r in rows.iter().filter(|r| r.translated == "refused") {
            let key: String = r.info.chars().take(100).collect();
            *reasons.entry(key).or_default() += 1;
        }
        if !reasons.is_empty() {
            println!("translator refusals by reason:");
            for (k, v) in reasons {
                println!("  {v:4}  {k}");
            }
        }
        let mut failures: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
        for r in rows.iter().filter(|r| r.pipeline == "failed") {
            *failures.entry(r.detail.chars().take(100).collect()).or_default() += 1;
        }
        if !failures.is_empty() {
            println!("pipeline failures by reason:");
            for (k, v) in failures {
                println!("  {v:4}  {k}");
            }
        }
    }

    fn signal_name(sig: i32) -> &'static str {
        match sig {
            4 => "SIGILL",
            6 => "SIGABRT",
            7 => "SIGBUS",
            8 => "SIGFPE",
            9 => "SIGKILL",
            11 => "SIGSEGV",
            _ => "other",
        }
    }
}
