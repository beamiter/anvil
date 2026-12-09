//! Actual search component message handling with deterministic widget/sender
//! boundaries. This is not a native GTK rendering or regex-engine fixture.
#![allow(dead_code, unused_imports)]
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};
mod block_view {
    pub struct TermView;
}
mod gtk {
    pub mod accessible {
        pub enum Property<'a> {
            Description(&'a str),
        }
    }
}
#[derive(Default)]
struct Entry(RefCell<String>);
impl Entry {
    fn text(&self) -> String {
        self.0.borrow().clone()
    }
    fn grab_focus(&self) {}
    fn set_text(&self, s: &str) {
        *self.0.borrow_mut() = s.to_owned()
    }
}
#[derive(Default)]
struct Label {
    text: RefCell<String>,
    visible: Cell<bool>,
}
impl Label {
    fn set_visible(&self, v: bool) {
        self.visible.set(v)
    }
    fn set_label(&self, s: &str) {
        *self.text.borrow_mut() = s.to_owned()
    }
    fn set_tooltip_text(&self, _: Option<&str>) {}
    fn update_property(&self, _: &[gtk::accessible::Property<'_>]) {}
    fn add_css_class(&self, _: &str) {}
    fn remove_css_class(&self, _: &str) {}
}
#[derive(Default)]
struct Button(Cell<bool>);
impl Button {
    fn set_sensitive(&self, v: bool) {
        self.0.set(v)
    }
}
#[derive(Default)]
struct Root {
    search_mode: Cell<bool>,
    pending_reveal: Cell<Option<u64>>,
    search_has_focus: Cell<bool>,
}
impl Root {
    fn is_search_mode(&self) -> bool {
        self.search_mode.get()
    }
    fn set_search_mode(&self, v: bool) {
        self.search_mode.set(v)
    }
}
fn search_has_focus(root: &Root) -> bool {
    root.search_has_focus.get()
}
fn replay_after_reveal(
    root: &Root,
    _: ComponentSender<SearchModel>,
    generation: u64,
    _: Option<(u64, Weak<block_view::TermView>)>,
) {
    root.pending_reveal.set(Some(generation));
}
#[derive(Default)]
struct SearchModelWidgets {
    entry: Entry,
    regex_mode: Label,
    status_label: Label,
    previous_button: Button,
    next_button: Button,
}
struct ComponentSender<T> {
    outputs: Rc<RefCell<Vec<SearchOutput>>>,
    marker: std::marker::PhantomData<T>,
}
impl<T> Clone for ComponentSender<T> {
    fn clone(&self) -> Self {
        Self {
            outputs: self.outputs.clone(),
            marker: std::marker::PhantomData,
        }
    }
}
impl<T> ComponentSender<T> {
    fn output(&self, o: SearchOutput) -> Result<(), ()> {
        self.outputs.borrow_mut().push(o);
        Ok(())
    }
}
trait Component: Sized {
    type Widgets;
    type Root;
    type Input;
    fn update_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        msg: Self::Input,
        sender: ComponentSender<Self>,
        root: &Self::Root,
    );
}
// @search-lifecycle:types
impl Component for SearchModel {
    type Widgets = SearchModelWidgets;
    type Root = Root;
    type Input = SearchMsg;
    // @search-lifecycle:update
}
// @search-lifecycle:helpers
fn setup() -> (
    SearchModel,
    SearchModelWidgets,
    ComponentSender<SearchModel>,
    Root,
) {
    (
        SearchModel {
            case_sensitive: false,
            submitted: None,
            open_generation: 0,
            remap_steps: None,
            repaint_after_remap: false,
        },
        SearchModelWidgets::default(),
        ComponentSender {
            outputs: Rc::new(RefCell::new(Vec::new())),
            marker: std::marker::PhantomData,
        },
        Root {
            search_mode: Cell::new(true),
            pending_reveal: Cell::new(None),
            search_has_focus: Cell::new(false),
        },
    )
}
fn apply(
    model: &mut SearchModel,
    widgets: &mut SearchModelWidgets,
    sender: &ComponentSender<SearchModel>,
    root: &Root,
    msg: SearchMsg,
) {
    model.update_with_view(widgets, msg, sender.clone(), root)
}
#[test]
fn delayed_change_after_close_does_not_restart_hidden_search() {
    let (mut m, mut w, s, r) = setup();
    w.entry.set_text("needle");
    apply(&mut m, &mut w, &s, &r, SearchMsg::Close);
    assert!(matches!(
        s.outputs.borrow().last(),
        Some(SearchOutput::Closed { .. })
    ));
    s.outputs.borrow_mut().clear();
    apply(&mut m, &mut w, &s, &r, SearchMsg::Changed("needle".into()));
    assert!(
        s.outputs.borrow().is_empty(),
        "a delayed GTK search-changed restarted a closed search"
    );
    assert!(w.status_label.text.borrow().is_empty());
}
#[test]
fn closing_find_restores_the_terminal_only_when_find_owned_focus() {
    for close in [SearchMsg::Close, SearchMsg::Toggle] {
        for owns_focus in [false, true] {
            let (mut m, mut w, s, r) = setup();
            r.search_has_focus.set(owns_focus);
            let msg = if matches!(close, SearchMsg::Close) {
                SearchMsg::Close
            } else {
                SearchMsg::Toggle
            };
            apply(&mut m, &mut w, &s, &r, msg);
            assert!(!r.is_search_mode());
            assert!(matches!(
                s.outputs.borrow().as_slice(),
                [SearchOutput::Closed { restore_terminal_focus }]
                    if *restore_terminal_focus == owns_focus
            ));
        }
    }
}
#[test]
fn delayed_change_after_toggle_close_does_not_restart_hidden_search() {
    let (mut m, mut w, s, r) = setup();
    w.entry.set_text("needle");
    apply(&mut m, &mut w, &s, &r, SearchMsg::Toggle);
    s.outputs.borrow_mut().clear();
    apply(&mut m, &mut w, &s, &r, SearchMsg::Changed("needle".into()));
    assert!(s.outputs.borrow().is_empty());
}
#[test]
fn open_query_and_empty_query_dispatch_normally() {
    let (mut m, mut w, s, r) = setup();
    for text in ["needle", ""] {
        w.entry.set_text(text);
        apply(&mut m, &mut w, &s, &r, SearchMsg::Changed(text.into()));
        assert!(
            matches!(s.outputs.borrow().last(),Some(SearchOutput::Changed{query,..}) if query==text)
        );
    }
    assert!(w.status_label.text.borrow().is_empty());
}
#[test]
fn reopening_replays_retained_query() {
    let (mut m, mut w, s, r) = setup();
    w.entry.set_text("needle");
    apply(&mut m, &mut w, &s, &r, SearchMsg::Close);
    s.outputs.borrow_mut().clear();
    apply(&mut m, &mut w, &s, &r, SearchMsg::Toggle);
    assert!(s.outputs.borrow().is_empty());
    let generation = r.pending_reveal.take().expect("reopen schedules replay");
    apply(&mut m, &mut w, &s, &r, SearchMsg::ReplayAfterReveal(generation));
    assert!(
        matches!(s.outputs.borrow().as_slice(),[SearchOutput::Changed{query,case_sensitive:false}] if query=="needle")
    );
    assert_eq!(*w.status_label.text.borrow(), "Searching…");
}
#[test]
fn refocusing_an_open_bar_preserves_the_selected_hit() {
    let (mut m, mut w, s, r) = setup();
    w.entry.set_text("needle");
    apply(&mut m, &mut w, &s, &r, SearchMsg::Changed("needle".into()));
    apply(&mut m, &mut w, &s, &r, SearchMsg::Status(SearchStatus::results(2, 2)));
    s.outputs.borrow_mut().clear();

    apply(&mut m, &mut w, &s, &r, SearchMsg::FocusFromPane);
    assert_eq!(*w.status_label.text.borrow(), "2 of 2");
    assert!(r.pending_reveal.get().is_none());
    assert!(s.outputs.borrow().is_empty());
}
#[test]
fn retargeting_then_refocusing_an_open_bar_submits_once() {
    let (mut m, mut w, s, r) = setup();
    w.entry.set_text("needle");
    apply(&mut m, &mut w, &s, &r, SearchMsg::ActivePaneChanged);
    apply(&mut m, &mut w, &s, &r, SearchMsg::FocusFromPane);
    assert!(matches!(s.outputs.borrow().as_slice(),
        [SearchOutput::Changed { query, case_sensitive: false }] if query == "needle"));
    assert!(r.pending_reveal.get().is_none());
}
#[test]
fn revealing_the_workspace_reinstalls_the_query_even_with_find_already_open() {
    let (mut m, mut w, s, r) = setup();
    w.entry.set_text("needle");
    apply(&mut m, &mut w, &s, &r, SearchMsg::Changed("needle".into()));
    s.outputs.borrow_mut().clear();

    apply(&mut m, &mut w, &s, &r, SearchMsg::Open(None));
    let generation = r.pending_reveal.take().expect("workspace reveal schedules replay");
    apply(&mut m, &mut w, &s, &r, SearchMsg::ReplayAfterReveal(generation));
    assert!(matches!(s.outputs.borrow().as_slice(),
        [SearchOutput::Changed { query, case_sensitive: false }] if query == "needle"));
}
#[test]
fn workspace_remount_passes_the_latest_query_and_navigation_after_the_grid_is_ready() {
    let (mut m, mut w, s, r) = setup();
    let view = Rc::new(block_view::TermView);
    w.entry.set_text("old");
    apply(&mut m, &mut w, &s, &r, SearchMsg::Open(Some((42, Rc::downgrade(&view)))));
    let generation = r.pending_reveal.take().expect("workspace reveal schedules replay");
    w.entry.set_text("new");
    apply(&mut m, &mut w, &s, &r, SearchMsg::Changed("new".into()));
    apply(&mut m, &mut w, &s, &r, SearchMsg::CaseSensitive(true));
    apply(&mut m, &mut w, &s, &r, SearchMsg::Previous);
    assert!(s.outputs.borrow().is_empty());

    apply(&mut m, &mut w, &s, &r, SearchMsg::ReplayAfterReveal(generation));
    assert!(matches!(s.outputs.borrow().as_slice(),
        [SearchOutput::Changed { query, case_sensitive: true }, SearchOutput::Previous] if query == "new"));
}
#[test]
fn pending_workspace_remount_never_steers_a_replacement_pane() {
    let (mut m, mut w, s, r) = setup();
    let view = Rc::new(block_view::TermView);
    w.entry.set_text("needle");
    apply(&mut m, &mut w, &s, &r, SearchMsg::Open(Some((42, Rc::downgrade(&view)))));
    let generation = r.pending_reveal.take().expect("workspace reveal schedules replay");
    apply(&mut m, &mut w, &s, &r, SearchMsg::Next);
    apply(&mut m, &mut w, &s, &r, SearchMsg::ActivePaneChanged);
    assert!(matches!(s.outputs.borrow().as_slice(), [SearchOutput::Changed { .. }]));
    s.outputs.borrow_mut().clear();

    apply(&mut m, &mut w, &s, &r, SearchMsg::ReplayAfterReveal(generation));
    assert!(s.outputs.borrow().is_empty());
}
#[test]
fn late_workspace_grid_repaint_stops_after_the_user_navigates() {
    let (mut m, mut w, s, r) = setup();
    let view = Rc::new(block_view::TermView);
    let target = Rc::downgrade(&view);
    r.search_has_focus.set(true);
    w.entry.set_text("needle");
    apply(&mut m, &mut w, &s, &r, SearchMsg::Open(Some((42, target))));
    let generation = r.pending_reveal.take().expect("workspace reveal schedules replay");
    apply(&mut m, &mut w, &s, &r, SearchMsg::ReplayAfterReveal(generation));
    s.outputs.borrow_mut().clear();

    apply(&mut m, &mut w, &s, &r, SearchMsg::RepaintAfterReveal(generation, 42));
    assert!(matches!(s.outputs.borrow().as_slice(), [SearchOutput::RepaintAfterReveal(42)]));
    apply(&mut m, &mut w, &s, &r, SearchMsg::Previous);
    s.outputs.borrow_mut().clear();
    apply(&mut m, &mut w, &s, &r, SearchMsg::RepaintAfterReveal(generation, 42));
    assert!(s.outputs.borrow().is_empty());
}
#[test]
fn stale_reveal_and_already_submitted_queries_do_not_replay() {
    let (mut m, mut w, s, r) = setup();
    w.entry.set_text("needle");
    apply(&mut m, &mut w, &s, &r, SearchMsg::Close);
    apply(&mut m, &mut w, &s, &r, SearchMsg::Open(None));
    let old = r.pending_reveal.take().expect("first reopen schedules replay");
    apply(&mut m, &mut w, &s, &r, SearchMsg::Close);
    apply(&mut m, &mut w, &s, &r, SearchMsg::Open(None));
    let current = r.pending_reveal.take().expect("second reopen schedules replay");
    s.outputs.borrow_mut().clear();
    apply(&mut m, &mut w, &s, &r, SearchMsg::ReplayAfterReveal(old));
    assert!(s.outputs.borrow().is_empty());
    apply(&mut m, &mut w, &s, &r, SearchMsg::Next);
    assert!(matches!(s.outputs.borrow().as_slice(),
        [SearchOutput::Changed { query, .. }, SearchOutput::Next] if query == "needle"));
    s.outputs.borrow_mut().clear();
    apply(&mut m, &mut w, &s, &r, SearchMsg::ReplayAfterReveal(current));
    assert!(s.outputs.borrow().is_empty());
}
#[test]
fn closed_pane_transition_stays_idle() {
    let (mut m, mut w, s, r) = setup();
    w.entry.set_text("needle");
    apply(&mut m, &mut w, &s, &r, SearchMsg::Close);
    s.outputs.borrow_mut().clear();
    apply(&mut m, &mut w, &s, &r, SearchMsg::ActivePaneChanged);
    assert!(s.outputs.borrow().is_empty());
    assert!(w.status_label.text.borrow().is_empty());
}
#[test]
fn open_pane_transition_replays_current_query() {
    let (mut m, mut w, s, r) = setup();
    w.entry.set_text("needle");
    apply(&mut m, &mut w, &s, &r, SearchMsg::ActivePaneChanged);
    assert!(
        matches!(s.outputs.borrow().as_slice(),[SearchOutput::Changed{query,..}] if query=="needle")
    );
}

#[test]
fn queued_controls_after_either_close_path_leave_search_idle() {
    for close in [SearchMsg::Close, SearchMsg::Toggle] {
        let (mut m, mut w, s, r) = setup();
        w.entry.set_text("needle");
        apply(&mut m, &mut w, &s, &r, close);
        s.outputs.borrow_mut().clear();
        for message in [
            SearchMsg::CaseSensitive(true),
            SearchMsg::Next,
            SearchMsg::Previous,
            SearchMsg::Status(SearchStatus::results(1, 3)),
        ] {
            apply(&mut m, &mut w, &s, &r, message);
            assert!(s.outputs.borrow().is_empty(), "closed search emitted work");
            assert!(w.status_label.text.borrow().is_empty());
            assert!(!w.next_button.0.get());
            assert!(!w.previous_button.0.get());
        }
        // The queued option is retained, but only reopening may apply it.
        apply(&mut m, &mut w, &s, &r, SearchMsg::Toggle);
        let generation = r.pending_reveal.take().expect("reopen schedules replay");
        apply(&mut m, &mut w, &s, &r, SearchMsg::ReplayAfterReveal(generation));
        assert!(matches!(s.outputs.borrow().as_slice(),
            [SearchOutput::Changed { query, case_sensitive: true }] if query == "needle"));
        assert_eq!(*w.status_label.text.borrow(), "Searching…");
    }
}

#[test]
fn open_search_still_accepts_options_status_and_navigation() {
    let (mut m, mut w, s, r) = setup();
    w.entry.set_text("needle");
    apply(&mut m, &mut w, &s, &r, SearchMsg::CaseSensitive(true));
    assert!(matches!(s.outputs.borrow().as_slice(),
        [SearchOutput::Changed { query, case_sensitive: true }] if query == "needle"));
    s.outputs.borrow_mut().clear();
    apply(&mut m, &mut w, &s, &r, SearchMsg::CaseSensitive(true));
    assert!(s.outputs.borrow().is_empty());
    apply(
        &mut m,
        &mut w,
        &s,
        &r,
        SearchMsg::Status(SearchStatus::results(1, 3)),
    );
    assert_eq!(*w.status_label.text.borrow(), "1 of 3");
    assert!(w.next_button.0.get());
    assert!(w.previous_button.0.get());
    apply(&mut m, &mut w, &s, &r, SearchMsg::Next);
    apply(&mut m, &mut w, &s, &r, SearchMsg::Previous);
    assert!(matches!(
        s.outputs.borrow().as_slice(),
        [SearchOutput::Next, SearchOutput::Previous]
    ));
}

#[test]
fn navigation_flushes_visible_query_before_direction_and_late_change_is_ignored() {
    for next in [true, false] {
        let (mut m, mut w, s, r) = setup();
        w.entry.set_text("old");
        apply(&mut m, &mut w, &s, &r, SearchMsg::Changed("old".into()));
        s.outputs.borrow_mut().clear();
        w.entry.set_text("new");
        let direction = if next {
            SearchMsg::Next
        } else {
            SearchMsg::Previous
        };
        apply(&mut m, &mut w, &s, &r, direction);
        let outputs = s.outputs.borrow();
        assert_eq!(outputs.len(), 2);
        assert!(matches!(&outputs[0], SearchOutput::Changed { query, .. } if query == "new"));
        assert!(if next {
            matches!(outputs[1], SearchOutput::Next)
        } else {
            matches!(outputs[1], SearchOutput::Previous)
        });
        drop(outputs);
        s.outputs.borrow_mut().clear();
        apply(&mut m, &mut w, &s, &r, SearchMsg::Changed("new".into()));
        assert!(s.outputs.borrow().is_empty());
    }
}

#[test]
fn stale_callback_cannot_overwrite_new_visible_text() {
    let (mut m, mut w, s, r) = setup();
    w.entry.set_text("new");
    apply(&mut m, &mut w, &s, &r, SearchMsg::Changed("old".into()));
    assert!(s.outputs.borrow().is_empty());
    apply(&mut m, &mut w, &s, &r, SearchMsg::Changed("new".into()));
    assert!(
        matches!(s.outputs.borrow().as_slice(), [SearchOutput::Changed { query, .. }] if query == "new")
    );
}
