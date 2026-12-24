//! One-shot empty-state guidance for the Block document.
//!
//! The card is an overlay, not a child of the scrolling block document or the
//! notice dock.  It therefore never becomes a `FinishedBlock`, competes for an
//! inline-notice parent, or contributes to the live terminal's allocation.

use gtk::glib;
use gtk::prelude::*;
use relm4::gtk;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::keybindings::{Action, KeybindingMap};
use crate::welcome_scene::{self, Shape, WelcomeTheme};

const TITLE: &str = "Run a command to get started";
const BODY: &str = "Select a finished command to reuse it. Right-click for actions.";
pub(crate) const BLOCK_ONBOARDING_ACCESSIBLE_LABEL: &str =
    "Run a command to get started. Select a finished command to reuse it. Right-click for actions.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WelcomeChange {
    ShowOnStartup(bool),
    Theme(WelcomeTheme),
    WorkspaceWallpaper(bool),
}

struct Welcome {
    layer: gtk::Box,
    panel: gtk::Box,
    symbol: gtk::Label,
    shortcuts: gtk::Box,
    wallpaper: Rc<WallpaperLayer>,
    startup_toggle: gtk::CheckButton,
    keep_toggle: gtk::CheckButton,
    theme_buttons: [gtk::ToggleButton; WelcomeTheme::ALL.len()],
    collapsed: Cell<bool>,
    reflecting: Cell<bool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Wallpaper {
    theme: WelcomeTheme,
    width: i32,
    height: i32,
    scale: i32,
}

struct Background {
    wallpaper: Wallpaper,
    image: gtk::cairo::ImageSurface,
}

impl Wallpaper {
    fn background(self) -> Option<Background> {
        let width = self.width.checked_mul(self.scale)?;
        let height = self.height.checked_mul(self.scale)?;
        // Keep at most one 32 MiB raster per startup pane, even on HiDPI displays.
        if width <= 0 || height <= 0 || width.checked_mul(height)? > 8 * 1024 * 1024 {
            return None;
        }
        let image =
            gtk::cairo::ImageSurface::create(gtk::cairo::Format::Rgb24, width, height).ok()?;
        image.set_device_scale(self.scale.into(), self.scale.into());
        let cr = gtk::cairo::Context::new(&image).ok()?;
        cr.set_line_cap(gtk::cairo::LineCap::Round);
        welcome_scene::draw_background(
            self.theme,
            self.width as f32,
            self.height as f32,
            |shape| paint_shape(&cr, shape),
        );
        cr.status().ok()?;
        Some(Background {
            wallpaper: self,
            image,
        })
    }

    fn paint(
        self,
        cr: &gtk::cairo::Context,
        phase: f64,
        cache: &mut Option<Background>,
        workspace: bool,
    ) {
        let Self {
            theme,
            width,
            height,
            ..
        } = self;
        if cache.as_ref().is_some_and(|entry| entry.wallpaper != self) {
            *cache = None;
        }
        if theme == WelcomeTheme::Aura {
            paint_aura(cr, width as f32, height as f32, phase as f32);
            return;
        }
        if cache.is_none() {
            *cache = self.background();
        }

        cr.set_line_cap(gtk::cairo::LineCap::Round);
        let paint = |shape| paint_shape(cr, shape);
        if let Some(background) = cache.as_ref() {
            let _ = cr.set_source_surface(&background.image, 0.0, 0.0);
            let _ = cr.paint();
            if workspace {
                welcome_scene::draw_workspace_foreground(
                    theme,
                    width as f32,
                    height as f32,
                    phase as f32,
                    paint,
                );
            } else {
                welcome_scene::draw_foreground(
                    theme,
                    width as f32,
                    height as f32,
                    phase as f32,
                    paint,
                );
            }
        } else if workspace {
            welcome_scene::draw_workspace(theme, width as f32, height as f32, phase as f32, paint);
        } else {
            // Oversized panes and allocation failures can still render directly.
            welcome_scene::draw(theme, width as f32, height as f32, phase as f32, paint);
        }
    }
}

fn paint_shape(cr: &gtk::cairo::Context, shape: Shape) {
    let source = |rgba: [u8; 4]| {
        let [r, g, b, a] = rgba.map(|c| f64::from(c) / 255.0);
        cr.set_source_rgba(r, g, b, a);
    };
    match shape {
        Shape::Circle([x, y], radius, color) => {
            source(color);
            cr.arc(
                x.into(),
                y.into(),
                radius.into(),
                0.0,
                std::f64::consts::TAU,
            );
        }
        Shape::Glow(center, radius, color) => {
            let [x, y] = center.map(f64::from);
            let [r, g, b, a] = color.map(|c| f64::from(c) / 255.0);
            let grad = gtk::cairo::RadialGradient::new(x, y, 0.0, x, y, radius.into());
            grad.add_color_stop_rgba(0.0, r, g, b, a);
            grad.add_color_stop_rgba(1.0, r, g, b, 0.0);
            let _ = cr.set_source(&grad);
            cr.arc(x, y, radius.into(), 0.0, std::f64::consts::TAU);
        }
        Shape::Triangle([a, b, c], color) => {
            source(color);
            cr.move_to(a[0].into(), a[1].into());
            cr.line_to(b[0].into(), b[1].into());
            cr.line_to(c[0].into(), c[1].into());
            cr.close_path();
        }
        Shape::Line([a, b], width, color) => {
            source(color);
            cr.set_line_width(width.into());
            cr.move_to(a[0].into(), a[1].into());
            cr.line_to(b[0].into(), b[1].into());
            let _ = cr.stroke();
            return;
        }
    }
    let _ = cr.fill();
}

/// Composite the soft light at low resolution. Keep the orbits, glints and
/// pinpoints at the display's full scale, including on HiDPI displays.
fn paint_aura(cr: &gtk::cairo::Context, width: f32, height: f32, phase: f32) {
    use gtk::cairo::{Context, Extend, Filter, Format, ImageSurface, LineCap, RadialGradient};

    if width < 1.0 || height < 1.0 {
        return;
    }
    // At most 256 KiB of transparent pixels. The terminal's color shows through.
    let scale = (256.0 / width.max(height)).min(1.0);
    let mut light = ImageSurface::create(
        Format::ARgb32,
        (width * scale).ceil() as i32,
        (height * scale).ceil() as i32,
    )
    .and_then(|image| {
        image.set_device_scale(scale.into(), scale.into());
        Context::new(&image)
    })
    .ok();
    let composite = |layer: Context| {
        let _ = cr.set_source_surface(layer.target(), 0., 0.);
        cr.source().set_extend(Extend::Pad);
        cr.source().set_filter(Filter::Bilinear);
        let _ = cr.paint();
    };

    cr.set_line_cap(LineCap::Round);
    welcome_scene::draw_aura(width, height, phase, |shape| {
        if let (Some(layer), Shape::Glow(center, radius, color)) = (&light, &shape) {
            if *radius > 60.0 {
                let [x, y] = center.map(f64::from);
                let [r, g, b, alpha] = color.map(|c| f64::from(c) / 255.);
                let gradient = RadialGradient::new(x, y, 0., x, y, f64::from(*radius));
                for i in 0..=8 {
                    let d = f64::from(i) / 8.;
                    let falloff = 1. - d * d * (3. - 2. * d);
                    gradient.add_color_stop_rgba(d, r, g, b, alpha * falloff);
                }
                let _ = layer.set_source(&gradient);
                let _ = layer.paint();
                return;
            }
        }
        if let Some(layer) = light.take() {
            composite(layer);
        }
        paint_shape(cr, shape);
    });
    if let Some(layer) = light {
        composite(layer);
    }
}

/// The launcher and a working pane share a renderer and frame-clock policy.
/// Inactive tabs and the layer hidden behind the launcher hold no raster or tick.
pub(crate) struct WallpaperLayer {
    area: gtk::DrawingArea,
    workspace: bool,
    enabled: Cell<bool>,
    theme: Cell<WelcomeTheme>,
    background: RefCell<Option<Background>>,
    phase: Rc<Cell<f64>>,
    tick: RefCell<Option<gtk::TickCallbackId>>,
}

impl WallpaperLayer {
    fn new(theme: WelcomeTheme, workspace: bool) -> Rc<Self> {
        let area = gtk::DrawingArea::new();
        area.set_can_target(false);
        area.set_focusable(false);
        area.set_accessible_role(gtk::AccessibleRole::Presentation);
        let layer = Rc::new(Self {
            area: area.clone(),
            workspace,
            enabled: Cell::new(false),
            theme: Cell::new(theme),
            background: RefCell::default(),
            phase: Rc::new(Cell::new(0.85)),
            tick: RefCell::default(),
        });
        let weak = Rc::downgrade(&layer);
        area.set_draw_func(move |area, cr, width, height| {
            let Some(layer) = weak.upgrade() else { return };
            if !layer.enabled.get() {
                return;
            }
            Wallpaper {
                theme: layer.theme.get(),
                width,
                height,
                // Working backgrounds are subdued. One raster pixel per logical
                // pixel is plenty, even at 2x. Text is rendered independently.
                scale: if workspace { 1 } else { area.scale_factor() },
            }
            .paint(
                cr,
                layer.phase.get(),
                &mut layer.background.borrow_mut(),
                workspace,
            );
        });
        let weak = Rc::downgrade(&layer);
        area.connect_map(move |_| {
            if let Some(layer) = weak.upgrade() {
                layer.sync_animation();
            }
        });
        let weak = Rc::downgrade(&layer);
        area.connect_unmap(move |_| {
            if let Some(layer) = weak.upgrade() {
                layer.stop();
            }
        });
        let settings = area.settings();
        let weak = Rc::downgrade(&layer);
        let handler = Cell::new(Some(settings.connect_gtk_enable_animations_notify(
            move |_| {
                if let Some(layer) = weak.upgrade() {
                    layer.sync_animation();
                }
            },
        )));
        area.connect_destroy(move |_| {
            if let Some(handler) = handler.take() {
                settings.disconnect(handler);
            }
        });
        layer
    }

