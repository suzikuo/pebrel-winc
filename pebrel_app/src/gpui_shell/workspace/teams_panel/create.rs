//! The Teams drawer owns this form and drops it when the drawer closes.

use super::*;
use crate::teams::{
    InitProjectOptions, InitProjectResult, TeamMemberOverride, TeamTemplateCatalog,
    TeamTemplateMember,
};
use gpui_component::IndexPath;
use gpui_component::checkbox::Checkbox;
use gpui_component::select::{Select, SelectEvent, SelectItem, SelectState};

pub(super) struct CreateTeamPanel {
    form: Entity<CreateTeamForm>,
    _subscription: Subscription,
}

impl TeamsPanel {
    pub(super) fn create_team_button(&self, id: &'static str, cx: &mut Context<Self>) -> Button {
        let language = crate::gpui_shell::config::ui_language(cx);
        let label = if self.wide_chat {
            language.text(Message::WorkspaceTeamsWorkspaceCreate)
        } else if id == "teams-create-empty" { "在当前目录快速建队" } else { "快速建队" };
        Button::new(id)
            .small()
            .ghost()
            .icon(IconName::Plus)
            .label(label)
            .debug_selector(move || id.to_owned())
            .disabled(!self.online || self.endpoint.is_none() || self.create_team.is_some())
            .on_click(cx.listener(|panel, _, window, cx| panel.open_create_team(window, cx)))
    }

    pub(super) fn compact_create_team_button(&self, cx: &mut Context<Self>) -> Button {
        let label = crate::gpui_shell::config::ui_language(cx)
            .text(Message::WorkspaceTeamsWorkspaceCreate);
        Button::new("teams-create-header")
            .small()
            .ghost()
            .icon(IconName::Plus)
            .tooltip(label)
            .aria_label(label)
            .debug_selector(|| "teams-create-header".to_owned())
            .disabled(!self.online || self.endpoint.is_none() || self.create_team.is_some())
            .on_click(cx.listener(|panel, _, window, cx| panel.open_create_team(window, cx)))
    }

    pub(super) fn render_create_team(&self) -> Option<gpui::AnyElement> {
        self.create_team.as_ref().map(|state| state.form.clone().into_any_element())
    }

    fn open_create_team(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(endpoint) =
            self.endpoint.clone().filter(|_| self.online && self.create_team.is_none())
        else {
            return;
        };
        let root =
            self.cwd.as_deref().map(|path| path.to_string_lossy().into_owned()).unwrap_or_default();
        let group = initial_group(&root, self.active_group.as_deref());
        let pane_id = self.active_pane_id;
        let form = cx.new(|cx| CreateTeamForm::new(endpoint, root, group, pane_id, window, cx));
        let subscription = cx.subscribe(&form, |panel, _, event, cx| {
            panel.create_team = None;
            if let FormEvent::Created(result) = event {
                panel.show_created_team(result, cx);
            }
            cx.notify();
        });
        form.update(cx, |form, cx| form.root.update(cx, |input, cx| input.focus(window, cx)));
        self.close_command_center();
        self.workspace_team_list_open = false;
        self.create_team = Some(CreateTeamPanel { form, _subscription: subscription });
        cx.notify();
    }

    fn show_created_team(&mut self, result: &InitProjectResult, cx: &mut Context<Self>) {
        let project = &result.project;
        self.data.all_projects.retain(|p| p.id != project.id);
        self.data.all_projects.push(project.clone());
        self.data.sort_projects();
        self.segment = Segment::Overview;
        self.resolve_pending = false;
        self.show_project(project.id.clone(), cx);
        match &result.start {
            Some(start) if start.ok => {
                self.enter_team_chat();
                self.feedback_success(Message::WorkspaceTeamsStarted, cx);
            },
            Some(start) => {
                let language = crate::gpui_shell::config::ui_language(cx);
                let detail = language.format(
                    Message::WorkspaceTeamsCreateStartFailed,
                    &[("error", &start.failure_detail())],
                );
                self.feedback_error(FeedbackSource::Control, detail);
            },
            None if result.team_initialized => {
                self.feedback_success(Message::WorkspaceTeamsCreateSucceeded, cx)
            },
            None => self.feedback_success(Message::WorkspaceTeamsCreateRegistered, cx),
        }
    }
}

fn initial_group(root: &str, active_group: Option<&str>) -> String {
    active_group
        .filter(|group| !group.trim().is_empty())
        .or_else(|| {
            root.split(['/', '\\']).rev().find(|part| !part.is_empty() && !part.ends_with(':'))
        })
        .unwrap_or_default()
        .to_owned()
}

