//! Shared choice lists for the member and team settings dialogs.
use super::*;
use crate::i18n::UiLanguage;
use crate::teams::TeamCli;

/// Keep button focus, hover and press handling intact for all Teams choices.
pub(super) fn selectable_chip(id: impl Into<SharedString>, selected: bool) -> Button {
    let id = id.into();
    let button = Button::new(id.clone()).xsmall().border_1();
    if selected {
        button.primary().child(div().debug_selector(move || format!("{id}-checked")).child("✓"))
    } else {
        button.outline()
    }
}

pub(super) fn selectable_row(label: String, selected: bool, cx: &App) -> gpui::Div {
    let theme = cx.theme();
    h_flex()
        .w_full()
        .gap_1()
        .px_2()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(if selected { theme.primary } else { theme.border })
        .when(selected, |row| row.bg(theme.primary).text_color(theme.primary_foreground).child("✓"))
        .when(!selected, |row| row.hover(|row| row.bg(theme.secondary)))
        .child(div().flex_1().truncate().child(label))
}

pub(super) type Choices = Vec<(String, String)>;

pub(super) fn roles(language: UiLanguage) -> Choices {
    [
        Message::WorkspaceTeamsRoleDevelopment,
        Message::WorkspaceTeamsRoleTesting,
        Message::WorkspaceTeamsRoleProductLead,
        Message::WorkspaceTeamsRoleDesigner,
        Message::WorkspaceTeamsRoleArchitect,
    ]
    .into_iter()
    .map(|id| {
        let role = language.text(id);
        (role.to_owned(), role.to_owned())
    })
    .collect()
}

pub(super) fn clis(catalog: &[TeamCli]) -> Choices {
    let mut choices = Choices::new();
    for cli in catalog {
        let id = cli.id.trim();
        if !id.is_empty() && !choices.iter().any(|(key, _)| key.eq_ignore_ascii_case(id)) {
            choices.push((id.to_owned(), id.to_owned()));
        }
    }
    if choices.is_empty() {
        choices
            .extend(["agy", "pi", "codex", "claude", "qodercli"].map(|id| (id.into(), id.into())));
    }
    choices
}

pub(super) fn models(catalog: &[TeamCli], cli: &str, language: UiLanguage) -> Choices {
    let mut choices = vec![(
        "default".to_owned(),
        language.text(Message::WorkspaceTeamsParamsDefaultModel).to_owned(),
    )];
    if let Some(entry) =
        catalog.iter().find(|entry| entry.id.trim().eq_ignore_ascii_case(cli.trim()))
    {
        for model in &entry.models {
            let id = model.trim();
            if !id.is_empty() && !choices.iter().any(|(key, _)| key == id) {
                choices.push((id.to_owned(), id.to_owned()));
            }
        }
    }
    choices
}

/// The input owns the submitted value. Only a change of CLI invalidates the model draft.
pub(super) fn picker(
    id: String,
    input: &Entity<InputState>,
    choices: Choices,
    model_to_reset: Option<&Entity<InputState>>,
    editable: bool,
    cx: &App,
) -> gpui::AnyElement {
    let input = input.clone();
    let model_to_reset = model_to_reset.cloned();
    let current = input.read(cx).value();
    let label = choices
        .iter()
        .find(|(value, _)| value.as_str() == &*current)
        .map(|(_, label)| label.clone())
        .unwrap_or_else(|| current.to_string());
    let chosen = choices.iter().any(|(value, _)| value.as_str() == &*current);
    let picker_id = id.clone();
    selectable_chip(id.clone(), chosen)
        .small()
        .debug_selector(move || id.clone())
        .dropdown_caret(true)
        .when(!editable, |button| button.w_full().label(label))
        .disabled(choices.is_empty())
        .dropdown_menu(move |menu, _, _| {
            let mut menu = menu.scrollable(true).max_h(px(280.0));
            for (value, label) in &choices {
                let value = value.clone();
                let input = input.clone();
                let model = model_to_reset.clone();
                let selected = value.as_str() == &*current;
                let selector = format!("{picker_id}-option-{value}");
                let label = label.clone();
                menu = menu.item(
                    PopupMenuItem::element(move |_, cx| {
                        let selector = selector.clone();
                        selectable_row(label.clone(), selected, cx)
                            .debug_selector(move || selector.clone())
                    })
                    .on_click(move |_, window, cx| {
                        if &*input.read(cx).value() != value.as_str() {
                            input
                                .update(cx, |state, cx| state.set_value(value.clone(), window, cx));
                            if let Some(model) = &model {
                                model
                                    .update(cx, |state, cx| state.set_value("default", window, cx));
                            }
                            window.refresh();
                        }
                    }),
                );
            }
            menu
        })
        .into_any_element()
}
