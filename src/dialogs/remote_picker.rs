//! Relm4 component for selecting a configured remote host.

use relm4::adw;
use relm4::adw::prelude::*;
use relm4::factory::{DynamicIndex, FactoryComponent, FactorySender, FactoryVecDeque};
use relm4::gtk;
use relm4::prelude::*;

use crate::config::RemoteHost;

/// An ephemeral selection snapshot. Keep profile fields out of message/debug
/// traces; shared ownership avoids copying every profile into every tab row.
#[derive(Clone, PartialEq)]
pub(crate) struct CapturedRemoteProfile(std::sync::Arc<RemoteHost>);

impl std::fmt::Debug for CapturedRemoteProfile {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("CapturedRemoteProfile(..)")
    }
}

impl CapturedRemoteProfile {
    pub(crate) fn new(host: RemoteHost) -> Self {
        Self(std::sync::Arc::new(host))
    }

    pub(crate) fn name(&self) -> &str {
        &self.0.name
    }

    /// Editor identity must also allow repairing/removing unavailable profiles.
    /// Connection admission remains the stricter, separate `resolve` path.
    pub(crate) fn exact_index_in(&self, hosts: &[RemoteHost]) -> Option<usize> {
        let mut matches = hosts
            .iter()
            .enumerate()
            .filter(|(_, host)| *host == self.0.as_ref())
            .map(|(index, _)| index);
        let index = matches.next()?;
        matches.next().is_none().then_some(index)
    }

    pub(crate) fn resolve(&self, hosts: &[RemoteHost]) -> Result<RemoteHost, &'static str> {
        resolve_picked_profile(hosts, &self.0)
    }
}

pub(crate) fn captured_menu_profiles(hosts: &[RemoteHost]) -> Vec<CapturedRemoteProfile> {
    // Preserve the existing menu limit; keyboard current-index actions remain
    // separate and are not converted into delayed snapshot selections.
    hosts
        .iter()
        .take(u8::MAX as usize)
        .cloned()
        .map(CapturedRemoteProfile::new)
        .collect()
}

#[derive(Debug)]
struct RemoteRow {
    source_index: usize,
    name: String,
    target: String,
    badge: String,
    is_docker: bool,
}

#[derive(Debug)]
enum RemoteRowOutput {
    Activate(usize),
}

#[relm4::factory]
impl FactoryComponent for RemoteRow {
    type Init = (usize, RemoteHost);
    type Input = ();
    type Output = RemoteRowOutput;
    type CommandOutput = ();
    type ParentWidget = gtk::ListBox;

    view! {
        root = adw::ActionRow {
            set_use_markup: false,
            set_title: &self.name,
            set_subtitle: &self.target,
            set_activatable: true,
            add_suffix = &gtk::Label {
                set_label: &self.badge,
                set_valign: gtk::Align::Center,
                add_css_class: "dialog-badge",
                add_css_class: if self.is_docker { "dialog-badge-docker" } else { "dialog-badge-ssh" },
            },
            connect_activated[sender, source_index = self.source_index] => move |_| {
                let _ = sender.output(RemoteRowOutput::Activate(source_index));
            },
        }
    }

    fn init_model(
        (source_index, host): Self::Init,
        _index: &DynamicIndex,
        _sender: FactorySender<Self>,
    ) -> Self {
        let target = match host.user {
            Some(user) => format!("{user}@{}", host.host),
            None => host.host,
        };
        let transport = if host.docker { "Docker" } else { "SSH" };
        let badge = match host.deploy {
            jterm_core::jsh_remote::Deploy::Off => transport.to_string(),
            jterm_core::jsh_remote::Deploy::Persist => format!("{transport} · persist"),
            jterm_core::jsh_remote::Deploy::Incognito => format!("{transport} · incognito"),
        };
        Self {
            source_index,
            name: jterm_core::review_input::safe_inline_display(&host.name, 256),
            target: jterm_core::review_input::safe_inline_display(&target, 512),
            badge,
            is_docker: host.docker,
        }
    }
}

#[derive(Debug)]
pub(crate) enum RemotePickerMsg {
    Toggle(Vec<(usize, RemoteHost)>),
    Search(String),
    Activate(usize),
    Move(i32),
    Accept,
    Close,
}

#[derive(Debug)]
pub(crate) enum RemotePickerOutput {
    Connect(Box<CapturedRemoteProfile>),
}

