//! Host inventory with VM power icons and row-scoped context actions.
use super::{
    actions::{vm_menu, VmAction},
    App,
};
use eframe::egui;
use vcenter::VmSummary;

#[derive(Default)]
struct NameQuery {
    parts: Vec<String>,
}
impl NameQuery {
    fn new(text: &str) -> Self {
        Self {
            parts: text.split_whitespace().map(str::to_lowercase).collect(),
        }
    }
    fn active(&self) -> bool {
        !self.parts.is_empty()
    }
    fn matches(&self, name: &str) -> bool {
        let name = name.to_lowercase();
        self.parts.iter().all(|part| name.contains(part))
    }
}

#[derive(Clone)]
struct VmDrag {
    host: String,
    vm: String,
}

#[derive(Clone)]
struct VmPress {
    origin: egui::Pos2,
    source: Option<VmDrag>,
}

struct VmHit {
    drag: VmDrag,
    rect: egui::Rect,
    layer: egui::LayerId,
}

struct GroupHit {
    host: String,
    group: Option<u64>,
    rect: egui::Rect,
    layer: egui::LayerId,
}

const VM_PRESS_ID: &str = "vm_group_press";

#[derive(Clone, Default)]
struct GroupEditor {
    host: String,
    group: Option<u64>,
    name: String,
    error: String,
}

#[derive(Clone)]
enum GroupAction {
    Expand(String, u64, bool),
    Delete(String, u64),
    Move(String, String, Option<u64>),
}

fn persist_group_change(
    app: &mut App,
    change: impl FnOnce(&mut crate::config::Config) -> Result<(), String>,
) {
    let mut candidate = app.config.clone();
    let result = change(&mut candidate).and_then(|()| candidate.save(&app.config_path));
    match result {
        Ok(()) => app.config = candidate,
        Err(error) => app.status = format!("Local VM groups were not saved: {error}"),
    }
}

fn drop_target(
    ui: &egui::Ui,
    response: &egui::Response,
    host: &str,
    group: Option<u64>,
    targets: &mut Vec<GroupHit>,
) {
    if let Some(payload) = response.dnd_hover_payload::<VmDrag>() {
        if payload.host.eq_ignore_ascii_case(host) {
            ui.painter().rect_stroke(
                response.rect,
                2.0,
                egui::Stroke::new(1.0, ui.visuals().selection.stroke.color),
                egui::StrokeKind::Inside,
            );
        }
    }
    targets.push(GroupHit {
        host: host.into(),
        group,
        rect: response.rect.intersect(ui.clip_rect()),
        layer: response.layer_id,
    });
}

fn vm_at(ctx: &egui::Context, sources: &[VmHit], pos: egui::Pos2) -> Option<VmDrag> {
    sources
        .iter()
        .find(|hit| hit.rect.contains(pos) && ctx.layer_id_at(pos) == Some(hit.layer))
        .map(|hit| hit.drag.clone())
}

fn resolve_group_drop(
    ctx: &egui::Context,
    press: VmPress,
    released_at: egui::Pos2,
    sources: &[VmHit],
    targets: &[GroupHit],
) -> Option<GroupAction> {
    let click_distance = ctx.options(|options| options.input_options.max_click_dist);
    if press.origin.distance(released_at) <= click_distance {
        return None;
    }
    let source = press.source.or_else(|| vm_at(ctx, sources, press.origin))?;
    let target = targets.iter().find(|hit| {
        hit.rect.contains(released_at) && ctx.layer_id_at(released_at) == Some(hit.layer)
    })?;
    if source.host.eq_ignore_ascii_case(&target.host) {
        Some(GroupAction::Move(
            target.host.clone(),
            source.vm,
            target.group,
        ))
    } else {
        None
    }
}