    /// Insert a non-measuring sibling *before* the real scrolling child. Its
    /// viewport, input controllers, PTY geometry and selection all stay intact.
    pub(crate) fn install(overlay: &gtk::Overlay, theme: WelcomeTheme, enabled: bool) -> Rc<Self> {
        let layer = Self::new(theme, true);
        overlay.add_overlay(&layer.area);
        layer.area.insert_before(overlay, overlay.child().as_ref());
        overlay.set_measure_overlay(&layer.area, false);
        overlay.set_clip_overlay(&layer.area, true);
        layer.configure(theme, enabled);
        layer
    }

    /// Shared shell views expose the terminal screen. Use its existing image
    /// overlay so detach, reattach and split operations preserve the same root.
    pub(crate) fn for_screen(
        screen: &gtk::TextView,
        theme: WelcomeTheme,
        enabled: bool,
    ) -> Option<Rc<Self>> {
        let overlay = screen
            .ancestor(gtk::Overlay::static_type())
            .and_downcast::<gtk::Overlay>()?;
        Some(Self::install(&overlay, theme, enabled))
    }

    pub(crate) fn configure(&self, theme: WelcomeTheme, enabled: bool) {
        self.configure_for(theme, enabled, false);
    }

    fn configure_for(&self, theme: WelcomeTheme, enabled: bool, covered: bool) {
        self.enabled.set(enabled);
        if let Some(parent) = self.area.parent() {
            if enabled {
                parent.add_css_class("workspace-wallpaper");
            } else {
                parent.remove_css_class("workspace-wallpaper");
            }
        }
        if self.theme.replace(theme) != theme {
            self.area.queue_draw();
        }
        self.area.set_opacity(if theme == WelcomeTheme::Aura {
            0.40
        } else {
            0.23
        });
        self.area.set_visible(enabled && !covered);
    }

    fn stop(&self) {
        if let Some(tick) = self.tick.take() {
            tick.remove();
        }
        self.background.take();
    }

    fn sync_animation(&self) {
        if !self.enabled.get() || !self.area.is_mapped() {
            self.stop();
            return;
        }
        if !self.area.settings().is_gtk_enable_animations() {
            self.stop();
            self.phase.set(0.85);
            self.area.queue_draw();
            return;
        }
        if self.tick.borrow().is_some() {
            return;
        }
        let phase = self.phase.clone();
        let initial_phase = phase.get();
        let start_us = Cell::new(None);
        let interval = if self.workspace { 0.062 } else { 0.032 };
        let tick = self.area.add_tick_callback(move |area, clock| {
            let now = clock.frame_time();
            let origin = start_us.get().unwrap_or_else(|| {
                start_us.set(Some(now));
                now
            });
            let next = initial_phase + (now - origin).max(0) as f64 / 1_000_000.0;
            if next - phase.get() >= interval {
                phase.set(next);
                area.queue_draw();
            }
            glib::ControlFlow::Continue
        });
        self.tick.replace(Some(tick));
    }
}

impl Welcome {
    fn sync_shortcuts(&self, map: &KeybindingMap) {
        while let Some(child) = self.shortcuts.first_child() {
            self.shortcuts.remove(&child);
        }
        for (action, title) in [
            (Action::NewTab, "New shell"),
            (Action::ToggleCommandPalette, "Command palette"),
            (Action::SplitHorizontal, "Split pane"),
        ] {
            let keys = map.menu_binding_display(&action);
            let Some(first) = keys.split(" / ").next().filter(|s| !s.is_empty()) else {
                continue;
            };
            let pair = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let key = gtk::Label::new(Some(first));
            key.add_css_class("entry-key");
            pair.append(&key);
            pair.append(&gtk::Label::new(Some(title)));
            self.shortcuts.append(&pair);
        }
    }