fn captured_picker_host(hosts: &[(usize, RemoteHost)], source_index: usize) -> Option<RemoteHost> {
    hosts
        .iter()
        .find(|(index, _)| *index == source_index)
        .map(|(_, host)| host.clone())
}

/// Reordering is harmless; editing, removing, duplicating or invalidating the
/// displayed profile requires a new selection rather than changing its target.
pub(crate) fn resolve_picked_profile(
    hosts: &[RemoteHost],
    expected: &RemoteHost,
) -> Result<RemoteHost, &'static str> {
    crate::config::unique_checked_remote_profile_index(hosts, expected)
        .and_then(|index| hosts.get(index))
        .cloned()
        .ok_or(
            "Remote host changed or is no longer uniquely configured; reopen the host selection.",
        )
}

pub(crate) struct RemotePickerModel {
    parent: adw::ApplicationWindow,
    hosts: Vec<(usize, RemoteHost)>,
    query: String,
    rows: FactoryVecDeque<RemoteRow>,
}

#[relm4::component(pub(crate))]
impl Component for RemotePickerModel {
    type Init = adw::ApplicationWindow;
    type Input = RemotePickerMsg;
    type Output = RemotePickerOutput;
    type CommandOutput = ();

    view! {
        root = adw::Dialog {
            add_css_class: "workspace-dialog",
            set_title: "Connect to Remote Host",
            set_content_width: 480,
            set_content_height: 480,

            #[wrap(Some)]
            set_child = &adw::ToolbarView {
                add_top_bar = &adw::HeaderBar {},

                #[wrap(Some)]
                set_content = &gtk::Box {
                    set_orientation: gtk::Orientation::Vertical,

                    #[name(filter_entry)]
                    gtk::SearchEntry {
                        set_placeholder_text: Some("Search hosts…"),
                        set_hexpand: true,
                        set_margin_all: 12,
                        connect_search_changed[sender] => move |entry| {
                            sender.input(RemotePickerMsg::Search(entry.text().to_string()));
                        },
                    },

                    #[name(empty_state)]
                    gtk::Label {
                        set_label: "No matching remote hosts",
                        set_visible: false,
                        set_halign: gtk::Align::Center,
                        set_valign: gtk::Align::Center,
                        set_vexpand: true,
                        set_wrap: true,
                        add_css_class: "dim-label",
                        add_css_class: "dialog-empty-state",
                    },

                    #[name(list_scroll)]
                    gtk::ScrolledWindow {
                        set_hexpand: true,
                        set_vexpand: true,

                        #[local_ref]
                        list_box -> gtk::ListBox {
                            set_selection_mode: gtk::SelectionMode::Single,
                            add_css_class: "boxed-list",
                            set_margin_start: 12,
                            set_margin_end: 12,
                            set_margin_bottom: 12,
                        },
                    },

                    gtk::Box {
                        set_orientation: gtk::Orientation::Horizontal,
                        add_css_class: "dialog-footer-hints",

                        gtk::Label {
                            set_label: "↑↓ Navigate  ·  ↵ Connect  ·  Esc Close",
                            set_hexpand: true,
                            set_xalign: 0.0,
                        },

                        #[name(count_label)]
                        gtk::Label {
                            set_xalign: 1.0,
                            add_css_class: "dialog-count",
                        },
                    },
                },
            },

            add_controller = gtk::EventControllerKey {
                set_propagation_phase: gtk::PropagationPhase::Capture,
                connect_key_pressed[sender] => move |_, key, _, state| {
                    use gtk::gdk::{Key, ModifierType};
                    let ctrl_only = state.contains(ModifierType::CONTROL_MASK)
                        && !state.intersects(
                            ModifierType::SHIFT_MASK
                                | ModifierType::ALT_MASK
                                | ModifierType::SUPER_MASK,
                        );
                    let message = match key {
                        Key::Escape => Some(RemotePickerMsg::Close),
                        Key::Return | Key::KP_Enter => Some(RemotePickerMsg::Accept),
                        Key::Down => Some(RemotePickerMsg::Move(1)),
                        Key::Up => Some(RemotePickerMsg::Move(-1)),
                        Key::Page_Down => Some(RemotePickerMsg::Move(8)),
                        Key::Page_Up => Some(RemotePickerMsg::Move(-8)),
                        Key::n | Key::N if ctrl_only => Some(RemotePickerMsg::Move(1)),
                        Key::p | Key::P if ctrl_only => Some(RemotePickerMsg::Move(-1)),
                        Key::Home if ctrl_only => Some(RemotePickerMsg::Move(i32::MIN)),
                        Key::End if ctrl_only => Some(RemotePickerMsg::Move(i32::MAX)),
                        _ => None,
                    };
                    if let Some(message) = message {
                        sender.input(message);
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
        let rows =
            FactoryVecDeque::builder()
                .launch_default()
                .forward(sender.input_sender(), |output| match output {
                    RemoteRowOutput::Activate(index) => RemotePickerMsg::Activate(index),
                });
        let model = Self {
            parent,
            hosts: Vec::new(),
            query: String::new(),
            rows,
        };
        let list_box = model.rows.widget();
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        msg: Self::Input,
        sender: ComponentSender<Self>,
        root: &Self::Root,
    ) {
        match msg {
            RemotePickerMsg::Toggle(hosts) => {
                if root.parent().is_some() {
                    root.force_close();
                    return;
                }
                if hosts.is_empty() {
                    log::warn!("[remote] no remote_hosts configured; nothing to pick");
                    return;
                }
                self.hosts = hosts;
                self.query.clear();
                widgets.filter_entry.set_text("");
                self.rebuild_rows();
                self.select_first(widgets);
                root.present(Some(&self.parent));
                widgets.filter_entry.grab_focus();
            }
            RemotePickerMsg::Search(query) => {
                self.query = query;
                self.rebuild_rows();
                self.select_first(widgets);
            }
            RemotePickerMsg::Activate(index) => {
                if let Some(host) = captured_picker_host(&self.hosts, index) {
                    root.force_close();
                    let _ = sender.output(RemotePickerOutput::Connect(Box::new(
                        CapturedRemoteProfile::new(host),
                    )));
                }
            }
            RemotePickerMsg::Move(delta) => {
                let len = self.rows.len() as i32;
                if len == 0 {
                    return;
                }
                let current = widgets
                    .list_box
                    .selected_row()
                    .map(|row| row.index())
                    .unwrap_or(0);
                let next = current.saturating_add(delta).clamp(0, len - 1);
                if let Some(row) = widgets.list_box.row_at_index(next) {
                    widgets.list_box.select_row(Some(&row));
                    scroll_row_into_view(&widgets.list_scroll, &widgets.list_box, &row);
                }
            }
            RemotePickerMsg::Accept => {
                let Some(row) = widgets.list_box.selected_row() else {
                    return;
                };
                let source_index = self
                    .rows
                    .guard()
                    .get(row.index() as usize)
                    .map(|row| row.source_index);
                if let Some(host) =
                    source_index.and_then(|index| captured_picker_host(&self.hosts, index))
                {
                    root.force_close();
                    let _ = sender.output(RemotePickerOutput::Connect(Box::new(
                        CapturedRemoteProfile::new(host),
                    )));
                }
            }
            RemotePickerMsg::Close => root.force_close(),
        }
    }
}

impl RemotePickerModel {
    fn rebuild_rows(&mut self) {
        let query = self.query.trim().to_lowercase();
        let mut rows = self.rows.guard();
        rows.clear();
        for (source_index, host) in &self.hosts {
            let target = match &host.user {
                Some(user) => format!("{user}@{}", host.host),
                None => host.host.clone(),
            };
            let name = jterm_core::review_input::safe_inline_display(&host.name, 256);
            let target = jterm_core::review_input::safe_inline_display(&target, 512);
            let haystack = format!("{name} {target}").to_lowercase();
            if query.is_empty() || haystack.contains(&query) {
                rows.push_back((*source_index, host.clone()));
            }
        }
    }

    fn select_first(&self, widgets: &RemotePickerModelWidgets) {
        let count = self.rows.len();
        let empty = count == 0;
        widgets.empty_state.set_visible(empty);
        widgets.list_scroll.set_visible(!empty);
        widgets.count_label.set_label(&match count {
            0 => "0 hosts".to_string(),
            1 => "1 host".to_string(),
            n => format!("{n} hosts"),
        });
        widgets
            .list_box
            .select_row(widgets.list_box.row_at_index(0).as_ref());
        widgets
            .list_scroll
            .vadjustment()
            .set_value(widgets.list_scroll.vadjustment().lower());
    }
}

fn scroll_row_into_view(
    scroll: &gtk::ScrolledWindow,
    list_box: &gtk::ListBox,
    row: &gtk::ListBoxRow,
) {
    let Some(bounds) = row.compute_bounds(list_box) else {
        return;
    };
    let adj = scroll.vadjustment();
    let top = f64::from(bounds.y());
    let bottom = f64::from(bounds.y() + bounds.height());
    let view_top = adj.value();
    let view_bottom = view_top + adj.page_size();
    if top < view_top {
        adj.set_value(top);
    } else if bottom > view_bottom {
        adj.set_value((bottom - adj.page_size()).max(adj.lower()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_profile_row_disables_implicit_pango_markup() {
        let source = include_str!("remote_picker.rs");
        let row = source
            .split("root = adw::ActionRow {")
            .nth(1)
            .unwrap()
            .split("fn init_model(")
            .next()
            .unwrap();
        assert!(row.contains("set_use_markup: false"));
    }

    fn host(name: &str) -> RemoteHost {
        RemoteHost {
            name: name.into(),
            host: format!("{name}.example.com"),
            user: None,
            docker: false,
            deploy_artifact: None,
            remote_shell: "jsh".into(),
            session: None,
            ssh_args: Vec::new(),
            login_shell: true,
            multiplex: true,
            deploy: jterm_core::jsh_remote::Deploy::Off,
        }
    }

    #[test]
    fn picker_captures_filtered_source_identity_and_allows_reorder() {
        let a = host("a");
        let b = host("b");
        let captured = captured_picker_host(&[(4, a.clone())], 4).unwrap();
        assert_eq!(captured, a);
        assert!(captured_picker_host(&[(4, a.clone())], 0).is_none());
        assert_eq!(resolve_picked_profile(&[b, a.clone()], &captured), Ok(a));
    }

    #[test]
    fn picker_rejects_replacement_removal_edits_and_ambiguity() {
        let expected = host("a");
        let mut edited = expected.clone();
        edited.ssh_args = vec!["-p".into(), "2222".into()];
        for current in [
            vec![host("b")],
            vec![],
            vec![edited],
            vec![expected.clone(), expected.clone()],
        ] {
            assert!(resolve_picked_profile(&current, &expected).is_err());
        }
    }
    #[test]
    fn menu_snapshot_reorders_without_retargeting_and_rejects_changed_profiles() {
        let expected = host("chosen");
        let captured = captured_menu_profiles(&[expected.clone(), host("other")]).remove(0);
        assert_eq!(
            captured.resolve(&[host("other"), expected.clone()]),
            Ok(expected.clone())
        );
        let mut edited = expected.clone();
        edited.ssh_args = vec!["-p".into(), "2222".into()];
        for current in [
            vec![host("replacement")],
            vec![],
            vec![edited],
            vec![expected.clone(), expected.clone()],
        ] {
            assert!(captured.resolve(&current).is_err());
        }
    }

    #[test]
    fn captured_profile_debug_never_formats_profile_fields_and_menu_cap_is_unchanged() {
        let mut synthetic = host("synthetic-private-name");
        synthetic.ssh_args = vec!["synthetic-sensitive-argument".into()];
        let captured = CapturedRemoteProfile::new(synthetic);
        assert_eq!(format!("{captured:?}"), "CapturedRemoteProfile(..)");
        assert_eq!(
            format!("{:?}", RemotePickerOutput::Connect(Box::new(captured))),
            "Connect(CapturedRemoteProfile(..))"
        );
        let many = vec![host("bounded"); usize::from(u8::MAX) + 1];
        assert_eq!(captured_menu_profiles(&many).len(), usize::from(u8::MAX));
    }

    #[test]
    fn menu_snapshot_routing_never_falls_back_to_a_current_index() {
        let tabs = include_str!("../tab_strip.rs");
        let menu = tabs
            .split("fn show_context_menu(")
            .nth(1)
            .unwrap()
            .split("fn menu_button")
            .next()
            .unwrap();
        assert!(menu.contains("TabRowOutput::ConnectRemote(Box::new(expected.clone()))"));
        assert!(!menu.contains("ConnectRemote(index)"));
        let startup = include_str!("../startup_ui.rs");
        assert!(startup.contains(
            "TabRowOutput::ConnectRemote(profile) => AppMsg::ConnectPickedRemote(profile)"
        ));
        let action = include_str!("../action_ops.rs");
        let picked = action
            .split("pub(crate) fn connect_picked_remote(")
            .nth(1)
            .unwrap()
            .split("pub(crate) fn set_font_scale_all")
            .next()
            .unwrap();
        assert!(picked.contains("expected.resolve(&self.config.borrow().remote_hosts)"));
        assert!(picked.contains("if self.safe_mode"));
        assert!(!picked.contains("checked_remote_host("));
    }
}