fn inventory_vm(
    app: &App,
    ui: &mut egui::Ui,
    host: &str,
    vm: &VmSummary,
    selected_vm: &mut Option<(String, String)>,
    chosen: &mut Option<(String, String, String, VmAction)>,
    sources: &mut Vec<VmHit>,
) {
    let selected = app
        .selected_vm
        .as_ref()
        .is_some_and(|(h, v)| h == host && v == &vm.id);
    let response = vm_row(ui, &vm.name, &vm.power_state, selected);
    response.dnd_set_drag_payload(VmDrag {
        host: host.into(),
        vm: vm.id.clone(),
    });
    sources.push(VmHit {
        drag: VmDrag {
            host: host.into(),
            vm: vm.id.clone(),
        },
        rect: response.rect.intersect(ui.clip_rect()),
        layer: response.layer_id,
    });
    if response.clicked() || response.secondary_clicked() {
        *selected_vm = Some((host.into(), vm.id.clone()));
    }
    if response.double_clicked() && !response.dragged() && vm.power_state == "POWERED_ON" {
        *chosen = Some((host.into(), vm.id.clone(), vm.name.clone(), VmAction::Open));
    }
    response.context_menu(|ui| {
        if let Some(action) = vm_menu(app, ui, host, &vm.id) {
            *chosen = Some((host.into(), vm.id.clone(), vm.name.clone(), action));
        }
    });
}

pub struct Sidebar;
impl Sidebar {
    pub fn editing_group(ctx: &egui::Context) -> bool {
        ctx.data(|data| {
            data.get_temp::<GroupEditor>(egui::Id::unique("vm_group_editor"))
                .is_some()
        })
    }