    fn layout_fits(&self) -> bool {
        let (width, height) = (self.wallpaper.area.width(), self.wallpaper.area.height());
        // Keep the controls available before falling back to the plain text hint.
        // The compact card also leaves some foreground below the shell actions.
        self.symbol.set_visible(height >= 350);
        if width < 680 || height < 560 {
            self.panel.add_css_class("entry-compact");
        } else {
            self.panel.remove_css_class("entry-compact");
        }
        self.shortcuts
            .set_visible(width >= 680 && height >= 420 && self.shortcuts.first_child().is_some());
        !self.collapsed.get()
            && width >= 500
            && height >= 280
            && self.panel.measure(gtk::Orientation::Horizontal, -1).1 + 32 <= width
            && self.panel.measure(gtk::Orientation::Vertical, -1).1 + 16 <= height
    }
}

/// A pane-local, one-way lifecycle for the empty-state card.
///
/// A Block pane waits until its history result is known before revealing the
/// card, which prevents restored panes from flashing an empty state.  Once a
/// command starts or a completed block is observed, `Dismissed` is absorbing: clearing, filtering,
/// or evicting every card must not make this pane replay onboarding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BlockOnboardingPhase {
    Disabled,
    AwaitingHistory,
    Visible,
    Dismissed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockOnboardingEvent {
    HistoryResolved { restored_finished_block: bool },
    CommandStarted,
    FinishedBlockObserved,
    HumanInputObserved,
}

fn transition(phase: BlockOnboardingPhase, event: BlockOnboardingEvent) -> BlockOnboardingPhase {
    use BlockOnboardingEvent::{
        CommandStarted, FinishedBlockObserved, HistoryResolved, HumanInputObserved,
    };
    use BlockOnboardingPhase::{AwaitingHistory, Disabled, Dismissed, Visible};

    match (phase, event) {
        (Disabled, _) => Disabled,
        (Dismissed, _) => Dismissed,
        (
            _,
            CommandStarted
            | FinishedBlockObserved
            | HumanInputObserved
            | HistoryResolved {
                restored_finished_block: true,
            },
        ) => Dismissed,
        (
            AwaitingHistory,
            HistoryResolved {
                restored_finished_block: false,
            },
        ) => Visible,
        (
            Visible,
            HistoryResolved {
                restored_finished_block: false,
            },
        ) => Visible,
    }
}

/// Only notices mounted into this pane may suppress its empty-state hint.
/// Widgets and their mount parents are weak so observation never keeps a
/// notice, document, or pane alive. Signal handlers are retired with the owner.
struct ObservedInlineNotice {
    widget: gtk::glib::WeakRef<gtk::Widget>,
    parent: gtk::glib::WeakRef<gtk::Widget>,
    visible_notify: Option<glib::SignalHandlerId>,
    parent_notify: Option<glib::SignalHandlerId>,
}

impl Drop for ObservedInlineNotice {
    fn drop(&mut self) {
        if let Some(widget) = self.widget.upgrade() {
            if let Some(handler) = self.visible_notify.take() {
                widget.disconnect(handler);
            }
            if let Some(handler) = self.parent_notify.take() {
                widget.disconnect(handler);
            }
        }
    }
}

fn should_show_onboarding(
    phase: BlockOnboardingPhase,
    surface_suspended: bool,
    visible_inline_notice: bool,
) -> bool {
    phase == BlockOnboardingPhase::Visible && !surface_suspended && !visible_inline_notice
}

struct BlockOnboardingInner {
    welcome: std::cell::OnceCell<Welcome>,
    workspace: std::cell::OnceCell<Rc<WallpaperLayer>>,
    card: gtk::Box,
    phase: Cell<BlockOnboardingPhase>,
    surface_suspended: Cell<bool>,
    inline_notices: RefCell<Vec<ObservedInlineNotice>>,
}

impl BlockOnboardingInner {
    fn sync_visibility(&self) {
        let visible_notice = self.inline_notices.borrow().iter().any(|notice| {
            let (Some(widget), Some(parent)) = (notice.widget.upgrade(), notice.parent.upgrade())
            else {
                return false;
            };
            widget.is_visible() && widget.parent().as_ref() == Some(&parent)
        });
        let eligible = should_show_onboarding(
            self.phase.get(),
            self.surface_suspended.get(),
            visible_notice,
        );
        let expanded = eligible && self.welcome.get().is_some_and(Welcome::layout_fits);
        if let Some(layer) = self.workspace.get() {
            layer.area.set_visible(layer.enabled.get() && !expanded);
        }
        if let Some(welcome) = self.welcome.get() {
            welcome.layer.set_visible(expanded);
            if self.phase.get() == BlockOnboardingPhase::Dismissed
                || self.phase.get() == BlockOnboardingPhase::Disabled
                || welcome.collapsed.get()
            {
                welcome.wallpaper.area.set_visible(false);
            }
            let wallpaper = &welcome.wallpaper;
            wallpaper.enabled.set(expanded);
            wallpaper.area.set_opacity(if expanded { 1.0 } else { 0.0 });
            wallpaper.sync_animation();
        }
        self.card.set_visible(eligible && !expanded);
    }
}

/// Owns the pane-local overlay card and its one-way visibility state.
///
/// Clones share both the GTK widget and the state cell, so `TermView`, the
/// history loader, and `BlockBackend` can each retain a lightweight handle.
#[derive(Clone)]
pub(crate) struct BlockOnboarding {
    inner: Rc<BlockOnboardingInner>,
}

impl BlockOnboarding {
    /// Build the card and, for Block mode, attach it to `overlay` without
    /// allowing it to affect measurement or pointer/focus routing.
    ///
    /// `enabled` must be false for Unified.  VTE mode never constructs this
    /// type because it does not use the Block `TermView`.
    pub(crate) fn attach(overlay: &gtk::Overlay, enabled: bool) -> Self {
        let card = build_card();
        let phase = if enabled {
            overlay.add_overlay(&card);
            overlay.set_measure_overlay(&card, false);
            BlockOnboardingPhase::AwaitingHistory
        } else {
            BlockOnboardingPhase::Disabled
        };

        card.set_visible(false);
        Self {
            inner: Rc::new(BlockOnboardingInner {
                card,
                welcome: std::cell::OnceCell::new(),
                workspace: std::cell::OnceCell::new(),
                phase: Cell::new(phase),
                surface_suspended: Cell::new(false),
                inline_notices: RefCell::new(Vec::new()),
            }),
        }
    }

