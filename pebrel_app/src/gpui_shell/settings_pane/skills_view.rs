//! Skills settings page rendering: hub card, skill rows, row actions and
//! inline sync feedback. All disk/network work is owned by `skills.rs`.

use super::skills::{sort_skills, sync_key, SyncFeedback};
use super::*;
use crate::i18n::Message;
use crate::skills::{SkillCli, SkillSummary};

impl SettingsPane {
    pub(super) fn section_skills(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        self.ensure_skills_loaded(cx);
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let danger = theme.danger;
        let mut page = v_flex()
            .debug_selector(|| "skills-page".to_owned())
            .w_full()
            .max_w(px(880.0))
            .gap(px(16.0));

        page = page.child(
            v_flex()
                .debug_selector(|| "skills-hub".to_owned())
                .gap_1()
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .w(px(7.0))
                                .h(px(7.0))
                                .rounded_full()
                                .bg(if self.skills.hub_online { theme.success } else { muted }),
                        )
                        .child(div().font_weight(gpui::FontWeight::MEDIUM).child(
                            language.text(if self.skills.hub_online {
                                Message::CommonConnected
                            } else {
                                Message::MobileOffline
                            }),
                        ))
                        .child(div().flex_1())
                        .child(
                            Button::new("skills-hub-refresh")
                                .ghost()
                                .small()
                                .label(language.text(Message::CommonRefresh))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.refresh_skills_hub(cx)
                                })),
                        )
                        .when_some(self.skills.hub_url.clone(), |row, url| {
                            let open = url.clone();
                            row.child(
                                Button::new("skills-hub-console")
                                    .ghost()
                                    .small()
                                    .label(language.text(Message::SettingsSkillsHubOpenConsole))
                                    .on_click(move |_, _, cx| cx.open_url(&open)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(format!("{}: {}", language.text(Message::SettingsSkillsHubUrl), url)),
                            )
                        }),
                )
                .when(!self.skills.hub_online, |card| {
                    card.child(div().text_xs().text_color(muted).child(
                        language.text(Message::SettingsSkillsHubHint),
                    ))
                }),
        );

        if self.skills.loading && self.skills.skills.is_empty() {
            return page.child(
                div()
                    .debug_selector(|| "skills-loading".to_owned())
                    .text_color(muted)
                    .child(language.text(Message::SettingsSkillsLoading)),
            );
        }
        if let Some(error) = &self.skills.error {
            page = page.child(
                div()
                    .debug_selector(|| "skills-error".to_owned())
                    .text_color(danger)
                    .child(language.format(
                        Message::SettingsSkillsFailed,
                        &[("error", error)],
                    )),
            );
        }
        if self.skills.skills.is_empty() {
            return page.child(
                div()
                    .debug_selector(|| "skills-empty".to_owned())
                    .text_color(muted)
                    .child(language.text(Message::SettingsSkillsEmpty)),
            );
        }

        let mut skills = self.skills.skills.clone();
        sort_skills(&mut skills);
        for skill in skills {
            page = page.child(self.skill_row(skill, cx));
        }
        page
    }

    fn skill_row(&self, skill: SkillSummary, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let (border, primary, muted) = {
            let theme = cx.theme();
            (theme.border, theme.primary, theme.muted_foreground)
        };
        let path = skill.path.clone();
        let id = skill.id.clone();
        let source = match skill.source {
            crate::skills::SkillSource::Agents => "Agents",
            crate::skills::SkillSource::Claude => language.text(Message::SettingsSkillsSourceClaude),
            crate::skills::SkillSource::Codex => language.text(Message::SettingsSkillsSourceCodex),
        };
        let mut actions = h_flex().gap_1();
        let open_md = path.clone();
        let selector = format!("skill-open-md-{id}");
        actions = actions.child(
            Button::new(SharedString::from(selector.clone()))
                .ghost()
                .debug_selector(move || selector)
                .small()
                .label(language.text(Message::SettingsSkillsOpenSkillMd))
                .on_click(cx.listener(move |_this, _, _, cx| {
                    cx.emit(SettingsPaneEvent::OpenDocument(open_md.clone()));
                })),
        );
        let folder = path
            .parent()
            .map(std::path::Path::to_path_buf)
            .unwrap_or_else(|| path.clone());
        let selector = format!("skill-open-folder-{id}");
        actions = actions.child(
            Button::new(SharedString::from(selector.clone()))
                .ghost()
                .debug_selector(move || selector)
                .small()
                .label(language.text(Message::SettingsSkillsOpenFolder))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Err(error) = crate::platform::file_manager::open(&folder) {
                        this.skills.error = Some(error.to_string());
                        cx.notify();
                    }
                })),
        );
        for (cli, root) in self.skills.targets.clone() {
            let key = sync_key(&skill.id, cli);
            let busy = self.skills.syncing.contains(&key);
            let cli_label = match cli {
                SkillCli::Claude => language.text(Message::SettingsSkillsSourceClaude),
                SkillCli::Codex => language.text(Message::SettingsSkillsSourceCodex),
            };
            let skill = skill.clone();
            let target_root = root.clone();
            let selector = format!("skill-sync-{}-{cli:?}", id);
            actions = actions
                .child(
                    Button::new(SharedString::from(selector.clone()))
                        .small()
                        .debug_selector(move || selector)
                        .disabled(busy)
                        .label(format!(
                            "{}: {cli_label}",
                            language.text(Message::SettingsSkillsSync)
                        ))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.sync_skill_to(skill.clone(), cli, target_root.clone(), cx)
                        })),
                )
                .when_some(self.skills.feedback_for(&key), |row, feedback| {
                    row.child(self.feedback_label(feedback, cx))
                });
        }

        v_flex()
            .debug_selector({
                let id = id.clone();
                move || format!("skill-row-{id}")
            })
            .gap_1()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(border)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().font_weight(gpui::FontWeight::MEDIUM).child(skill.name.clone()))
                    .when(skill.official, |row| {
                        row.child(
                            div()
                                .text_xs()
                                .px_1()
                                .rounded_sm()
                                .bg(primary.opacity(0.16))
                                .text_color(primary)
                                .child(language.text(Message::SettingsSkillsOfficial)),
                        )
                    })
                    .child(div().text_xs().text_color(muted).child(source.to_owned())),
            )
            .when(!skill.description.is_empty(), |row| {
                row.child(div().text_sm().text_color(muted).child(skill.description.clone()))
            })
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(skill.path.display().to_string()),
            )
            .child(actions)
            .into_any_element()
    }

    fn feedback_label(&self, feedback: &SyncFeedback, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let (text, color) = match feedback {
            SyncFeedback::Copied { target } => (
                language
                    .format(Message::SettingsSkillsSyncCopied, &[("target", target)])
                    .to_owned(),
                theme.success,
            ),
            SyncFeedback::Unchanged { target } => (
                language
                    .format(Message::SettingsSkillsSyncUnchanged, &[("target", target)])
                    .to_owned(),
                theme.muted_foreground,
            ),
            SyncFeedback::BackedUp { target, backup } => (
                language
                    .format(
                        Message::SettingsSkillsSyncBackedUp,
                        &[("target", target), ("backup", backup)],
                    )
                    .to_owned(),
                theme.warning,
            ),
            SyncFeedback::Failed(error) => (
                language
                    .format(Message::SettingsSkillsSyncFailed, &[("error", error)])
                    .to_owned(),
                theme.danger,
            ),
        };
        div()
            .debug_selector(|| "skill-sync-feedback".to_owned())
            .text_xs()
            .text_color(color)
            .child(text)
            .into_any_element()
    }
}