fn coordinator_for_root(root: &str, initial_root: &str, pane: Option<i64>) -> Option<i64> {
    // An edited folder may belong to a different project or runtime.
    pane.filter(|_| !initial_root.is_empty() && root == initial_root)
}

#[derive(Clone)]
struct TemplateChoice {
    id: String,
    label: SharedString,
}

impl SelectItem for TemplateChoice {
    type Value = String;

    fn title(&self) -> SharedString {
        self.label.clone()
    }
    fn value(&self) -> &String {
        &self.id
    }
}

type Choice = Entity<SelectState<Vec<SharedString>>>;

struct SeatEditor {
    preset: TeamTemplateMember,
    cli: Choice,
    model: Choice,
    on_leave: bool,
    _subscription: Subscription,
}

impl SeatEditor {
    fn override_for(&self, cx: &App) -> Option<TeamMemberOverride> {
        let cli = self.cli.read(cx).selected_value()?.as_str();
        let model = self.model.read(cx).selected_value()?.as_str();
        let changed_cli = cli != self.preset.cli;
        let changed_model = model != self.preset.model.as_deref().unwrap_or("default");
        (changed_cli || changed_model || self.on_leave != self.preset.on_leave).then(|| {
            TeamMemberOverride {
                id: self.preset.id.clone(),
                cli: changed_cli.then(|| cli.to_owned()),
                model: (changed_cli || changed_model).then(|| model.to_owned()),
                on_leave: self.on_leave,
            }
        })
    }
}

enum FormEvent {
    Cancel,
    Created(InitProjectResult),
}

struct CreateTeamForm {
    endpoint: HubEndpoint,
    initial_root: String,
    initial_pane: Option<i64>,
    root: Entity<InputState>,
    group: Entity<InputState>,
    template: Entity<SelectState<Vec<TemplateChoice>>>,
    catalog: Option<TeamTemplateCatalog>,
    seats: Vec<SeatEditor>,
    expanded: bool,
    error: Option<String>,
    loading: bool,
    submitting: bool,
    task: Option<Task<()>>,
    _subscriptions: [Subscription; 2],
}

impl gpui::EventEmitter<FormEvent> for CreateTeamForm {}

impl CreateTeamForm {
    fn new(
        endpoint: HubEndpoint,
        initial_root: String,
        group: String,
        initial_pane: Option<i64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let root = cx.new(|cx| {
            let mut input = InputState::new(window, cx);
            input.set_value(initial_root.clone(), window, cx);
            input
        });
        let group = cx.new(|cx| {
            let mut input = InputState::new(window, cx);
            input.set_value(group, window, cx);
            input
        });
        let template =
            cx.new(|cx| SelectState::new(Vec::<TemplateChoice>::new(), None, window, cx));
        let root_observer = cx.observe(&root, |_, _, cx| cx.notify());
        let templates = cx.subscribe_in(&template, window, |form, _, event, window, cx| {
            if let SelectEvent::Confirm(Some(id)) = event {
                form.select_template(id, window, cx);
            }
        });
        let mut form = Self {
            endpoint,
            initial_root,
            initial_pane,
            root,
            group,
            template,
            catalog: None,
            seats: Vec::new(),
            expanded: false,
            error: None,
            loading: false,
            submitting: false,
            task: None,
            _subscriptions: [root_observer, templates],
        };
        form.load_catalog(window, cx);
        form
    }

