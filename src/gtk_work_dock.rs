//! One native work card. A floating visual layer covers the narrow terminal
//! without remounting it, while the wide layout reserves a separate column.
use super::{gtk, native_pane_id, work_wake::WakeSender, StyleManager};
use gtk::prelude::*;
use std::{cell::Cell, rc::Rc};

const DOCK_WIDTH: i32 = 352;
const MIN_TERMINAL_COLUMNS: i32 = 80;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    Closed,
    Side,
    Full,
}

#[derive(Clone)]
pub(super) struct Grid {
    pane: gtk::glib::WeakRef<gtk::Widget>,
    width: i32,
    columns: u16,
}

impl Grid {
    pub fn observe(pane: &gtk::Widget, columns: u16) -> Option<Self> {
        let width = pane.width();
        (pane.is_mapped() && width > 0 && columns > 0).then(|| Self {
            pane: pane.downgrade(),
            width,
            columns,
        })
    }

    pub fn same_measurement(&self, other: &Self) -> bool {
        self.width == other.width
            && self.columns == other.columns
            && self.pane.upgrade() == other.pane.upgrade()
    }

    fn fits(&self, reserve: i32) -> bool {
        self.pane.upgrade().is_some_and(|pane| {
            pane.is_mapped()
                && fits_grid(pane.width(), self.width, i32::from(self.columns), reserve)
        })
    }
}

/// Charge the active pane for the entire new dock at admission. This remains
/// conservative even when another terminal also shares the window's width.
fn fits_grid(pane_width: i32, observed_width: i32, columns: i32, reserve: i32) -> bool {
    if columns <= 0 || observed_width <= 0 {
        return false;
    }
    let estimated = i64::from(pane_width.saturating_sub(reserve)) * i64::from(columns);
    estimated >= i64::from(observed_width) * i64::from(MIN_TERMINAL_COLUMNS)
}

fn contained_panel_bounds(
    bounds: gtk::graphene::Rect,
    viewport: (i32, i32),
) -> Option<gtk::graphene::Rect> {
    let values = [bounds.x(), bounds.y(), bounds.width(), bounds.height()];
    (viewport.0 > 0
        && viewport.1 > 0
        && values.iter().all(|value| value.is_finite())
        && bounds.width() > 0.
        && bounds.height() > 0.
        && bounds.x() >= 0.
        && bounds.y() >= 0.
        && bounds.x() + bounds.width() <= viewport.0 as f32
        && bounds.y() + bounds.height() <= viewport.1 as f32)
        .then_some(bounds)
}

// Only the work card opts into the workspace colors. System high
// contrast takes precedence in both side and full-window layouts.
fn set_card_palette(panel: &gtk::Box, high_contrast: bool) {
    if high_contrast {
        panel.remove_css_class("eva-rail");
    } else {
        panel.add_css_class("eva-rail");
    }
}

fn follow_contrast(panel: &gtk::Box) {
    let style = StyleManager::for_display(&panel.display());
    set_card_palette(panel, style.is_high_contrast());
    let weak = panel.downgrade();
    let handler = Cell::new(Some(style.connect_high_contrast_notify(move |style| {
        if let Some(panel) = weak.upgrade() {
            set_card_palette(&panel, style.is_high_contrast());
        }
    })));
    panel.connect_destroy(move |_| {
        if let Some(handler) = handler.take() {
            style.disconnect(handler);
        }
    });
}

pub(super) struct WorkDock {
    overlay: gtk::Overlay,
    row: gtk::Box,
    side: gtk::Box,
    panel: gtk::Box,
    menu: gtk::glib::WeakRef<gtk::ToggleButton>,
    window: gtk::glib::WeakRef<gtk::Window>,
    last_terminal_focus: gtk::glib::WeakRef<gtk::Widget>,
    input: gtk::glib::WeakRef<gtk::Widget>,
    mode: Cell<Layout>,
    panel_layout: Cell<Layout>,
    active: Cell<bool>,
    performing: Cell<bool>,
    wake: WakeSender,
}

