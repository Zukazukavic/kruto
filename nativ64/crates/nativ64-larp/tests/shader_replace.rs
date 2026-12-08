//! larp's replacement shaders as this build compiled them (`build.rs`, the folder
//! [`nativ64_larp::SHADER_REPLACE`]), read by larp-gpu's own `shader_replace::open()` on
//! Linux: every program is usable, and every `.views` and `.interface` file parses and is
//! taken. No device is made; `open()` reads files only.
//!
//! `open()` reports what it took in one `tracing` line ("shader replacements: folder read",
//! fields `usable`, `with_structure_views`, `with_interface`, `refused`); `counts()` tells
//! only what happened since (programs replaced, files refused, untranslated programs). The
//! test reads both.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::Layer;

/// The numbers of the folder's "folder read" line.
#[derive(Clone, Default)]
struct Read(Arc<Mutex<HashMap<String, u64>>>);

impl<S: tracing::Subscriber> Layer<S> for Read {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        struct Fields(HashMap<String, u64>, String);
        impl tracing::field::Visit for Fields {
            fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
                self.0.insert(field.name().to_owned(), value);
            }
            fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
                self.0.insert(field.name().to_owned(), value as u64);
            }
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.1 = format!("{value:?}");
                }
            }
        }
        let mut f = Fields(HashMap::new(), String::new());
        event.record(&mut f);
        if f.1.contains("shader replacements: folder read") {
            *self.0.lock().unwrap() = f.0;
        } else {
            // a refused file, say: shown with the failure
            eprintln!("{}: {}", event.metadata().level(), f.1);
        }
    }
}

/// The folder's files by extension.
fn files_by_kind(dir: &Path) -> HashMap<String, usize> {
    let mut n = HashMap::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        if e.path().is_dir() { continue; }
        let ext = e.path().extension().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default();
        *n.entry(ext).or_default() += 1;
    }
    n
}

#[test]
fn every_replacement_shader_is_read_on_linux() {
    let dir = Path::new(nativ64_larp::SHADER_REPLACE);
    let made = files_by_kind(dir);
    assert_eq!(made.get("dxil"), Some(&87), "{made:?}");
    assert_eq!(made.get("views"), Some(&64), "{made:?}");
    assert_eq!(made.get("interface"), Some(&7), "{made:?}");
    assert_eq!(made.len(), 3, "no other files (a .part left by a failed compile): {made:?}");

    assert_eq!(files_by_kind(&dir.join("heap-2097152")).get("dxil"), Some(&87));
    let cascades = "191ecaed66eea3b1.compute.dxil";
    for variant in ["nvidia-od", "nvidia-od/heap-2097152"] {
        assert!(dir.join(variant).join(cascades).is_file());
    }
    let probe = "1aa247ed3653b616.compute.dxil";
    assert_ne!(std::fs::read(dir.join(probe)).unwrap(), std::fs::read(dir.join("heap-2097152").join(probe)).unwrap());

    // SAFETY (of `set_var`): this test file has one test, so no other thread reads the
    // environment meanwhile.
    unsafe { std::env::set_var("LARP_SHADER_REPLACE", dir) };
    let read = Read::default();
    let subscriber = tracing_subscriber::registry().with(read.clone());
    let opened = tracing::subscriber::with_default(subscriber, larp_gpu::shader_replace::open);
    assert_eq!(opened, Ok(()));

    let fields = read.0.lock().unwrap().clone();
    eprintln!("shader_replace::open(): {fields:?}, counts() {:?}", larp_gpu::shader_replace::counts());
    assert_eq!(fields.get("usable"), Some(&87), "{fields:?}");
    assert_eq!(fields.get("with_structure_views"), Some(&64), "{fields:?}");
    assert_eq!(fields.get("with_interface"), Some(&7), "{fields:?}");
    assert_eq!(fields.get("refused"), Some(&0), "{fields:?}");
    // nothing replaced or refused since: no program has been used
    assert_eq!(larp_gpu::shader_replace::counts(), [0, 0, 0]);
}