    fn load_catalog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.loading = true;
        self.error = None;
        let endpoint = self.endpoint.clone();
        let task = cx
            .background_executor()
            .spawn(async move { HubClient::new(endpoint).team_templates() });
        self.task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.loading = false;
                match result {
                    Ok(catalog)
                        if catalog.templates.iter().any(|t| t.id == catalog.default_template) =>
                    {
                        let choices = catalog
                            .templates
                            .iter()
                            .map(|template| TemplateChoice {
                                id: template.id.clone(),
                                label: format!("{} · {}", template.name, template.id).into(),
                            })
                            .collect();
                        let id = catalog.default_template.clone();
                        this.template.update(cx, |select, cx| {
                            select.set_items(choices, window, cx);
                            select.set_selected_value(&id, window, cx);
                        });
                        this.catalog = Some(catalog);
                        this.select_template(&id, window, cx);
                    },
                    Ok(_) => {
                        let language = crate::gpui_shell::config::ui_language(cx);
                        this.error = Some(
                            language.text(Message::WorkspaceTeamsCreateInvalidCatalog).to_owned(),
                        );
                    },
                    Err(error) => this.error = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn select_template(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(catalog) = &self.catalog else { return };
        let Some(template) = catalog.templates.iter().find(|t| t.id == id) else { return };
        self.seats = template
            .members
            .iter()
            .map(|preset| {
                let (clis, selected_cli) =
                    choices(catalog.clis.iter().map(|cli| cli.id.as_str()), &preset.cli);
                let cli = cx.new(|cx| SelectState::new(clis, Some(selected_cli), window, cx));
                let preferred = preset.model.as_deref().unwrap_or("default");
                let (models, selected_model) = model_choices(catalog, &preset.cli, preferred);
                let model = cx.new(|cx| {
                    SelectState::new(models, Some(selected_model), window, cx).searchable(true)
                });
                let model_field = model.clone();
                let subscription =
                    cx.subscribe_in(&cli, window, move |form, _, event, window, cx| {
                        if let (Some(catalog), SelectEvent::Confirm(Some(cli))) =
                            (&form.catalog, event)
                        {
                            let (models, selected) =
                                model_choices(catalog, cli.as_str(), "default");
                            model_field.update(cx, |select, cx| {
                                select.set_items(models, window, cx);
                                select.set_selected_index(Some(selected), window, cx);
                            });
                            cx.notify();
                        }
                    });
                SeatEditor {
                    preset: preset.clone(),
                    cli,
                    model,
                    on_leave: preset.on_leave,
                    _subscription: subscription,
                }
            })
            .collect();
        cx.notify();
    }

    fn submit(&mut self, start_now: bool, cx: &mut Context<Self>) {
        let root = self.root.read(cx).value().trim().to_owned();
        let Some(template) = self.template.read(cx).selected_value().cloned() else { return };
        if self.submitting || root.is_empty() {
            return;
        }
        let group = self.group.read(cx).value().trim().to_owned();
        let options = InitProjectOptions {
            coordinator_pane_id: start_now
                .then(|| coordinator_for_root(&root, &self.initial_root, self.initial_pane))
                .flatten(),
            root,
            group: (!group.is_empty()).then_some(group),
            template,
            members: self.seats.iter().filter_map(|seat| seat.override_for(cx)).collect(),
            start_now,
        };
        let endpoint = self.endpoint.clone();
        self.submitting = true;
        self.error = None;
        let task = cx
            .background_executor()
            .spawn(async move { HubClient::new(endpoint).init_project(&options) });
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.submitting = false;
                match result {
                    Ok(result) => cx.emit(FormEvent::Created(result)),
                    Err(error) => this.error = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

fn choices<'a>(
    values: impl Iterator<Item = &'a str>,
    selected: &str,
) -> (Vec<SharedString>, IndexPath) {
    let mut items = values.map(SharedString::from).collect::<Vec<_>>();
    let index = items.iter().position(|item| item.as_str() == selected).unwrap_or_else(|| {
        items.push(selected.to_owned().into());
        items.len() - 1
    });
    (items, IndexPath::default().row(index))
}

fn model_choices(
    catalog: &TeamTemplateCatalog,
    cli: &str,
    selected: &str,
) -> (Vec<SharedString>, IndexPath) {
    choices(
        catalog
            .clis
            .iter()
            .filter(|entry| entry.id == cli)
            .flat_map(|entry| entry.models.iter().map(String::as_str)),
        selected,
    )
}

impl Render for CreateTeamForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let muted = cx.theme().muted_foreground;
        let danger = cx.theme().danger;
        let root = self.root.read(cx).value();
        let root = root.trim();
        let title = language.text(Message::WorkspaceTeamsCreateTitle);
        let path_label = language.text(Message::WorkspaceTeamsCreateRoot);
        let group_label = language.text(Message::WorkspaceTeamsCreateGroup);
        let template_label = language.text(Message::WorkspaceTeamsCreateTemplate);
        let mut content = v_flex()
            .id("team-create-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_2()
            .px_2()
            .child(div().font_semibold().child(title))
            .child(div().text_xs().child(path_label))
            .child(
                Input::new(&self.root)
                    .w_full()
                    .small()
                    .accessibility_id("team-create-root")
                    .disabled(self.submitting),
            );
        if !root.is_empty() {
            let wsl = is_wsl_unc(root)
                || (cfg!(windows) && root.starts_with('/') && !root.starts_with("//"));
            let runtime = if wsl {
                Message::WorkspaceTeamsCreateRuntimeWsl
            } else {
                Message::WorkspaceTeamsCreateRuntimeLocal
            };
            content =
                content.child(div().text_xs().text_color(muted).child(language.text(runtime)));
        }
        content = content.child(div().text_xs().child(group_label)).child(
            Input::new(&self.group)
                .w_full()
                .small()
                .accessibility_id("team-create-group")
                .disabled(self.submitting),
        );
        if self.catalog.is_some() {
            content = content
                .child(div().text_xs().child(template_label))
                .child(Select::new(&self.template).w_full().small().disabled(self.submitting))
                .child(
                    Button::new("team-create-edit-roles")
                        .small()
                        .ghost()
                        .selected(self.expanded)
                        .label(language.text(Message::WorkspaceTeamsCreateEditRoles))
                        .debug_selector(|| "team-create-edit-roles".to_owned())
                        .disabled(self.submitting)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.expanded = !this.expanded;
                            cx.notify();
                        })),
                );
            for (index, seat) in self.seats.iter().enumerate() {
                let role_id = seat.preset.id.clone();
                let mut row = v_flex().gap_1().py_1().child(
                    div().text_sm().child(format!("{} · {}", seat.preset.role, seat.preset.id)),
                );
                if self.expanded {
                    row = row
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(language.text(Message::WorkspaceTeamsCreateCli)),
                        )
                        .child(Select::new(&seat.cli).w_full().small().disabled(self.submitting))
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(language.text(Message::WorkspaceTeamsCreateModel)),
                        )
                        .child(Select::new(&seat.model).w_full().small().disabled(self.submitting))
                        .child(
                            Checkbox::new(SharedString::from(format!(
                                "team-create-leave-{role_id}"
                            )))
                            .checked(seat.on_leave)
                            .disabled(self.submitting)
                            .label(language.text(Message::WorkspaceTeamsCreateOnLeave))
                            .on_click(cx.listener(
                                move |this, checked: &bool, _, cx| {
                                    if let Some(seat) = this.seats.get_mut(index) {
                                        seat.on_leave = *checked;
                                    }
                                    cx.notify();
                                },
                            )),
                        );
                } else {
                    let cli = seat.cli.read(cx).selected_value().cloned().unwrap_or_default();
                    let model = seat.model.read(cx).selected_value().cloned().unwrap_or_default();
                    row = row
                        .child(div().text_xs().text_color(muted).child(format!("{cli} · {model}")));
                }
                content = content.child(row);
            }
        }
        if self.loading || self.submitting {
            let message = if self.submitting {
                Message::WorkspaceTeamsCreateSubmitting
            } else {
                Message::CommonLoading
            };
            content =
                content.child(div().text_sm().text_color(muted).child(language.text(message)));
        }
        if let Some(error) = &self.error {
            content = content.child(div().text_sm().text_color(danger).child(error.clone()));
            if !self.loading && self.catalog.is_none() {
                content = content.child(
                    Button::new("team-create-retry")
                        .small()
                        .label(language.text(Message::WorkspaceTeamsRefresh))
                        .on_click(cx.listener(|this, _, window, cx| this.load_catalog(window, cx))),
                );
            }
        }
        let disabled = self.submitting || self.loading || self.seats.is_empty() || root.is_empty();
        let actions = h_flex()
            .flex_wrap()
            .gap_1()
            .px_2()
            .pb_2()
            .child(
                Button::new("team-create-cancel")
                    .small()
                    .ghost()
                    .label(language.text(Message::CommonCancel))
                    .disabled(self.submitting)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(FormEvent::Cancel))),
            )
            .child(
                Button::new("team-create-submit")
                    .small()
                    .label(language.text(Message::WorkspaceTeamsCreateOnly))
                    .debug_selector(|| "team-create-submit".to_owned())
                    .disabled(disabled)
                    .on_click(cx.listener(|this, _, _, cx| this.submit(false, cx))),
            )
            .child(
                Button::new("team-create-submit-start")
                    .small()
                    .primary()
                    .label(language.text(Message::WorkspaceTeamsCreateAndStart))
                    .debug_selector(|| "team-create-submit-start".to_owned())
                    .disabled(disabled)
                    .on_click(cx.listener(|this, _, _, cx| this.submit(true, cx))),
            );
        v_flex()
            .id("teams-create-form")
            .debug_selector(|| "teams-create-form".to_owned())
            .min_h_0()
            .flex_1()
            .gap_2()
            .child(content)
            .child(actions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_team_prefills_group_for_both_path_forms_and_binds_only_the_original_pane() {
        let guest = r"\\wsl.localhost\Ubuntu\home\me\app";
        assert_eq!(initial_group(r"F:\projects\app", None), "app");
        assert_eq!(initial_group(guest, None), "app");
        assert_eq!(initial_group(guest, Some("Work")), "Work");
        assert_eq!(coordinator_for_root(guest, guest, Some(17)), Some(17));
        assert_eq!(coordinator_for_root(r"F:\projects\app", guest, Some(17)), None);
    }
}