    pub fn panel(app: &mut App, ui: &mut egui::Ui) {
        if app.config.show_sidebar {
            let sidebar = egui::Panel::left("sidebar")
                .resizable(true)
                .default_size(app.config.sidebar_width)
                .size_range(180.0..=600.0)
                .show(ui, |ui| Self::show(app, ui));
            app.config.sidebar_width = sidebar.response.rect.width().clamp(180.0, 600.0);
        } else {
            egui::Panel::left("inventory_collapsed")
                .resizable(false)
                .exact_size(30.0)
                .show(ui, |ui| {
                    if chevron(ui, false).clicked() {
                        app.config.show_sidebar = true;
                    }
                });
        }
    }
    pub fn show(app: &mut App, ui: &mut egui::Ui) {
        // Egui does not start a drag when press and release arrive in one frame.
        // Keep the ordered primary-button events until the whole inventory is laid out.
        let gesture_id = egui::Id::unique(VM_PRESS_ID);
        let mut pending = ui.ctx().data(|data| data.get_temp::<VmPress>(gesture_id));
        let mut released = None;
        let blocked = app.show_connect
            || app.show_preferences
            || app.settings.is_some()
            || Self::editing_group(ui.ctx())
            || !ui
                .ctx()
                .memory(|mem| mem.is_above_modal_layer(ui.layer_id()));
        if blocked {
            pending = None;
        } else {
            ui.input(|input| {
                for event in &input.events {
                    match event {
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed: true,
                            ..
                        } => {
                            pending = Some(VmPress {
                                origin: *pos,
                                source: None,
                            });
                        }
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed: false,
                            ..
                        } => {
                            released = pending.take().map(|press| (press, *pos));
                        }
                        egui::Event::PointerGone => {
                            pending = None;
                            released = None;
                        }
                        _ => {}
                    }
                }
            });
        }
        ui.horizontal(|ui| {
            ui.strong("Inventory");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if chevron(ui, true).clicked() {
                    app.config.show_sidebar = false;
                }
                if ui
                    .small_button("+")
                    .on_hover_text("New connection")
                    .clicked()
                {
                    app.prepare_connection("");
                }
            });
        });
        ui.separator();
        let search = egui::Frame::new()
            .fill(ui.visuals().extreme_bg_color)
            .corner_radius(3.0)
            .inner_margin(4.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut app.inventory_search)
                            .id(egui::Id::unique("inventory-search"))
                            .hint_text("Search clients")
                            .frame(egui::Frame::NONE)
                            .desired_width((ui.available_width() - 27.0).max(32.0)),
                    );
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
                    let center = rect.center() - egui::vec2(2.0, 2.0);
                    let stroke = egui::Stroke::new(1.5, ui.visuals().text_color());
                    ui.painter().circle_stroke(center, 4.5, stroke);
                    ui.painter().line_segment(
                        [center + egui::vec2(3.0, 3.0), center + egui::vec2(7.0, 7.0)],
                        stroke,
                    );
                    response
                })
                .inner
            })
            .inner;
        if search.has_focus() {
            for tab in &mut app.tabs {
                tab.console.release_input();
            }
        }
        if search.changed() {
            pending = None;
            released = None;
        }
        let query = NameQuery::new(&app.inventory_search);
        ui.add_space(4.0);
        let mut chosen = None;
        let mut guest_action = None;
        let mut new_server = false;
        let mut matching_clients = 0;
        let mut host_action = None;
        let mut selected_vm = None;
        let mut group_action = None;
        let mut sources = Vec::new();
        let mut targets = Vec::new();
        let editor_id = egui::Id::unique("vm_group_editor");
        let mut editor = ui
            .ctx()
            .data_mut(|data| data.get_temp::<GroupEditor>(editor_id));
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for host in &app.hosts {
                    let matches = app.vms.get(host).map_or(0, |vms| {
                        vms.iter().filter(|vm| query.matches(&vm.name)).count()
                    });
                    if query.active() && matches == 0 {
                        continue;
                    }
                    matching_clients += matches;
                    let connected = app.logged_in.contains(host);
                    let mut heading = egui::CollapsingHeader::new(host).default_open(true);
                    if query.active() {
                        heading = heading.id_salt(("search-host", host)).open(Some(true));
                    }
                    let header = heading.show(ui, |ui| {
                        let groups: Vec<_> = app.config.groups_for(host).cloned().collect();
                        let vms = app.vms.get(host);
                        for group in &groups {
                            if query.active()
                                && !vms.is_some_and(|vms| {
                                    vms.iter().any(|vm| {
                                        query.matches(&vm.name) && group.members.contains(&vm.id)
                                    })
                                })
                            {
                                continue;
                            }
                            let arrow = if group.expanded || query.active() {
                                "▾"
                            } else {
                                "▸"
                            };
                            let response = ui.add_sized(
                                [ui.available_width(), 24.0],
                                egui::Button::new((
                                    format!("{arrow}  {}", group.name),
                                    egui::Atom::grow(),
                                ))
                                .frame(false),
                            );
                            drop_target(ui, &response, host, Some(group.id), &mut targets);
                            if response.clicked() && !response.dragged() && !query.active() {
                                group_action = Some(GroupAction::Expand(
                                    host.clone(),
                                    group.id,
                                    !group.expanded,
                                ));
                            }
                            response.context_menu(|ui| {
                                if ui.button("Rename group").clicked() {
                                    editor = Some(GroupEditor {
                                        host: host.clone(),
                                        group: Some(group.id),
                                        name: group.name.clone(),
                                        error: String::new(),
                                    });
                                    ui.close();
                                }
                                if ui.button("Delete group").clicked() {
                                    group_action =
                                        Some(GroupAction::Delete(host.clone(), group.id));
                                    ui.close();
                                }
                            });
                            if group.expanded || query.active() {
                                ui.indent(("vm-group", group.id), |ui| {
                                    if let Some(vms) = vms {
                                        for vm in vms.iter().filter(|vm| {
                                            query.matches(&vm.name)
                                                && group.members.iter().any(|id| id == &vm.id)
                                        }) {
                                            inventory_vm(
                                                app,
                                                ui,
                                                host,
                                                vm,
                                                &mut selected_vm,
                                                &mut chosen,
                                                &mut sources,
                                            );
                                        }
                                    }
                                });
                            }
                        }
                        if !query.active()
                            || vms.is_some_and(|vms| {
                                vms.iter().any(|vm| {
                                    query.matches(&vm.name)
                                        && app.config.group_for_vm(host, &vm.id).is_none()
                                })
                            })
                        {
                            let ungrouped = ui.add_sized(
                                [ui.available_width(), 22.0],
                                egui::Button::new((
                                    "Ungrouped virtual machines",
                                    egui::Atom::grow(),
                                ))
                                .frame(false),
                            );
                            drop_target(ui, &ungrouped, host, None, &mut targets);
                        }
                        if let Some(vms) = vms {
                            for vm in vms.iter().filter(|vm| {
                                query.matches(&vm.name)
                                    && app.config.group_for_vm(host, &vm.id).is_none()
                            }) {
                                inventory_vm(
                                    app,
                                    ui,
                                    host,
                                    vm,
                                    &mut selected_vm,
                                    &mut chosen,
                                    &mut sources,
                                );
                            }
                        } else {
                            ui.weak(if connected {
                                "Loading inventory…"
                            } else {
                                "Disconnected"
                            });
                        }
                    });
                    header
                        .header_response
                        .on_hover_text(if connected {
                            "Connected — right-click for connection actions"
                        } else {
                            "Disconnected — right-click to reconnect"
                        })
                        .context_menu(|ui| {
                            if ui.button("Create local group…").clicked() {
                                editor = Some(GroupEditor {
                                    host: host.clone(),
                                    ..Default::default()
                                });
                                ui.close();
                            }
                            if ui.button("Refresh inventory").clicked() {
                                host_action = Some((host.clone(), 0));
                                ui.close();
                            }
                            if ui.button("Reconnect").clicked() {
                                host_action = Some((host.clone(), 1));
                                ui.close();
                            }
                            if ui.button("Sign in as…").clicked() {
                                host_action = Some((host.clone(), 2));
                                ui.close();
                            }
                            if ui
                                .add_enabled(connected, egui::Button::new("Disconnect"))
                                .clicked()
                            {
                                host_action = Some((host.clone(), 3));
                                ui.close();
                            }
                        });
                }
                let servers: Vec<_> = app
                    .config
                    .guest_profiles
                    .iter()
                    .filter(|p| {
                        p.scope == crate::guest_profiles::ProfileScope::Standalone
                            && query.matches(&p.name)
                    })
                    .cloned()
                    .collect();
                matching_clients += servers.len();
                if !servers.is_empty() || !query.active() {
                    let mut heading =
                        egui::CollapsingHeader::new("Standalone servers").default_open(true);
                    if query.active() {
                        heading = heading.id_salt("search-standalone").open(Some(true));
                    }
                    heading.show(ui, |ui| {
                        for profile in servers {
                            let selected = app
                                .active_tab
                                .and_then(|i| app.tabs.get(i))
                                .is_some_and(|tab| {
                                    tab.console
                                        .guest_profile
                                        .as_ref()
                                        .is_some_and(|p| p.id == profile.id)
                                });
                            let response = ui.selectable_label(
                                selected,
                                format!("{} · {}", profile.name, profile.protocol.label()),
                            );
                            if response.double_clicked() {
                                guest_action = Some((profile.clone(), false));
                            }
                            response.context_menu(|ui| {
                                if ui.button("Open connection").clicked() {
                                    guest_action = Some((profile.clone(), false));
                                    ui.close();
                                }
                                if ui.button("Edit connection…").clicked() {
                                    guest_action = Some((profile.clone(), true));
                                    ui.close();
                                }
                            });
                        }
                        if !query.active() && ui.small_button("New SSH/RDP connection…").clicked()
                        {
                            new_server = true;
                        }
                    });
                }
                if query.active() && matching_clients == 0 {
                    ui.weak("No matching clients");
                }
            });
        if let Some(mut draft) = editor {
            let mut open = true;
            let mut save = false;
            egui::Window::new(if draft.group.is_some() {
                "Rename local group"
            } else {
                "Create local group"
            })
            .id(editor_id)
            .open(&mut open)
            .collapsible(false)
            .show(ui.ctx(), |ui| {
                ui.label(format!("vCenter: {}", draft.host));
                ui.text_edit_singleline(&mut draft.name);
                if !draft.error.is_empty() {
                    ui.colored_label(egui::Color32::LIGHT_RED, &draft.error);
                }
                save = ui.button("Save").clicked();
            });
            if save {
                let mut candidate = app.config.clone();
                let result = match draft.group {
                    Some(id) => candidate.rename_group(&draft.host, id, &draft.name),
                    None => candidate.create_group(&draft.host, &draft.name).map(|_| ()),
                }
                .and_then(|()| candidate.save(&app.config_path));
                match result {
                    Ok(()) => {
                        app.config = candidate;
                        app.status = "Local VM group saved".into();
                        open = false;
                    }
                    Err(error) => {
                        draft.error = error.clone();
                        app.status = error;
                    }
                }
            }
            ui.ctx().data_mut(|data| {
                if open {
                    data.insert_temp(editor_id, draft);
                } else {
                    data.remove_temp::<GroupEditor>(editor_id);
                }
            });
        }
        if !blocked {
            // Source rows can render after an upward drop target, so resolve both hits here.
            if let Some(ref mut press) = pending {
                if press.source.is_none() {
                    press.source = vm_at(ui.ctx(), &sources, press.origin);
                }
            }
            if let Some((press, released_at)) = released {
                if let Some(action) =
                    resolve_group_drop(ui.ctx(), press, released_at, &sources, &targets)
                {
                    group_action = Some(action);
                }
            }
        }
        ui.ctx().data_mut(|data| {
            if let Some(press) = pending.filter(|press| press.source.is_some()) {
                data.insert_temp(gesture_id, press);
            } else {
                data.remove::<VmPress>(gesture_id);
            }
        });
        if let Some(action) = group_action {
            persist_group_change(app, |config| match action {
                GroupAction::Expand(host, id, expanded) => {
                    config.set_group_expanded(&host, id, expanded)
                }
                GroupAction::Delete(host, id) => config.delete_group(&host, id),
                GroupAction::Move(host, vm, group) => config.move_vm_to_group(&host, &vm, group),
            });
        }
        if let Some(selected) = selected_vm {
            app.selected_vm = Some(selected);
        }
        if let Some((host, vm, name, action)) = chosen {
            app.apply_vm_action(&host, &vm, &name, action);
        }
        if let Some((host, action)) = host_action {
            match action {
                0 => app.refresh_inventory(&host, true),
                1 => app.reconnect_host(&host),
                2 => app.prepare_connection(&host),
                _ => app.disconnect_host(&host),
            }
        }
        if new_server {
            app.open_standalone_connections();
        }
        if let Some((profile, edit)) = guest_action {
            if edit {
                app.edit_guest_profile("", "", &profile.name, profile.id);
            } else {
                app.open_saved_guest(profile);
            }
        }
    }
}