impl WorkDock {
    pub fn install(
        window: &gtk::Window,
        overlay: &gtk::Overlay,
        menu: &gtk::ToggleButton,
        controls: &gtk::Box,
        wake: WakeSender,
    ) -> Rc<Self> {
        let workspace = overlay
            .child()
            .unwrap_or_else(|| gtk::Box::default().upcast());
        overlay.set_child(None::<&gtk::Widget>);
        workspace.set_hexpand(true);
        workspace.set_vexpand(true);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        row.append(&workspace);
        let side = gtk::Box::new(gtk::Orientation::Vertical, 0);
        // The expanding composer must not take spare width from the terminal.
        side.set_hexpand(false);
        side.set_width_request(DOCK_WIDTH);
        side.set_visible(false);
        row.append(&side);
        overlay.set_child(Some(&row));

        let panel = gtk::Box::new(gtk::Orientation::Vertical, 0);
        panel.add_css_class("eva-work-surface");
        follow_contrast(&panel);
        panel.set_halign(gtk::Align::Fill);
        panel.set_valign(gtk::Align::Fill);
        panel.set_vexpand(true);
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        header.add_css_class("eva-work-header");
        let title = gtk::Label::new(Some("Eva"));
        title.set_hexpand(true);
        title.set_xalign(0.);
        header.append(&title);
        let close = gtk::Button::with_label("Close Eva");
        header.append(&close);
        panel.append(&header);
        let scroll = gtk::ScrolledWindow::new();
        // Wrap controls where possible and let unusually wide children scroll
        // within the dock so they cannot increase its horizontal requisition.
        scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
        scroll.set_propagate_natural_width(false);
        scroll.set_vexpand(true);
        scroll.set_child(Some(controls));
        panel.append(&scroll);

        let dock = Rc::new(Self {
            overlay: overlay.clone(),
            row,
            side,
            panel,
            menu: menu.downgrade(),
            window: window.downgrade(),
            last_terminal_focus: gtk::glib::WeakRef::new(),
            input: gtk::glib::WeakRef::new(),
            mode: Cell::new(Layout::Closed),
            panel_layout: Cell::new(Layout::Closed),
            active: Cell::new(false),
            performing: Cell::new(false),
            wake,
        });
        {
            let dock = Rc::downgrade(&dock);
            menu.connect_toggled(move |button| {
                if let Some(dock) = dock.upgrade() {
                    dock.active.set(button.is_active());
                    dock.wake.notify();
                }
            });
        }
        {
            let dock = Rc::downgrade(&dock);
            close.connect_clicked(move |_| {
                if let Some(dock) = dock.upgrade() {
                    dock.close();
                }
            });
        }
        {
            let dock = Rc::downgrade(&dock);
            window.connect_focus_widget_notify(move |window| {
                if let Some(dock) = dock.upgrade() {
                    let focus = gtk::prelude::GtkWindowExt::focus(window);
                    if let Some(focus) = focus.filter(|focus| native_pane_id(focus).is_some()) {
                        dock.last_terminal_focus.set(Some(&focus));
                    }
                }
            });
        }
        let keys = gtk::EventControllerKey::new();
        // Descendant drop-downs and input methods get the key first.
        {
            let dock = Rc::downgrade(&dock);
            keys.connect_key_pressed(move |_, key, _, _| {
                if key == gtk::gdk::Key::Escape {
                    if let Some(dock) = dock.upgrade() {
                        dock.close();
                        return gtk::glib::Propagation::Stop;
                    }
                }
                gtk::glib::Propagation::Proceed
            });
        }
        dock.panel.add_controller(keys);
        dock
    }

    pub fn set_input(&self, input: &impl IsA<gtk::Widget>) {
        self.input.set(Some(input.as_ref()));
    }

    pub fn is_open(&self) -> bool {
        self.mode.get() != Layout::Closed
    }

    /// Only a mapped side card with a measured allocation can leave room for
    /// the existing body. Popovers and selected card text keep it suppressed.
    pub fn body_exclusion(&self) -> Option<gtk::graphene::Rect> {
        if self.mode.get() != Layout::Side || !self.panel.is_mapped() || !self.overlay.is_mapped() {
            return None;
        }
        let bounds = contained_panel_bounds(
            self.panel.compute_bounds(&self.overlay)?,
            (self.overlay.width(), self.overlay.height()),
        )?;
        let mut pending = vec![self.panel.clone().upcast::<gtk::Widget>()];
        let mut visited = 0;
        while let Some(widget) = pending.pop() {
            visited += 1;
            if visited > 2048 {
                return None;
            }
            if !widget.is_mapped() {
                continue;
            }
            if [
                "eva-remote-surface",
                "block-selection-active",
                "block-alt-screen",
                "command-review-standalone",
                "command-review-body",
            ]
            .iter()
            .any(|class| widget.has_css_class(class))
                || widget.is::<gtk::Popover>()
                || widget
                    .downcast_ref::<gtk::Label>()
                    .is_some_and(|label| label.selection_bounds().is_some())
                || widget
                    .downcast_ref::<gtk::Entry>()
                    .is_some_and(|entry| entry.selection_bounds().is_some())
                || widget
                    .downcast_ref::<gtk::TextView>()
                    .is_some_and(|view| view.buffer().has_selection())
            {
                return None;
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                child = current.next_sibling();
                pending.push(current);
            }
        }
        Some(bounds)
    }

