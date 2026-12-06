//! Window-system integration: host `WindowBackend`s that give the Vulkan backend a surface.
//!
//! A host component that watches keys of its own in the title's window (a renderer's overlay
//! keys) can set a key observer ([`set_key_observer`]); the backends tell it every key event of
//! their keyboard, in raw evdev codes, and the keyboard's focus. Without one nothing changes.

use std::sync::OnceLock;

pub mod wayland;

/// What a backend's keyboard does, as the key observer is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyEvent {
    /// The key with the evdev code `code` went down or up (a held key's repeats are not told).
    Key { code: u32, down: bool },
    /// The title's window got (`true`) or lost the keyboard. On a loss every key is up, with no
    /// `Key` event of its own; on a gain the keys already held follow as `Key` downs.
    Focus(bool),
}

static KEY_OBSERVER: OnceLock<fn(KeyEvent)> = OnceLock::new();

/// Sets the process's key observer; false (and the first one stays) if one is set already. It
/// is called on the backend's event thread, so it must return quickly.
pub fn set_key_observer(observer: fn(KeyEvent)) -> bool {
    KEY_OBSERVER.set(observer).is_ok()
}

/// Tells the key observer, if there is one.
pub(crate) fn key_event(event: KeyEvent) {
    if let Some(f) = KEY_OBSERVER.get() {
        f(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static TOLD: Mutex<Vec<KeyEvent>> = Mutex::new(Vec::new());

    #[test]
    fn the_key_observer_is_told_and_set_once() {
        fn record(e: KeyEvent) {
            TOLD.lock().unwrap().push(e);
        }
        fn other(_: KeyEvent) {}
        assert!(set_key_observer(record));
        assert!(!set_key_observer(other), "the first one stays");
        key_event(KeyEvent::Focus(true));
        key_event(KeyEvent::Key { code: 59, down: true });
        key_event(KeyEvent::Focus(false));
        assert_eq!(
            *TOLD.lock().unwrap(),
            [
                KeyEvent::Focus(true),
                KeyEvent::Key { code: 59, down: true },
                KeyEvent::Focus(false)
            ]
        );
    }
}