pub fn chevron(ui: &mut egui::Ui, collapse: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(22.0, 24.0), egui::Sense::click());
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, 2.0, ui.visuals().widgets.hovered.bg_fill);
    }
    let c = rect.center();
    let direction = if collapse { -1.0 } else { 1.0 };
    ui.painter().add(egui::Shape::line(
        vec![
            c + egui::vec2(-direction * 2.0, -5.0),
            c + egui::vec2(direction * 3.0, 0.0),
            c + egui::vec2(-direction * 2.0, 5.0),
        ],
        egui::Stroke::new(1.5, ui.visuals().text_color()),
    ));
    response.on_hover_text(if collapse {
        "Collapse inventory"
    } else {
        "Expand inventory"
    })
}

fn vm_row(ui: &mut egui::Ui, name: &str, state: &str, selected: bool) -> egui::Response {
    let height = ui.spacing().interact_size.y.max(24.0);
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::click_and_drag(),
    );
    // The row is painted by hand, so screen readers get its name from here.
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::TreeItem, true, selected, name));
    if selected || response.hovered() {
        ui.painter().rect_filled(
            rect,
            0.0,
            if selected {
                ui.visuals().selection.bg_fill
            } else {
                ui.visuals().widgets.hovered.bg_fill
            },
        );
    }
    let icon = egui::Rect::from_min_size(rect.min + egui::vec2(3.0, 5.0), egui::vec2(13.0, 10.0));
    let stroke = egui::Stroke::new(1.0, ui.visuals().text_color());
    ui.painter().rect_stroke(
        icon.translate(egui::vec2(3.0, -3.0)),
        0.0,
        stroke,
        egui::StrokeKind::Inside,
    );
    ui.painter().rect_filled(icon, 0.0, ui.visuals().panel_fill);
    ui.painter()
        .rect_stroke(icon, 0.0, stroke, egui::StrokeKind::Inside);
    let pos = icon.right_bottom() + egui::vec2(-1.0, -2.0);
    let color = match state {
        "POWERED_ON" => egui::Color32::from_rgb(104, 200, 89),
        "SUSPENDED" => egui::Color32::from_rgb(240, 186, 70),
        _ => egui::Color32::from_gray(135),
    };
    match state {
        "POWERED_ON" => {
            ui.painter().add(egui::Shape::convex_polygon(
                vec![
                    pos + egui::vec2(0.0, -5.0),
                    pos + egui::vec2(0.0, 3.0),
                    pos + egui::vec2(6.0, -1.0),
                ],
                color,
                egui::Stroke::NONE,
            ));
        }
        "SUSPENDED" => {
            for x in [0.0, 4.0] {
                ui.painter().rect_filled(
                    egui::Rect::from_min_size(pos + egui::vec2(x, -4.0), egui::vec2(2.0, 7.0)),
                    0.0,
                    color,
                );
            }
        }
        _ => {
            ui.painter().rect_filled(
                egui::Rect::from_min_size(pos + egui::vec2(0.0, -3.0), egui::vec2(5.0, 5.0)),
                0.0,
                color,
            );
        }
    }
    ui.painter().with_clip_rect(rect).text(
        rect.left_center() + egui::vec2(28.0, 0.0),
        egui::Align2::LEFT_CENTER,
        name,
        egui::FontId::proportional(14.0),
        ui.visuals().hyperlink_color,
    );
    response.on_hover_text(format!(
        "{name}\n{}\nDouble-click to open console; right-click for actions",
        match state {
            "POWERED_ON" => "Powered on",
            "POWERED_OFF" => "Powered off",
            "SUSPENDED" => "Suspended",
            _ => "Power state unknown",
        }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_name_search_matches_all_terms_and_restores_collapsed_groups() {
        for (query, first, second) in [
            ("WEB", true, true),
            ("labweb", true, true),
            ("01", true, true),
            ("SVR", false, true),
            ("01 WEB", true, true),
            ("WEB SVR", false, true),
            ("WEB 02", false, false),
            (" \t ", true, true),
        ] {
            let filter = NameQuery::new(query);
            assert_eq!(filter.matches("LABWEBADM01"), first, "{query}");
            assert_eq!(filter.matches("LABWEBSVR01"), second, "{query}");
        }
        let mut config = crate::config::Config {
            audio_enabled: false,
            remember_passwords: false,
            ..Default::default()
        };
        let group = config.create_group("host-a", "Development").unwrap();
        config
            .move_vm_to_group("host-a", "vm-1", Some(group))
            .unwrap();
        config.set_group_expanded("host-a", group, false).unwrap();
        let before = config.vm_groups.clone();
        let mut app = App::from_config(config, None);
        app.hosts = vec!["host-a".into(), "host-b".into()];
        let vm = |id: &str, name: &str| VmSummary {
            id: id.into(),
            name: name.into(),
            power_state: "POWERED_OFF".into(),
            cpu_count: None,
            memory_size_mib: None,
            guest_os: None,
        };
        app.vms.insert(
            "host-a".into(),
            vec![vm("vm-1", "LABWEBADM01"), vm("vm-2", "LABWEBSVR01")],
        );
        app.vms.insert("host-b".into(), vec![vm("vm-3", "Other")]);
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let render = |app: &mut App, events| {
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(500., 700.),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| Sidebar::show(app, ui),
            );
            let texts: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                    _ => None,
                })
                .collect();
            output.drop_without_applying_deltas();
            texts
        };
        render(&mut app, vec![]);
        ctx.memory_mut(|memory| memory.request_focus(egui::Id::unique("inventory-search")));
        let text = render(&mut app, vec![egui::Event::Text("WEB".into())]);
        assert_eq!(app.inventory_search, "WEB");
        assert!(text.iter().any(|t| t == "LABWEBADM01") && text.iter().any(|t| t == "LABWEBSVR01"));
        assert!(!text.iter().any(|t| t == "host-b"));
        app.inventory_search = "WEB SVR".into();
        let text = render(&mut app, vec![]);
        assert!(!text.iter().any(|t| t == "LABWEBADM01"));
        assert!(text.iter().any(|t| t == "LABWEBSVR01"));
        app.inventory_search.clear();
        render(&mut app, vec![]);
        let text = render(&mut app, vec![]);
        assert!(!text.iter().any(|t| t == "LABWEBADM01"));
        assert!(text.iter().any(|t| t == "host-b"));
        assert_eq!(app.config.vm_groups, before);
    }

    #[derive(Clone, Copy)]
    enum Gesture {
        Held,
        CoalescedRelease,
        AllInOne,
        Clicks(u8),
        PointerGone,
        ModalOpened,
    }

    #[test]
    fn full_sidebar_moves_ungrouped_vm_into_earlier_group_on_upward_drag() {
        assert!(full_sidebar_gesture(false, Gesture::Held));
    }

    #[test]
    fn full_sidebar_moves_vm_on_coalesced_release_in_either_direction() {
        let upward = full_sidebar_gesture(false, Gesture::CoalescedRelease);
        let downward = full_sidebar_gesture(true, Gesture::CoalescedRelease);
        assert!(upward, "upward drop");
        assert!(downward, "downward drop");
    }

    #[test]
    fn full_sidebar_click_and_double_click_do_not_move_vm() {
        assert!(
            full_sidebar_gesture(false, Gesture::Clicks(1)),
            "single click"
        );
        assert!(
            full_sidebar_gesture(false, Gesture::Clicks(2)),
            "double click"
        );
    }

    #[test]
    fn full_sidebar_moves_vm_when_press_move_release_share_one_frame() {
        assert!(
            full_sidebar_gesture(false, Gesture::AllInOne),
            "upward drop"
        );
        assert!(
            full_sidebar_gesture(true, Gesture::AllInOne),
            "downward drop"
        );
    }

    #[test]
    fn full_sidebar_cancels_pointer_gone_and_modal_gestures() {
        assert!(full_sidebar_gesture(false, Gesture::PointerGone));
        assert!(full_sidebar_gesture(false, Gesture::ModalOpened));
    }

    fn full_sidebar_gesture(grouped_initially: bool, gesture: Gesture) -> bool {
        let mut config = crate::config::Config::default();
        let group_id = config.create_group("host.test", "Development").unwrap();
        if grouped_initially {
            config
                .move_vm_to_group("host.test", "vm-1", Some(group_id))
                .unwrap();
        }
        let temp = tempfile::tempdir().unwrap();
        let mut app = App::from_config(config, Some(temp.path().join("config.toml")));
        app.hosts.push("host.test".into());
        app.vms.insert(
            "host.test".into(),
            vec![VmSummary {
                id: "vm-1".into(),
                name: "Linux-Dev".into(),
                power_state: if matches!(gesture, Gesture::Clicks(_)) {
                    "POWERED_OFF"
                } else {
                    "POWERED_ON"
                }
                .into(),
                cpu_count: None,
                memory_size_mib: None,
                guest_os: None,
            }],
        );
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(500.0, 400.0));
        let render = |app: &mut App, events| {
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| Sidebar::show(app, ui),
            );
            let texts: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some((
                        text.galley.text().to_owned(),
                        text.pos + text.galley.size() / 2.0,
                    )),
                    _ => None,
                })
                .collect();
            output.drop_without_applying_deltas();
            texts
        };
        let texts = render(&mut app, vec![]);
        let from = texts
            .iter()
            .find(|(label, _)| label == "Linux-Dev")
            .unwrap()
            .1;
        let to = texts
            .iter()
            .find(|(label, _)| {
                if grouped_initially {
                    label == "Ungrouped virtual machines"
                } else {
                    label.contains("Development")
                }
            })
            .unwrap()
            .1;
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        if matches!(gesture, Gesture::AllInOne) {
            render(
                &mut app,
                vec![
                    egui::Event::PointerMoved(from),
                    button(from, true),
                    egui::Event::PointerMoved(to),
                    button(to, false),
                ],
            );
        } else {
            render(
                &mut app,
                vec![egui::Event::PointerMoved(from), button(from, true)],
            );
            match gesture {
                Gesture::Clicks(count) => {
                    render(&mut app, vec![button(from, false)]);
                    if count == 2 {
                        render(&mut app, vec![button(from, true)]);
                        render(&mut app, vec![button(from, false)]);
                    }
                }
                Gesture::CoalescedRelease => {
                    render(
                        &mut app,
                        vec![egui::Event::PointerMoved(to), button(to, false)],
                    );
                }
                Gesture::PointerGone => {
                    render(&mut app, vec![egui::Event::PointerGone]);
                    render(
                        &mut app,
                        vec![egui::Event::PointerMoved(to), button(to, false)],
                    );
                }
                Gesture::ModalOpened => {
                    app.show_connect = true;
                    render(
                        &mut app,
                        vec![egui::Event::PointerMoved(to), button(to, false)],
                    );
                }
                Gesture::Held => {
                    render(
                        &mut app,
                        vec![egui::Event::PointerMoved(from + egui::vec2(20.0, 0.0))],
                    );
                    assert!(egui::DragAndDrop::has_payload_of_type::<VmDrag>(&ctx));
                    render(&mut app, vec![egui::Event::PointerMoved(to)]);
                    render(&mut app, vec![button(to, false)]);
                }
                Gesture::AllInOne => unreachable!(),
            }
        }
        app.config.group_for_vm("host.test", "vm-1")
            == match (grouped_initially, gesture) {
                (false, Gesture::Clicks(_) | Gesture::PointerGone | Gesture::ModalOpened) => None,
                (true, Gesture::Clicks(_) | Gesture::PointerGone | Gesture::ModalOpened) => {
                    Some(group_id)
                }
                (false, _) => Some(group_id),
                (true, _) => None,
            }
    }

    fn resolved_drop_on_host(source_host: &str, target_host: &str) -> Option<GroupAction> {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(500.0, 300.0));
        let mut target = None;
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                let response = ui.button("Local group");
                target = Some(GroupHit {
                    host: target_host.into(),
                    group: Some(7),
                    rect: response.rect,
                    layer: response.layer_id,
                });
            },
        )
        .drop_without_applying_deltas();
        let target = target.unwrap();
        let released_at = target.rect.center();
        resolve_group_drop(
            &ctx,
            VmPress {
                origin: released_at + egui::vec2(0.0, 40.0),
                source: Some(VmDrag {
                    host: source_host.into(),
                    vm: "vm-1".into(),
                }),
            },
            released_at,
            &[],
            &[target],
        )
    }

    #[test]
    fn resolved_drop_accepts_same_host_and_rejects_cross_host() {
        assert!(
            matches!(resolved_drop_on_host("a.test", "A.TEST"), Some(GroupAction::Move(host, vm, Some(7))) if host == "A.TEST" && vm == "vm-1")
        );
        assert!(resolved_drop_on_host("a.test", "b.test").is_none());
    }

    #[test]
    fn failed_group_save_keeps_runtime_state_and_surfaces_error() {
        let mut app = App::from_config(crate::config::Config::default(), None);
        persist_group_change(&mut app, |config| {
            config.create_group("host.test", "Local")?;
            Ok(())
        });
        assert!(app.config.vm_groups.is_empty());
        assert!(app.status.contains("not saved"));
    }
}
