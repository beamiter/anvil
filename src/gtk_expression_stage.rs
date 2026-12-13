//! Window-local, explicitly launched ASCII performances.
use super::{atlas, gtk, State};
use companion_host::expressions::{Expression, Playback};
use gtk::prelude::*;
use std::{cell::RefCell, rc::Rc, time::Instant};

#[derive(Clone)]
pub(super) struct Stage {
    active: Rc<RefCell<Option<Active>>>,
    overlay: gtk::glib::WeakRef<gtk::Overlay>,
    window: gtk::glib::WeakRef<gtk::Window>,
    body: gtk::glib::WeakRef<gtk::Widget>,
    wake: Rc<dyn Fn(bool)>,
}

struct Active {
    panel: gtk::Overlay,
    close: gtk::Button,
    focus: Option<gtk::Widget>,
    started: Instant,
    timer: Option<gtk::glib::SourceId>,
    canvas: gtk::glib::WeakRef<gtk::DrawingArea>,
    playback: Rc<Playback>,
}

impl Stage {
    pub(super) fn attach(
        controls: &gtk::Box,
        window: &gtk::Window,
        overlay: &gtk::Overlay,
        body: &impl IsA<gtk::Widget>,
        dock: &Rc<super::work_dock::WorkDock>,
        state: &Rc<RefCell<State>>,
    ) -> Self {
        let stage = Self {
            active: Default::default(),
            overlay: overlay.downgrade(),
            window: window.downgrade(),
            body: body.as_ref().downgrade(),
            wake: {
                let state = Rc::downgrade(state);
                let dock = Rc::downgrade(dock);
                Rc::new(move |covered| {
                    if let Some(dock) = dock.upgrade() {
                        dock.set_performing(covered);
                    }
                    if let Some(state) = state.upgrade() {
                        if let Ok(mut state) = state.try_borrow_mut() {
                            if covered {
                                super::hide_current_resident(&mut state);
                            } else {
                                state.next = Some(Instant::now());
                            }
                            state.wake.notify();
                        }
                    }
                })
            },
        };
        let buttons = gtk::Grid::builder()
            .column_homogeneous(true)
            .column_spacing(6)
            .row_spacing(5)
            .hexpand(true)
            .build();
        buttons.add_css_class("eva-performances");
        for (index, expression) in Expression::ALL.into_iter().enumerate() {
            let button = gtk::Button::with_label(expression.label());
            button.set_hexpand(true);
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
                    Playback::new(expression, state.skin, motion, state.high_contrast);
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
        if let Some(settings) = gtk::Settings::default() {
            let changing = stage.clone();
            let handler = RefCell::new(Some(settings.connect_gtk_enable_animations_notify(
                move |settings| {
                    if !settings.is_gtk_enable_animations() {
                        changing.restrict_motion(atlas::Motion::Static);
                    }
                },
            )));
            window.connect_destroy(move |_| {
                if let Some(handler) = handler.borrow_mut().take() {
                    settings.disconnect(handler);
                }
            });
        }
        stage
    }

    pub(super) fn restrict_motion(&self, limit: atlas::Motion) {
        let (canvas, playback, started) = {
            let mut active = self.active.borrow_mut();
            let Some(active) = active.as_mut() else {
                return;
            };
            if !active.playback.restrict_motion(limit) {
                return;
            }
            if let Some(timer) = active.timer.take() {
                timer.remove();
            }
            (
                active.canvas.upgrade(),
                active.playback.clone(),
                active.started,
            )
        };
        if let Some(canvas) = canvas {
            canvas.queue_draw();
            self.schedule(&canvas, playback, started);
        } else {
            self.close(false);
        }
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
        (self.wake)(false);
        if let Some(timer) = active.timer {
            timer.remove();
        }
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

    fn play(&self, performance: Playback) {
        self.close(false);
        let (Some(window), Some(overlay)) = (self.window.upgrade(), self.overlay.upgrade()) else {
            return;
        };
        let started = Instant::now();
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
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.set_hexpand(true);
        content.set_vexpand(true);
        content.set_halign(gtk::Align::Fill);
        content.set_valign(gtk::Align::Fill);
        let background = performance.background();
        let backdrop = gtk::DrawingArea::new();
        backdrop.set_hexpand(true);
        backdrop.set_vexpand(true);
        backdrop.set_draw_func(move |_, context, _, _| {
            let [r, g, b] = background;
            context.set_source_rgb(
                f64::from(r) / 255.,
                f64::from(g) / 255.,
                f64::from(b) / 255.,
            );
            let _ = context.paint();
        });
        panel.set_child(Some(&backdrop));
        panel.add_overlay(&content);
        panel.set_clip_overlay(&content, true);
        let drawing = performance.clone();
        canvas.set_draw_func(move |_, context, width, height| {
            let [r, g, b] = background;
            context.set_source_rgb(
                f64::from(r) / 255.,
                f64::from(g) / 255.,
                f64::from(b) / 255.,
            );
            let _ = context.paint();
            let available_width = (width - 24).max(0) as f64;
            let available_height = (height - 24).max(0) as f64;
            if available_width <= 0. || available_height <= 0. {
                return;
            }
            let Some(frame) = drawing.frame_for(
                started.elapsed(),
                available_width as f32,
                available_height as f32,
            ) else {
                return;
            };
            context.select_font_face(
                "monospace",
                gtk::cairo::FontSlant::Normal,
                gtk::cairo::FontWeight::Normal,
            );
            if let Ok(mut options) = context.font_options() {
                options.set_hint_metrics(gtk::cairo::HintMetrics::Off);
                context.set_font_options(&options);
            }
            let mut font_size = 100.;
            let mut cell_width = 0.;
            let mut line_height = 0.;
            let mut ascent = 0.;
            for _ in 0..3 {
                context.set_font_size(font_size);
                let Ok(metrics) = context.font_extents() else {
                    return;
                };
                let Ok(cell) = context.text_extents("M") else {
                    return;
                };
                cell_width = cell.x_advance();
                line_height = metrics.height().max(metrics.ascent() + metrics.descent()) * 1.12;
                ascent = metrics.ascent();
                if cell_width <= 0. || line_height <= 0. {
                    return;
                }
                let scale = (available_width / (frame.cols() as f64 * cell_width))
                    .min(available_height / (frame.height() as f64 * line_height));
                if scale >= 1. {
                    break;
                }
                font_size *= scale;
            }
            let x = (f64::from(width) - frame.cols() as f64 * cell_width) / 2.;
            let y = (f64::from(height) - frame.height() as f64 * line_height) / 2.;
            for (row, runs) in frame.rows().enumerate() {
                let mut col = 0;
                for (text, [r, g, b]) in runs {
                    if !text.bytes().all(|byte| byte == b' ') {
                        context.set_source_rgb(
                            f64::from(r) / 255.,
                            f64::from(g) / 255.,
                            f64::from(b) / 255.,
                        );
                        context.move_to(
                            x + col as f64 * cell_width,
                            y + ascent + row as f64 * line_height,
                        );
                        let _ = context.show_text(text);
                    }
                    col += text.len();
                }
            }
        });
        let close = gtk::Button::with_label("Close · Esc");
        close.add_css_class("eva-expression-close");
        close.set_halign(gtk::Align::End);
        close.set_valign(gtk::Align::Start);
        close.set_margin_top(12);
        close.set_margin_end(12);
        let closing = self.clone();
        close.connect_clicked(move |_| closing.close(true));
        close.set_margin_bottom(12);
        content.append(&close);
        content.append(&canvas);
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
            timer: None,
            canvas: canvas.downgrade(),
            playback: performance.clone(),
        });
        close.grab_focus();
        (self.wake)(true);
        self.schedule(&canvas, performance, started);
    }

    fn schedule(&self, canvas: &gtk::DrawingArea, performance: Rc<Playback>, started: Instant) {
        let Some(delay) = performance.next_wake(started.elapsed()) else {
            self.close(true);
            return;
        };
        let stage = self.clone();
        let canvas = canvas.downgrade();
        let timer = gtk::glib::timeout_add_local_once(
            delay.max(std::time::Duration::from_millis(1)),
            move || {
                {
                    let mut active = stage.active.borrow_mut();
                    let Some(active) = active.as_mut().filter(|active| active.started == started)
                    else {
                        return;
                    };
                    active.timer = None;
                }
                if let Some(canvas) = canvas.upgrade() {
                    canvas.queue_draw();
                    stage.schedule(&canvas, performance, started);
                } else {
                    stage.close(false);
                }
            },
        );
        if let Some(active) = self.active.borrow_mut().as_mut() {
            active.timer = Some(timer);
        }
    }
}
