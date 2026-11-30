//! Relm4 component for the read-only diagnostics dashboard.

use relm4::adw;
use relm4::adw::prelude::*;
use relm4::gtk;
use relm4::prelude::*;

pub(crate) type DebugInfo = Vec<(String, Vec<(String, String)>)>;

#[derive(Debug)]
pub(crate) enum DebugDashboardMsg {
    Toggle(DebugInfo),
    Close,
}

pub(crate) struct DebugDashboardModel {
    parent: adw::ApplicationWindow,
    summary_text: std::rc::Rc<std::cell::RefCell<String>>,
}

#[relm4::component(pub(crate))]
impl Component for DebugDashboardModel {
    type Init = adw::ApplicationWindow;
    type Input = DebugDashboardMsg;
    type Output = ();
    type CommandOutput = ();

    view! {
        root = adw::Dialog {
            add_css_class: "workspace-dialog",
            set_title: "Debug Dashboard",
            set_content_width: 480,
            set_content_height: 560,

            #[wrap(Some)]
            set_child = &adw::ToolbarView {
                add_top_bar = &adw::HeaderBar {
                    #[name(copy_button)]
                    pack_end = &gtk::Button {
                        set_label: "Copy",
                        set_tooltip_text: Some("Copy all diagnostics as plain text"),
                        add_css_class: "flat",
                    },
                },

                #[wrap(Some)]
                set_content = &gtk::ScrolledWindow {
                    set_hexpand: true,
                    set_vexpand: true,

                    #[name(content)]
                    gtk::Box {
                        set_orientation: gtk::Orientation::Vertical,
                        set_spacing: 18,
                        set_margin_all: 12,
                    },
                },

                add_bottom_bar = &gtk::Box {
                    set_orientation: gtk::Orientation::Horizontal,
                    add_css_class: "dialog-footer-hints",

                    gtk::Label {
                        set_label: "F12 / Esc Close  ·  Values are selectable",
                        set_hexpand: true,
                        set_xalign: 0.0,
                    },
                },
            },

            add_controller = gtk::EventControllerKey {
                set_propagation_phase: gtk::PropagationPhase::Capture,
                connect_key_pressed[sender] => move |_, key, _, _| {
                    if matches!(key, gtk::gdk::Key::Escape | gtk::gdk::Key::F12) {
                        sender.input(DebugDashboardMsg::Close);
                        gtk::glib::Propagation::Stop
                    } else {
                        gtk::glib::Propagation::Proceed
                    }
                },
            },
        }
    }

    fn init(
        parent: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let model = Self {
            parent,
            summary_text: std::rc::Rc::new(std::cell::RefCell::new(String::new())),
        };
        let widgets = view_output!();
        let summary_text = model.summary_text.clone();
        let copy_generation = std::rc::Rc::new(std::cell::Cell::new(0u64));
        widgets.copy_button.connect_clicked(move |button| {
            let text = summary_text.borrow().clone();
            if text.is_empty() {
                return;
            }
            button.clipboard().set_text(&text);
            let generation = copy_generation.get().wrapping_add(1);
            copy_generation.set(generation);
            button.set_label("Copied ✓");
            button.add_css_class("dialog-copied-feedback");
            let weak = button.downgrade();
            let gen_ref = copy_generation.clone();
            gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(1600), move || {
                if gen_ref.get() == generation {
                    if let Some(btn) = weak.upgrade() {
                        btn.set_label("Copy");
                        btn.remove_css_class("dialog-copied-feedback");
                    }
                }
            });
        });
        ComponentParts { model, widgets }
    }

    fn update_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        msg: Self::Input,
        _sender: ComponentSender<Self>,
        root: &Self::Root,
    ) {
        match msg {
            DebugDashboardMsg::Toggle(info) => {
                if root.parent().is_some() {
                    root.force_close();
                    return;
                }
                while let Some(child) = widgets.content.first_child() {
                    widgets.content.remove(&child);
                }
                let mut plain = String::new();
                for (section, rows) in info {
                    if !plain.is_empty() {
                        plain.push('\n');
                    }
                    plain.push_str(&format!("[{section}]\n"));
                    let group = adw::PreferencesGroup::new();
                    group.set_title(&section);
                    for (key, value) in rows {
                        plain.push_str(&format!("{key}: {value}\n"));
                        let row = adw::ActionRow::builder().title(key).build();
                        let value_label = gtk::Label::new(Some(&value));
                        value_label.add_css_class("dim-label");
                        value_label.add_css_class("debug-value-mono");
                        value_label.set_selectable(true);
                        value_label.set_xalign(1.0);
                        row.add_suffix(&value_label);
                        group.add(&row);
                    }
                    widgets.content.append(&group);
                }
                *self.summary_text.borrow_mut() = plain;
                root.present(Some(&self.parent));
            }
            DebugDashboardMsg::Close => root.force_close(),
        }
    }
}