    pub(super) fn install_workspace(
        &self,
        overlay: &gtk::Overlay,
        theme: WelcomeTheme,
        enabled: bool,
    ) {
        self.inner
            .workspace
            .get_or_init(|| WallpaperLayer::install(overlay, theme, enabled));
    }

    pub(super) fn sync_workspace(&self, theme: WelcomeTheme, enabled: bool) {
        let welcome = self.inner.welcome.get();
        if let Some(layer) = self.inner.workspace.get() {
            layer.configure_for(
                theme,
                enabled,
                welcome.is_some_and(|w| w.layer.is_visible()),
            );
        }
        // An external settings change may arrive while the launcher is open.
        // Reflect it in the controls without writing the configuration again.
        if let Some(welcome) = welcome {
            welcome.reflecting.set(true);
            welcome.keep_toggle.set_active(enabled);
            for (item, button) in WelcomeTheme::ALL.into_iter().zip(&welcome.theme_buttons) {
                if theme == item {
                    button.set_active(true);
                }
            }
            welcome.reflecting.set(false);
        }
    }

    /// Permanently disable onboarding/welcome for non-startup panes or when the
    /// user disabled the startup welcome page.
    pub(crate) fn disable(&self) {
        self.inner.phase.set(BlockOnboardingPhase::Disabled);
        self.sync_visibility();
    }

