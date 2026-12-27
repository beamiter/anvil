//! Guard the public preview contract used by the GTK sidebar. Parser and
//! source-matching fixtures run in the pinned jterm_core crate.
#![cfg(target_os = "linux")]

use jterm_core::codex_preview::{open_system, Action, Queue, ZoomProfile};
use std::path::Path;

#[test]
fn the_sidebar_uses_the_pinned_action_bindings_and_queue() {
    let mut queue = Queue::default();
    for key in ['a', 'a', 'w', '1'] {
        assert!(queue.push(Action::key(key).unwrap()));
    }
    assert_eq!(queue.pop(), Some(Action::Add));
    assert_eq!(queue.pop_after_capture(true), Some(Action::Bundle));
    assert_eq!(queue.pop(), Some(Action::Portable(Some(0))));
    assert!(queue.is_empty());
    assert_eq!(Action::key('0'), Some(Action::Portable(None)));
    assert_eq!(Action::key('9'), Some(Action::Merge));
}

#[test]
fn html_open_requires_a_local_absolute_path() {
    assert!(open_system(Path::new("index.html"), ZoomProfile::Percent).is_err());
}