    pub fn uncover_for_terminal_navigation(&self) {
        if self.mode.get() == Layout::Full {
            self.close();
        }
    }

    pub fn close(&self) {
        if let Some(menu) = self.menu.upgrade() {
            menu.set_active(false);
        }
        self.active.set(false);
        self.refresh(None);
    }

    /// A resize can reparent this panel above an already playing stage.
    /// Keep its logical layout and draft but don't draw it or refocus the
    /// editor until the stage has gone away.
    pub(super) fn set_performing(&self, performing: bool) {
        self.performing.set(performing);
        self.panel.set_visible(self.is_open() && !performing);
    }

    pub fn refresh(&self, grid: Option<&Grid>) {
        let previous = self.mode.get();
        let reserve = if previous == Layout::Side {
            (DOCK_WIDTH - self.side.width()).max(0)
        } else {
            DOCK_WIDTH
        };
        let next = if !self.active.get() {
            Layout::Closed
        } else if grid.is_some_and(|grid| grid.fits(reserve)) {
            Layout::Side
        } else {
            Layout::Full
        };
        if previous == next {
            return;
        }
        self.mode.set(next);
        let retained_focus = self
            .window
            .upgrade()
            .and_then(|window| gtk::prelude::GtkWindowExt::focus(&window))
            .filter(|focus| focus.is_ancestor(&self.panel));
        // A close hides the subtree while keeping its GTK parent. The next
        // open at the same width can reuse the native widgets and layout.
        let mounted = self.panel_layout.get();
        if next != Layout::Closed && next != mounted {
            match mounted {
                Layout::Side => self.side.remove(&self.panel),
                Layout::Full => self.overlay.remove_overlay(&self.panel),
                Layout::Closed => (),
            }
            match next {
                Layout::Side => self.side.append(&self.panel),
                Layout::Full => {
                    self.overlay.add_overlay(&self.panel);
                    self.overlay.set_measure_overlay(&self.panel, false);
                    self.overlay.set_clip_overlay(&self.panel, true);
                }
                Layout::Closed => unreachable!("only open cards change parents"),
            }
            self.panel_layout.set(next);
        }
        self.panel
            .set_visible(next != Layout::Closed && !self.performing.get());
        self.side.set_visible(next == Layout::Side);
        self.row.set_sensitive(next != Layout::Full);
        if self.performing.get() {
            return;
        }
        let focus = if next == Layout::Closed {
            self.last_terminal_focus.upgrade()
        } else {
            retained_focus.or_else(|| self.input.upgrade())
        };
        if let Some(focus) = focus {
            focus.grab_focus();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn side_card_reserves_a_real_column_budget() {
        assert!(fits_grid(1160, 1160, 116, DOCK_WIDTH));
        assert!(!fits_grid(1140, 1140, 114, DOCK_WIDTH));
        assert!(!fits_grid(1340, 1340, 100, DOCK_WIDTH));
        assert!(fits_grid(800, 1160, 116, 0));
        assert!(!fits_grid(799, 1160, 116, 0));
        assert!(!fits_grid(1400, 1400, 0, DOCK_WIDTH));
    }

    #[test]
    fn body_requires_a_nonzero_panel_allocation_inside_the_viewport() {
        let side = gtk::graphene::Rect::new(1048., 0., 352., 1000.);
        assert_eq!(
            contained_panel_bounds(side.clone(), (1400, 1000)),
            Some(side.clone())
        );
        for rect in [
            gtk::graphene::Rect::new(1048., 0., 0., 1000.),
            gtk::graphene::Rect::new(1048., 0., 352., 0.),
            gtk::graphene::Rect::new(-1., 0., 352., 1000.),
            gtk::graphene::Rect::new(1049., 0., 352., 1000.),
            gtk::graphene::Rect::new(1048., 1., 352., 1000.),
            gtk::graphene::Rect::new(f32::NAN, 0., 352., 1000.),
        ] {
            assert!(contained_panel_bounds(rect, (1400, 1000)).is_none());
        }
        assert!(contained_panel_bounds(side, (0, 1000)).is_none());
    }

    #[test]
    #[ignore = "requires a native GTK display"]
    fn contrast_changes_leave_the_card_and_editor_in_place() {
        gtk::init().expect("GTK display");
        let panel = gtk::Box::new(gtk::Orientation::Vertical, 0);
        panel.add_css_class("eva-work-surface");
        let editor = gtk::TextView::new();
        editor.buffer().set_text("unfinished");
        panel.append(&editor);
        for high_contrast in [false, true, false] {
            set_card_palette(&panel, high_contrast);
            assert_eq!(panel.has_css_class("eva-rail"), !high_contrast);
            assert!(panel.has_css_class("eva-work-surface"));
            assert!(editor.is_ancestor(&panel));
            assert_eq!(editor.buffer().char_count(), 10);
        }
    }

    #[test]
    #[ignore = "requires a native GTK display"]
    fn side_card_keeps_its_width_with_expanding_wide_controls() {
        gtk::init().expect("GTK display");
        let window = gtk::Window::new();
        let overlay = gtk::Overlay::new();
        window.set_child(Some(&overlay));
        let menu = gtk::ToggleButton::new();
        let controls = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let wide = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        wide.set_hexpand(true);
        wide.set_width_request(747);
        controls.append(&wide);

        let dock = WorkDock::install(&window, &overlay, &menu, &controls, WakeSender::default());
        dock.side.append(&dock.panel);
        dock.side.set_visible(true);
        let horizontal = gtk::Orientation::Horizontal;
        let (minimum, natural, _, _) = dock.side.measure(horizontal, -1);

        assert_eq!((minimum, natural), (DOCK_WIDTH, DOCK_WIDTH));
        assert!(!dock.side.compute_expand(horizontal));
    }

    #[test]
    #[ignore = "requires a native GTK display"]
    fn a_remounted_card_cannot_cover_a_performance_or_refocus_its_editor() {
        gtk::init().expect("GTK display");
        let window = gtk::Window::new();
        let overlay = gtk::Overlay::new();
        window.set_child(Some(&overlay));
        let menu = gtk::ToggleButton::new();
        let controls = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let editor = gtk::TextView::new();
        editor.buffer().set_text("my draft");
        controls.append(&editor);
        let dock = WorkDock::install(&window, &overlay, &menu, &controls, WakeSender::default());
        dock.set_input(&editor);
        window.present();
        menu.set_active(true);
        dock.side.append(&dock.panel);
        dock.side.set_visible(true);
        dock.mode.set(Layout::Side);
        dock.panel_layout.set(Layout::Side);
        let close = gtk::Button::with_label("Close");
        overlay.add_overlay(&close);
        close.grab_focus();
        dock.set_performing(true);
        dock.refresh(None);
        assert!(dock.is_open());
        assert!(dock.panel_layout.get() == Layout::Full);
        assert!(!dock.panel.is_visible());
        assert_eq!(
            gtk::prelude::GtkWindowExt::focus(&window),
            Some(close.upcast())
        );
        dock.set_performing(false);
        assert!(dock.panel.is_visible());
        assert_eq!(editor.buffer().char_count(), 8);
        dock.set_performing(true);
        dock.close();
        dock.set_performing(false);
        assert!(!dock.panel.is_visible());
        window.close();
    }

    #[test]
    #[ignore = "requires a native GTK display"]
    fn closed_card_keeps_native_parent_and_reopens_in_place() {
        gtk::init().expect("GTK display");
        let window = gtk::Window::new();
        let overlay = gtk::Overlay::new();
        window.set_child(Some(&overlay));
        let menu = gtk::ToggleButton::new();
        let controls = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let dock = WorkDock::install(&window, &overlay, &menu, &controls, WakeSender::default());

        // is_visible also checks the ancestors of the panel.
        window.present();
        menu.set_active(true);
        dock.refresh(None);
        assert!(dock.is_open());
        assert!(dock.panel.is_visible());
        let parent = dock.panel.parent().expect("open work card parent");
        dock.close();
        assert!(!dock.is_open());
        assert!(!dock.panel.is_visible());
        assert_eq!(dock.panel.parent().as_ref(), Some(&parent));

        menu.set_active(true);
        dock.refresh(None);
        assert!(dock.is_open());
        assert!(dock.panel.is_visible());
        assert_eq!(dock.panel.parent(), Some(parent));
        window.close();
    }
}