    /// Install a separate non-measuring layer. The compact status remains
    /// pointer-transparent and the live prompt keeps the keyboard throughout.
    pub(super) fn install_welcome(
        &self,
        map: &KeybindingMap,
        show_welcome_by_default: bool,
        initial_theme: WelcomeTheme,
        on_change: impl Fn(WelcomeChange) + 'static,
        focus: impl Fn() + 'static,
        dispatch: impl Fn(&gtk::Button, Action) + 'static,
    ) {
        if let Some(welcome) = self.inner.welcome.get() {
            welcome.startup_toggle.set_active(show_welcome_by_default);
            for (theme, button) in WelcomeTheme::ALL.into_iter().zip(&welcome.theme_buttons) {
                if theme == initial_theme {
                    button.set_active(true);
                }
            }
            self.sync_shortcuts(map);
            return;
        }
        let Some(overlay) = self.inner.card.parent().and_downcast::<gtk::Overlay>() else {
            return;
        };
        let panel = gtk::Box::new(gtk::Orientation::Vertical, 0);
        panel.add_css_class("terminal-entry");
        // Keep the inner panel measurable even while its wrapper is hidden.
        let layer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        layer.set_halign(gtk::Align::Center);
        layer.set_valign(gtk::Align::Center);
        layer.append(&panel);
        let symbol = gtk::Label::new(Some(">_"));
        symbol.set_accessible_role(gtk::AccessibleRole::Presentation);
        symbol.add_css_class("entry-symbol");
        symbol.set_halign(gtk::Align::Center);
        panel.append(&symbol);
        let kicker = gtk::Label::new(Some("✦  ANVIL TERMINAL"));
        kicker.set_accessible_role(gtk::AccessibleRole::Presentation);
        kicker.add_css_class("entry-kicker");
        kicker.set_halign(gtk::Align::Center);
        panel.append(&kicker);
        let title = gtk::Label::new(Some("Start a terminal session"));
        title.add_css_class("entry-title");
        panel.append(&title);
        let description = gtk::Label::new(Some(
            "Type below to use the current shell, open a new one,\nor connect to an SSH host.",
        ));
        description.set_justify(gtk::Justification::Center);
        description.add_css_class("entry-description");
        panel.append(&description);
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        actions.set_halign(gtk::Align::Center);
        let use_shell = gtk::Button::with_label("Use this shell");
        use_shell.add_css_class("entry-primary");
        use_shell.set_focus_on_click(false);
        let weak = Rc::downgrade(&self.inner);
        use_shell.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                if let Some(welcome) = inner.welcome.get() {
                    welcome.collapsed.set(true);
                }
                inner.sync_visibility();
                focus();
            }
        });
        actions.append(&use_shell);
        let dispatch = Rc::new(dispatch);
        for (caption, action) in [
            ("Connect over SSH", Action::ShowRemotePicker),
            ("New shell", Action::NewTab),
        ] {
            let button = gtk::Button::with_label(caption);
            button.set_focus_on_click(false);
            let dispatch = dispatch.clone();
            button.connect_clicked(move |button| dispatch(button, action));
            actions.append(&button);
        }
        panel.append(&actions);
        let shortcuts = gtk::Box::new(gtk::Orientation::Horizontal, 18);
        shortcuts.add_css_class("entry-shortcuts");
        shortcuts.set_halign(gtk::Align::Center);
        panel.append(&shortcuts);

        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        footer.set_halign(gtk::Align::Center);
        footer.set_margin_top(16);
        let on_change = Rc::new(on_change);
        let preferences = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let startup_toggle = gtk::CheckButton::with_label("Show on startup");
        startup_toggle.set_active(show_welcome_by_default);
        startup_toggle.set_focus_on_click(false);
        startup_toggle.add_css_class("entry-startup-toggle");
        let on_toggle = on_change.clone();
        startup_toggle.connect_toggled(move |button| {
            on_toggle(WelcomeChange::ShowOnStartup(button.is_active()));
        });
        preferences.append(&startup_toggle);
        let keep_toggle = gtk::CheckButton::with_label("Keep background");
        keep_toggle.set_tooltip_text(Some(
            "Keep a dimmer wallpaper behind Block, Chat, Unified and Shell",
        ));
        keep_toggle.set_active(self.inner.workspace.get().is_none_or(|w| w.enabled.get()));
        keep_toggle.set_focus_on_click(false);
        keep_toggle.add_css_class("entry-startup-toggle");
        let on_toggle = on_change.clone();
        let weak = Rc::downgrade(&self.inner);
        keep_toggle.connect_toggled(move |button| {
            let Some(inner) = weak.upgrade() else { return };
            if inner.welcome.get().is_some_and(|w| !w.reflecting.get()) {
                on_toggle(WelcomeChange::WorkspaceWallpaper(button.is_active()));
            }
        });
        preferences.append(&keep_toggle);
        footer.append(&preferences);

        let themes = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        themes.add_css_class("entry-themes");
        themes.set_valign(gtk::Align::Center);
        themes.set_accessible_role(gtk::AccessibleRole::Group);
        themes.update_property(&[gtk::accessible::Property::Label("Welcome wallpaper")]);
        panel.add_css_class(initial_theme.as_str());
        let mut group = None;
        let theme_buttons = WelcomeTheme::ALL.map(|theme| {
            let button = gtk::ToggleButton::with_label(theme.label());
            button.set_focus_on_click(false);
            button.set_tooltip_text(Some(&format!("{} wallpaper", theme.label())));
            if let Some(first) = &group {
                button.set_group(Some(first));
            } else {
                group = Some(button.clone());
            }
            button.set_active(theme == initial_theme);
            let weak = Rc::downgrade(&self.inner);
            let on_change = on_change.clone();
            button.connect_toggled(move |button| {
                if !button.is_active() {
                    return;
                }
                let Some(inner) = weak.upgrade() else { return };
                let Some(welcome) = inner.welcome.get() else {
                    return;
                };
                let previous = welcome.wallpaper.theme.replace(theme);
                welcome.panel.remove_css_class(previous.as_str());
                welcome.panel.add_css_class(theme.as_str());
                welcome.wallpaper.area.queue_draw();
                if !welcome.reflecting.get() {
                    on_change(WelcomeChange::Theme(theme));
                }
            });
            themes.append(&button);
            button
        });
        footer.append(&themes);
        panel.append(&footer);

        let welcome = self.inner.welcome.get_or_init(|| {
            let wallpaper = WallpaperLayer::new(initial_theme, false);
            let observer = &wallpaper.area;
            observer.add_css_class("entry-glow");
            let weak_map = Rc::downgrade(&self.inner);
            observer.connect_map(move |_| {
                if let Some(inner) = weak_map.upgrade() {
                    inner.sync_visibility();
                }
            });
            let weak = Rc::downgrade(&self.inner);
            observer.connect_resize(move |_, _, _| {
                // Reflow the sibling overlays outside the allocation pass.
                let weak = weak.clone();
                glib::idle_add_local_once(move || {
                    if let Some(inner) = weak.upgrade() {
                        inner.sync_visibility();
                    }
                });
            });
            overlay.add_overlay(observer);
            overlay.set_measure_overlay(observer, false);
            overlay.add_overlay(&layer);
            overlay.set_measure_overlay(&layer, false);
            overlay.set_clip_overlay(&layer, true);
            Welcome {
                layer,
                panel,
                symbol,
                shortcuts,
                wallpaper,
                startup_toggle,
                keep_toggle,
                theme_buttons,
                collapsed: Cell::default(),
                reflecting: Cell::default(),
            }
        });
        welcome.sync_shortcuts(map);
        self.sync_visibility();
    }

    pub(super) fn sync_shortcuts(&self, map: &KeybindingMap) {
        if let Some(welcome) = self.inner.welcome.get() {
            welcome.sync_shortcuts(map);
            self.sync_visibility();
        }
    }

    /// Resolve the construction-time history gate.
    ///
    /// An empty (or failed/disabled) restore reveals the card only if no live
    /// command started while the load was pending.  A restored card permanently
    /// dismisses it.
    pub(crate) fn history_resolved(&self, restored_finished_block: bool) {
        self.apply(BlockOnboardingEvent::HistoryResolved {
            restored_finished_block,
        });
    }

    /// A running command owns the surface even before its first output.
    pub(crate) fn command_started(&self) {
        self.apply(BlockOnboardingEvent::CommandStarted);
    }

    /// Permanently dismiss the card after the first completed block is mounted.
    pub(crate) fn finished_block_observed(&self) {
        self.apply(BlockOnboardingEvent::FinishedBlockObserved);
    }

    /// Permanently retire guidance when this pane accepts its first human
    /// input. Keeping it until CommandEnd would cover the command being typed
    /// and potentially a long first command's live output.
    pub(crate) fn human_input_observed(&self) {
        self.apply(BlockOnboardingEvent::HumanInputObserved);
    }

    /// Temporarily hide orientation while an alternate-screen program owns the
    /// viewport. This does not consume the one-shot lifecycle: if the program
    /// exits without producing a finished card, the empty pane may explain
    /// itself again.
    pub(crate) fn set_surface_suspended(&self, suspended: bool) {
        self.inner.surface_suspended.set(suspended);
        self.sync_visibility();
    }

    /// Observe a successfully mounted inline card. Visible cards take priority
    /// over empty-state guidance, without consuming its one-shot lifecycle.
    /// Hiding/removing the last card restores guidance only before real input
    /// or the first completed block. Re-pinning never duplicates observers.
    pub(crate) fn observe_inline_notice(&self, widget: &gtk::Widget) {
        let Some(parent) = widget.parent() else {
            return;
        };
        {
            let mut notices = self.inner.inline_notices.borrow_mut();
            notices.retain(|notice| notice.widget.upgrade().is_some());
            if let Some(notice) = notices
                .iter_mut()
                .find(|notice| notice.widget.upgrade().as_ref() == Some(widget))
            {
                notice.parent = parent.downgrade();
            } else {
                let weak = Rc::downgrade(&self.inner);
                let visible_notify = widget.connect_visible_notify(move |_| {
                    if let Some(inner) = weak.upgrade() {
                        inner.sync_visibility();
                    }
                });
                let weak = Rc::downgrade(&self.inner);
                let parent_notify = widget.connect_parent_notify(move |_| {
                    if let Some(inner) = weak.upgrade() {
                        inner.sync_visibility();
                    }
                });
                notices.push(ObservedInlineNotice {
                    widget: widget.downgrade(),
                    parent: parent.downgrade(),
                    visible_notify: Some(visible_notify),
                    parent_notify: Some(parent_notify),
                });
            }
        }
        self.sync_visibility();
    }

    #[cfg(test)]
    pub(crate) fn is_visible(&self) -> bool {
        self.inner.card.is_visible()
    }

    #[cfg(test)]
    fn widget(&self) -> &gtk::Widget {
        self.inner.card.upcast_ref()
    }

    #[cfg(test)]
    fn phase(&self) -> BlockOnboardingPhase {
        self.inner.phase.get()
    }

    fn apply(&self, event: BlockOnboardingEvent) {
        let next = transition(self.inner.phase.get(), event);
        self.inner.phase.set(next);
        self.sync_visibility();
    }

    fn sync_visibility(&self) {
        self.inner.sync_visibility();
    }
}

