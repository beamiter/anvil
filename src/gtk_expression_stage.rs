//! Window-local, explicitly launched ASCII performances.
use super::{atlas, gtk, State};
use companion_host::expressions::{Expression, Performance, COLS, ROWS};
use gtk::prelude::*;
use std::{cell::RefCell, rc::Rc, time::Instant};

#[derive(Clone)]
pub(super) struct Stage {
    active: Rc<RefCell<Option<Active>>>,
    overlay: gtk::glib::WeakRef<gtk::Overlay>,
    window: gtk::glib::WeakRef<gtk::Window>,
    body: gtk::glib::WeakRef<gtk::Widget>,
}

struct Active {
    panel: gtk::Overlay,
    close: gtk::Button,
    focus: Option<gtk::Widget>,
    started: Instant,
}

impl Stage {
    pub(super) fn attach(
        controls: &gtk::Box,
        window: &gtk::Window,
        overlay: &gtk::Overlay,
        body: &impl IsA<gtk::Widget>,
        state: &Rc<RefCell<State>>,
    ) -> Self {
        let stage = Self {
            active: Default::default(),
            overlay: overlay.downgrade(),
            window: window.downgrade(),
            body: body.as_ref().downgrade(),
        };
        let buttons = gtk::Grid::builder()
            .column_spacing(4)
            .row_spacing(4)
            .build();
        for (index, expression) in Expression::ALL.into_iter().enumerate() {
            let button = gtk::Button::with_label(expression.label());
            button.set_tooltip_text(Some("Play a fullscreen ASCII expression · Escape to close"));
            let stage = stage.clone();
            let state = Rc::downgrade(state);
            button.connect_clicked(move |_| {
                let Some(state) = state.upgrade() else { return };
                let state = state.borrow();
                let motion = if gtk::Settings::default()
                    .is_some_and(|settings| !settings.is_gtk_enable_animations())
                {
                    atlas::Motion::Static
                } else if (state.client.gate.quiet() || state.client.gate.night())
                    && state.motion == atlas::Motion::Full
                {
                    atlas::Motion::Calm
                } else {
                    state.motion
                };
                let performance =
                    Performance::new(expression, state.skin, motion, state.high_contrast);
                drop(state);
                stage.play(performance);
            });
            buttons.attach(&button, (index % 2) as i32, (index / 2) as i32, 1, 1);
        }
        controls.append(&buttons);
        let inactive = stage.clone();
        window.connect_is_active_notify(move |window| {
            if !window.is_active() {
                inactive.close(false);
            }
        });
        let hidden = stage.clone();
        window.connect_unmap(move |_| hidden.close(false));
        stage
    }

    pub(super) fn is_active(&self) -> bool {
        self.active.borrow().is_some()
    }

    pub(super) fn allows_activation(&self, key: gtk::gdk::Key) -> bool {
        matches!(
            key,
            gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter | gtk::gdk::Key::space
        ) && self
            .active
            .borrow()
            .as_ref()
            .is_some_and(|active| active.close.has_focus())
    }

    pub(super) fn close(&self, restore_focus: bool) {
        let Some(active) = self.active.borrow_mut().take() else {
            return;
        };
        if let Some(overlay) = self.overlay.upgrade() {
            overlay.remove_overlay(&active.panel);
        }
        if let Some(body) = self.body.upgrade() {
            body.set_opacity(1.);
        }
        if restore_focus
            && self
                .window
                .upgrade()
                .is_some_and(|window| window.is_active())
        {
            if let Some(focus) = active.focus.filter(|widget| widget.is_mapped()) {
                focus.grab_focus();
            }
        }
    }

    fn play(&self, performance: Performance) {
        self.close(false);
        let (Some(window), Some(overlay)) = (self.window.upgrade(), self.overlay.upgrade()) else {
            return;
        };
        let started = Instant::now();
        let interval = performance
            .frame_interval()
            .unwrap_or(performance.duration());
        let duration = performance.duration();
        let performance = Rc::new(performance);
        let panel = gtk::Overlay::new();
        panel.set_hexpand(true);
        panel.set_vexpand(true);
        panel.set_halign(gtk::Align::Fill);
        panel.set_valign(gtk::Align::Fill);
        panel.set_focusable(true);
        let canvas = gtk::DrawingArea::new();
        canvas.set_hexpand(true);
        canvas.set_vexpand(true);
        panel.set_child(Some(&canvas));
        let background = performance
            .sample(std::time::Duration::ZERO)
            .map(|frame| frame.background)
            .unwrap_or([0, 0, 0]);
        canvas.set_draw_func(move |_, context, width, height| {
            let [r, g, b] = background;
            context.set_source_rgb(
                f64::from(r) / 255.,
                f64::from(g) / 255.,
                f64::from(b) / 255.,
            );
            let _ = context.paint();
            let Some(frame) = performance.sample(started.elapsed()) else {
                return;
            };
            let font_size = (f64::from(width) / (COLS as f64 * 0.61))
                .min(f64::from(height) / (ROWS as f64 * 1.2));
            context.select_font_face(
                "monospace",
                gtk::cairo::FontSlant::Normal,
                gtk::cairo::FontWeight::Normal,
            );
            context.set_font_size(font_size);
            let [r, g, b] = frame.foreground;
            context.set_source_rgb(
                f64::from(r) / 255.,
                f64::from(g) / 255.,
                f64::from(b) / 255.,
            );
            let x = (f64::from(width) - COLS as f64 * font_size * 0.61) / 2.;
            let y = (f64::from(height) - ROWS as f64 * font_size * 1.2) / 2.;
            for (row, line) in frame.art.lines().enumerate() {
                context.move_to(x, y + (row as f64 * 1.2 + 1.) * font_size);
                let _ = context.show_text(line);
            }
        });
        let close = gtk::Button::with_label("Close · Esc");
        close.set_halign(gtk::Align::End);
        close.set_valign(gtk::Align::Start);
        close.set_margin_top(12);
        close.set_margin_end(12);
        let closing = self.clone();
        close.connect_clicked(move |_| closing.close(true));
        panel.add_overlay(&close);
        let focus = gtk::prelude::GtkWindowExt::focus(&window);
        overlay.add_overlay(&panel);
        overlay.set_measure_overlay(&panel, false);
        overlay.set_clip_overlay(&panel, true);
        if let Some(body) = self.body.upgrade() {
            body.set_opacity(0.);
        }
        *self.active.borrow_mut() = Some(Active {
            panel: panel.clone(),
            close: close.clone(),
            focus,
            started,
        });
        close.grab_focus();
        let stage = self.clone();
        let canvas = canvas.downgrade();
        gtk::glib::timeout_add_local(interval, move || {
            if !stage
                .active
                .borrow()
                .as_ref()
                .is_some_and(|active| active.started == started)
            {
                return gtk::glib::ControlFlow::Break;
            }
            if started.elapsed() >= duration {
                stage.close(true);
                return gtk::glib::ControlFlow::Break;
            }
            if let Some(canvas) = canvas.upgrade() {
                canvas.queue_draw();
            }
            gtk::glib::ControlFlow::Continue
        });
    }
}