fn build_card() -> gtk::Box {
    let card = gtk::Box::new(gtk::Orientation::Vertical, 4);
    card.add_css_class("block-onboarding");
    card.set_halign(gtk::Align::Center);
    card.set_valign(gtk::Align::Start);
    card.set_margin_top(18);
    card.set_margin_start(18);
    card.set_margin_end(18);
    card.set_can_target(false);
    card.set_focusable(false);
    card.set_accessible_role(gtk::AccessibleRole::Status);
    card.update_property(&[gtk::accessible::Property::Label(
        BLOCK_ONBOARDING_ACCESSIBLE_LABEL,
    )]);

    let title = gtk::Label::new(Some(TITLE));
    title.add_css_class("block-onboarding-title");
    title.set_wrap(true);
    title.set_max_width_chars(72);
    title.set_justify(gtk::Justification::Center);
    title.set_can_target(false);
    title.set_focusable(false);
    title.set_accessible_role(gtk::AccessibleRole::Presentation);

    let body = gtk::Label::new(Some(BODY));
    body.add_css_class("block-onboarding-body");
    body.set_wrap(true);
    body.set_max_width_chars(72);
    body.set_justify(gtk::Justification::Center);
    body.set_can_target(false);
    body.set_focusable(false);
    body.set_accessible_role(gtk::AccessibleRole::Presentation);

    card.append(&title);
    card.append(&body);
    card
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wallpaper_cache_tracks_theme_size_and_device_scale() {
        let mut cache = None;
        let target = gtk::cairo::ImageSurface::create(gtk::cairo::Format::Rgb24, 500, 300).unwrap();
        let cr = gtk::cairo::Context::new(&target).unwrap();
        let mut scene = Wallpaper {
            theme: WelcomeTheme::Winter,
            width: 500,
            height: 300,
            scale: 1,
        };
        scene.paint(&cr, 0.85, &mut cache, false);
        let first = cache.as_ref().unwrap().image.clone();
        scene.paint(&cr, 1.0, &mut cache, false);
        assert_eq!(
            cache.as_ref().unwrap().image.to_raw_none(),
            first.to_raw_none()
        );
        scene.theme = WelcomeTheme::Christmas;
        scene.paint(&cr, 1.1, &mut cache, false);
        assert_ne!(
            cache.as_ref().unwrap().image.to_raw_none(),
            first.to_raw_none()
        );
        scene.scale = 2;
        scene.width = 600;
        scene.paint(&cr, 1.2, &mut cache, false);
        assert_eq!(cache.as_ref().unwrap().image.width(), 1200);
        assert_eq!(cache.as_ref().unwrap().image.device_scale(), (2.0, 2.0));
        scene.theme = WelcomeTheme::Aura;
        scene.paint(&cr, 1.3, &mut cache, false);
        assert!(cache.is_none());
        assert!(cr.status().is_ok());
        scene.theme = WelcomeTheme::Winter;
        scene.width = 8000;
        assert!(scene.background().is_none());
        scene.width = i32::MAX;
        assert!(scene.background().is_none());
    }

    #[test]
    #[ignore = "requires DISPLAY"]
    fn working_wallpaper_is_below_the_shell_and_stops_when_hidden() {
        gtk::init().expect("GTK display");
        let screen = gtk::TextView::new();
        let scroll = gtk::ScrolledWindow::builder().child(&screen).build();
        let overlay = gtk::Overlay::builder().child(&scroll).build();
        let layer = WallpaperLayer::for_screen(&screen, WelcomeTheme::Winter, true).unwrap();
        assert_eq!(overlay.child().unwrap(), scroll);
        assert_eq!(overlay.first_child().unwrap(), layer.area);
        assert!(!layer.area.can_target());
        assert!(!layer.area.is_focusable());
        assert!(!overlay.is_measure_overlay(&layer.area));
        assert!(layer.area.opacity() < 0.5);
        let window = gtk::Window::builder()
            .default_width(700)
            .default_height(350)
            .child(&overlay)
            .build();
        window.present();
        let settings = layer.area.settings();
        let previous = settings.is_gtk_enable_animations();
        settings.set_gtk_enable_animations(true);
        assert!(layer.area.is_mapped());
        assert!(layer.tick.borrow().is_some());
        settings.set_gtk_enable_animations(false);
        assert!(layer.tick.borrow().is_none());
        assert!(layer.area.is_visible());
        settings.set_gtk_enable_animations(true);
        layer.configure(WelcomeTheme::Aura, true);
        assert!(layer.tick.borrow().is_some());
        assert_eq!(layer.theme.get(), WelcomeTheme::Aura);
        window.set_visible(false);
        assert!(layer.tick.borrow().is_none());
        assert!(layer.background.borrow().is_none());
        settings.set_gtk_enable_animations(previous);
        window.close();
    }

    #[test]
    #[ignore = "requires DISPLAY"]
    fn welcome_keeps_the_prompt_live_and_respects_history_and_input() {
        gtk::init().expect("GTK display");
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&gtk::Box::new(gtk::Orientation::Vertical, 0)));
        let entry = BlockOnboarding::attach(&overlay, true);
        entry.install_workspace(&overlay, WelcomeTheme::Winter, true);
        let workspace = entry.inner.workspace.get().unwrap();
        let focused = Rc::new(Cell::new(false));
        let target = focused.clone();
        let events = Rc::new(RefCell::new(Vec::new()));
        let received = events.clone();
        let changes = Rc::new(RefCell::new(Vec::new()));
        let recorded = changes.clone();
        entry.install_welcome(
            &KeybindingMap::from_defaults(),
            true,
            WelcomeTheme::Winter,
            move |change| recorded.borrow_mut().push(change),
            move || target.set(true),
            move |_, action| received.borrow_mut().push(action),
        );
        let welcome = entry.inner.welcome.get().unwrap();
        assert!(!overlay.is_measure_overlay(&welcome.layer));
        assert!(!welcome.layer.is_visible());
        let window = gtk::Window::builder()
            .default_width(900)
            .default_height(450)
            .child(&overlay)
            .build();
        window.present();
        entry.history_resolved(false);
        let main = glib::MainContext::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !welcome.layer.is_mapped() && std::time::Instant::now() < deadline {
            while main.pending() {
                main.iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(welcome.layer.is_mapped());
        assert!(!workspace.area.is_visible());
        assert!(workspace.tick.borrow().is_none());
        assert!(workspace.background.borrow().is_none());
        assert!(!entry.inner.card.is_visible());
        assert!(events.borrow().is_empty());
        assert!(!welcome.wallpaper.area.can_target());
        assert!(changes.borrow().is_empty());
        for (theme, button) in WelcomeTheme::ALL.into_iter().zip(&welcome.theme_buttons) {
            assert!(!button.gets_focus_on_click());
            if theme == WelcomeTheme::Christmas {
                button.emit_clicked();
            }
        }
        assert_eq!(welcome.wallpaper.theme.get(), WelcomeTheme::Christmas);
        assert!(welcome.panel.has_css_class("christmas"));
        assert_eq!(
            welcome
                .theme_buttons
                .iter()
                .filter(|button| button.is_active())
                .count(),
            1
        );
        assert!(welcome.keep_toggle.is_active());
        welcome.keep_toggle.set_active(false);
        welcome.startup_toggle.set_active(false);
        assert_eq!(
            *changes.borrow(),
            [
                WelcomeChange::Theme(WelcomeTheme::Christmas),
                WelcomeChange::WorkspaceWallpaper(false),
                WelcomeChange::ShowOnStartup(false),
            ]
        );
        assert!(welcome.layer.is_visible());
        entry.set_surface_suspended(true);
        assert!(!welcome.layer.is_visible());
        assert!(welcome.wallpaper.tick.borrow().is_none());
        assert!(welcome.wallpaper.background.borrow().is_none());
        entry.set_surface_suspended(false);
        assert!(welcome.layer.is_visible());
        let actions = welcome.shortcuts.prev_sibling().unwrap();
        let focus = actions.first_child().and_downcast::<gtk::Button>().unwrap();
        let ssh = focus.next_sibling().and_downcast::<gtk::Button>().unwrap();
        let new = ssh.next_sibling().and_downcast::<gtk::Button>().unwrap();
        ssh.emit_clicked();
        new.emit_clicked();
        assert_eq!(*events.borrow(), [Action::ShowRemotePicker, Action::NewTab]);
        focus.emit_clicked();
        assert!(focused.get());
        assert!(!welcome.layer.is_visible());
        assert!(entry.inner.card.is_visible());
        entry.human_input_observed();
        entry.history_resolved(false);
        assert!(!welcome.layer.is_visible());
        assert!(!entry.inner.card.is_visible());
        // The working wallpaper survives dismissal and subsequent reloads.
        assert!(workspace.area.is_visible());
        entry.sync_workspace(WelcomeTheme::Aura, false);
        assert!(!workspace.area.is_visible());
        assert!(workspace.tick.borrow().is_none());
        assert!(!overlay.has_css_class("workspace-wallpaper"));
        entry.sync_workspace(WelcomeTheme::Christmas, true);
        assert!(workspace.area.is_visible());
        assert_eq!(workspace.theme.get(), WelcomeTheme::Christmas);
        assert!(welcome.keep_toggle.is_active());
        assert_eq!(
            changes.borrow().len(),
            3,
            "settings reflection must not write back"
        );
        window.close();
    }

    #[test]
    fn block_onboarding_state_is_block_only_and_one_way() {
        use BlockOnboardingEvent::{
            CommandStarted, FinishedBlockObserved, HistoryResolved, HumanInputObserved,
        };
        use BlockOnboardingPhase::{AwaitingHistory, Disabled, Dismissed, Visible};

        assert_eq!(transition(Disabled, FinishedBlockObserved), Disabled);
        assert_eq!(
            transition(
                AwaitingHistory,
                HistoryResolved {
                    restored_finished_block: false,
                }
            ),
            Visible
        );
        assert_eq!(transition(Disabled, CommandStarted), Disabled);
        assert_eq!(transition(Visible, CommandStarted), Dismissed);
        assert_eq!(transition(AwaitingHistory, CommandStarted), Dismissed);
        assert_eq!(transition(Visible, FinishedBlockObserved), Dismissed);
        assert_eq!(transition(Visible, HumanInputObserved), Dismissed);
        assert_eq!(transition(AwaitingHistory, HumanInputObserved), Dismissed);
        assert_eq!(
            transition(
                Dismissed,
                HistoryResolved {
                    restored_finished_block: false,
                }
            ),
            Dismissed,
            "an empty later state must not replay onboarding in this pane"
        );
        assert_eq!(
            transition(
                AwaitingHistory,
                HistoryResolved {
                    restored_finished_block: true,
                }
            ),
            Dismissed
        );
    }

    #[test]
    fn live_finish_wins_over_late_empty_history() {
        use BlockOnboardingEvent::{FinishedBlockObserved, HistoryResolved};
        use BlockOnboardingPhase::{AwaitingHistory, Dismissed};

        let after_live_finish = transition(AwaitingHistory, FinishedBlockObserved);
        assert_eq!(after_live_finish, Dismissed);
        assert_eq!(
            transition(
                after_live_finish,
                HistoryResolved {
                    restored_finished_block: false,
                }
            ),
            Dismissed
        );
    }

    #[test]
    fn visible_notices_only_suspend_eligible_empty_guidance() {
        for phase in [
            BlockOnboardingPhase::Disabled,
            BlockOnboardingPhase::AwaitingHistory,
            BlockOnboardingPhase::Visible,
            BlockOnboardingPhase::Dismissed,
        ] {
            for suspended in [false, true] {
                assert!(!should_show_onboarding(phase, suspended, true));
                assert_eq!(
                    should_show_onboarding(phase, suspended, false),
                    phase == BlockOnboardingPhase::Visible && !suspended,
                );
            }
        }
    }

    #[test]
    #[ignore = "requires DISPLAY"]
    fn inline_notice_priority_handles_multiple_cards_reparenting_and_narrow_panes() {
        gtk::init().expect("gtk display");
        let main = gtk::glib::MainContext::default();
        for width in [700, 380, 280] {
            let overlay = gtk::Overlay::new();
            let document = gtk::Box::new(gtk::Orientation::Vertical, 0);
            overlay.set_child(Some(&document));
            let onboarding = BlockOnboarding::attach(&overlay, true);
            let window = gtk::Window::builder()
                .default_width(width)
                .default_height(240)
                .child(&overlay)
                .build();
            window.present();
            onboarding.history_resolved(false);
            assert!(onboarding.is_visible());

            let notice = gtk::Label::new(Some("Local companion status"));
            notice.set_wrap(true);
            document.append(&notice);
            for _ in 0..8 {
                onboarding.observe_inline_notice(notice.upcast_ref());
                assert_eq!(onboarding.inner.inline_notices.borrow().len(), 1);
                assert!(!onboarding.is_visible());
                notice.set_visible(false);
                assert!(
                    onboarding.is_visible(),
                    "off restores an untouched empty hint"
                );
                notice.set_visible(true);
                assert!(
                    !onboarding.is_visible(),
                    "on reserves the space for the notice"
                );
            }
            onboarding.history_resolved(false);
            assert!(
                !onboarding.is_visible(),
                "a late history result cannot cover a notice"
            );
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while !notice.is_mapped() && std::time::Instant::now() < deadline {
                while main.pending() {
                    main.iteration(false);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(notice.is_mapped());
            assert!(
                !onboarding.widget().is_mapped(),
                "no overlap even in the narrowest pane"
            );
            let bounds = notice.compute_bounds(&overlay).expect("notice bounds");
            assert!(bounds.x() >= 0.0 && bounds.width() <= overlay.width() as f32);

            let second = gtk::Label::new(Some("Another inline notice"));
            document.append(&second);
            onboarding.observe_inline_notice(second.upcast_ref());
            notice.set_visible(false);
            assert!(
                !onboarding.is_visible(),
                "the second visible notice still owns priority"
            );
            second.set_visible(false);
            assert!(onboarding.is_visible());
            onboarding.set_surface_suspended(true);
            second.set_visible(true);
            second.set_visible(false);
            assert!(
                !onboarding.is_visible(),
                "notice changes cannot end alternate-screen suspension"
            );
            onboarding.set_surface_suspended(false);
            assert!(onboarding.is_visible());

            second.set_visible(true);
            document.remove(&second);
            assert!(
                onboarding.is_visible(),
                "removing the last visible notice restores the hint"
            );
            onboarding.observe_inline_notice(second.upcast_ref());
            assert_eq!(
                onboarding.inner.inline_notices.borrow().len(),
                2,
                "detached observations are ignored"
            );
            let other_document = gtk::Box::new(gtk::Orientation::Vertical, 0);
            other_document.append(&second);
            assert!(
                onboarding.is_visible(),
                "a card in another pane cannot suppress this hint"
            );
            second.set_visible(false);
            second.set_visible(true);
            assert!(onboarding.is_visible());
            other_document.remove(&second);
            document.append(&second);
            onboarding.observe_inline_notice(second.upcast_ref());
            assert!(!onboarding.is_visible());
            assert_eq!(
                onboarding.inner.inline_notices.borrow().len(),
                2,
                "remounting reuses observers"
            );

            onboarding.human_input_observed();
            notice.set_visible(false);
            second.set_visible(false);
            assert!(
                !onboarding.is_visible(),
                "first input dismisses even while guidance is suppressed"
            );
            onboarding.history_resolved(false);
            assert_eq!(onboarding.phase(), BlockOnboardingPhase::Dismissed);
            assert!(!onboarding.is_visible());

            let notice_weak = notice.downgrade();
            document.remove(&notice);
            drop(notice);
            assert!(
                notice_weak.upgrade().is_none(),
                "observation never retains a notice"
            );
            onboarding.observe_inline_notice(second.upcast_ref());
            assert_eq!(
                onboarding.inner.inline_notices.borrow().len(),
                1,
                "dead observations are pruned"
            );
            let inner_weak = Rc::downgrade(&onboarding.inner);
            drop(onboarding);
            assert!(
                inner_weak.upgrade().is_none(),
                "signal callbacks never retain the pane owner"
            );
            second.set_visible(true); // Safe after its observation owner is gone.
            window.close();
        }

        // Completion is a second, independent permanent-dismissal boundary.
        let overlay = gtk::Overlay::new();
        let document = gtk::Box::new(gtk::Orientation::Vertical, 0);
        overlay.set_child(Some(&document));
        let onboarding = BlockOnboarding::attach(&overlay, true);
        let notice = gtk::Label::new(Some("Companion"));
        document.append(&notice);
        onboarding.observe_inline_notice(notice.upcast_ref());
        onboarding.history_resolved(false);
        assert!(!onboarding.is_visible());
        onboarding.finished_block_observed();
        document.remove(&notice);
        onboarding.history_resolved(false);
        assert_eq!(onboarding.phase(), BlockOnboardingPhase::Dismissed);
        assert!(
            !onboarding.is_visible(),
            "a finished command never replays onboarding after notice removal"
        );
    }

    #[test]
    #[ignore = "requires DISPLAY"]
    fn block_onboarding_overlay_is_non_measuring_and_non_targetable() {
        gtk::init().expect("gtk init");

        let overlay = gtk::Overlay::new();
        let surface = gtk::Box::new(gtk::Orientation::Vertical, 0);
        surface.set_size_request(320, 180);
        overlay.set_child(Some(&surface));
        let width_before = overlay.measure(gtk::Orientation::Horizontal, -1);
        let height_before = overlay.measure(gtk::Orientation::Vertical, -1);

        let onboarding = BlockOnboarding::attach(&overlay, true);
        let card = onboarding.widget();
        assert_eq!(card.parent().as_ref(), Some(overlay.upcast_ref()));
        assert!(!overlay.is_measure_overlay(card));
        assert!(!card.can_target());
        assert!(!card.is_focusable());
        assert_eq!(card.accessible_role(), gtk::AccessibleRole::Status);
        assert_eq!(
            overlay.measure(gtk::Orientation::Horizontal, -1),
            width_before
        );
        assert_eq!(
            overlay.measure(gtk::Orientation::Vertical, -1),
            height_before
        );

        assert_eq!(onboarding.phase(), BlockOnboardingPhase::AwaitingHistory);
        assert!(!card.is_visible());
        onboarding.history_resolved(false);
        assert_eq!(onboarding.phase(), BlockOnboardingPhase::Visible);
        assert!(card.is_visible());
        onboarding.set_surface_suspended(true);
        assert_eq!(onboarding.phase(), BlockOnboardingPhase::Visible);
        assert!(
            !card.is_visible(),
            "onboarding must not cover a full-screen app"
        );
        onboarding.history_resolved(false);
        assert!(
            !card.is_visible(),
            "history refresh must not defeat suspension"
        );
        onboarding.set_surface_suspended(false);
        assert!(card.is_visible());
        assert_eq!(
            overlay.measure(gtk::Orientation::Horizontal, -1),
            width_before,
            "revealing an overlay must not change the live surface width"
        );
        assert_eq!(
            overlay.measure(gtk::Orientation::Vertical, -1),
            height_before,
            "revealing an overlay must not consume live terminal rows"
        );
        let input_handle = onboarding.clone();
        input_handle.human_input_observed();
        assert_eq!(onboarding.phase(), BlockOnboardingPhase::Dismissed);
        assert!(!card.is_visible());
        onboarding.history_resolved(false);
        assert!(
            !card.is_visible(),
            "accepted input permanently retires guidance before CommandEnd"
        );

        // A separate pane still covers the completion-driven path.
        let completion_overlay = gtk::Overlay::new();
        completion_overlay.set_child(Some(&gtk::Box::new(gtk::Orientation::Vertical, 0)));
        let onboarding = BlockOnboarding::attach(&completion_overlay, true);
        onboarding.history_resolved(false);
        let card = onboarding.widget();
        let backend_handle = onboarding.clone();
        backend_handle.finished_block_observed();
        assert_eq!(onboarding.phase(), BlockOnboardingPhase::Dismissed);
        assert!(!card.is_visible());
        onboarding.history_resolved(false);
        assert!(!card.is_visible());
        onboarding.set_surface_suspended(false);
        assert!(
            !card.is_visible(),
            "dismissal remains absorbing after suspension"
        );

        let disabled = BlockOnboarding::attach(&overlay, false);
        assert_eq!(disabled.phase(), BlockOnboardingPhase::Disabled);
        assert!(disabled.widget().parent().is_none());
        disabled.history_resolved(false);
        assert_eq!(disabled.phase(), BlockOnboardingPhase::Disabled);
        assert!(!disabled.widget().is_visible());
    }
}
