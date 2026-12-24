//! Confirm sends that would wake a member with a large, idle session.

use super::*;
use chrono::{DateTime, Utc};
use gpui_component::{WindowExt as _, input::Input};

use chat_follow::{DraftKey, SavedDraft};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ColdStartPreference {
    enabled: bool,
    idle_minutes: u64,
    tokens: u64,
}

const ENABLED: &str = "teams_cold_start_enabled";
const IDLE: &str = "teams_cold_start_idle_minutes";
const TOKENS: &str = "teams_cold_start_tokens";

impl Default for ColdStartPreference {
    fn default() -> Self {
        Self { enabled: true, idle_minutes: 60, tokens: 50_000 }
    }
}

fn positive(value: &str) -> Option<u64> {
    value.trim().parse().ok().filter(|value| *value > 0)
}

impl ColdStartPreference {
    pub(super) fn load() -> Self {
        let raw = pebrel_settings::RawSettings::load();
        let defaults = Self::default();
        Self {
            enabled: raw.bool_on(ENABLED).unwrap_or(defaults.enabled),
            idle_minutes: raw.value(IDLE).and_then(positive).unwrap_or(defaults.idle_minutes),
            tokens: raw.value(TOKENS).and_then(positive).unwrap_or(defaults.tokens),
        }
    }

    fn persist(self) -> std::io::Result<()> {
        pebrel_settings::persist_keys(&[
            (ENABLED, self.enabled.to_string()),
            (IDLE, self.idle_minutes.to_string()),
            (TOKENS, self.tokens.to_string()),
        ])
    }
}

pub(super) struct ColdStartSettings {
    enabled: Entity<bool>,
    idle: Entity<InputState>,
    tokens: Entity<InputState>,
}

impl ColdStartSettings {
    pub(super) fn new(value: ColdStartPreference, window: &mut Window, cx: &mut Context<TeamsPanel>) -> Self {
        Self {
            enabled: cx.new(|_| value.enabled),
            idle: cx.new(|cx| InputState::new(window, cx).default_value(value.idle_minutes.to_string())),
            tokens: cx.new(|cx| InputState::new(window, cx).default_value(value.tokens.to_string())),
        }
    }

    pub(super) fn render(&self, owner: gpui::WeakEntity<TeamsPanel>, cx: &mut App) -> impl IntoElement + use<> {
        let enabled = *self.enabled.read(cx);
        let enabled_input = self.enabled.clone();
        let idle = self.idle.clone();
        let tokens = self.tokens.clone();
        let state = self.enabled.clone();
        v_flex().gap_1()
            .child(div().text_sm().child("唤醒大上下文前确认"))
            .child(selectors::selectable_chip("teams-cold-start-toggle", enabled)
                .label(if enabled { "已开启" } else { "已关闭" })
                .debug_selector(|| "teams-cold-start-toggle".into())
                .on_click(move |_, window, cx| {
                    enabled_input.update(cx, |value, cx| { *value = !*value; cx.notify(); });
                    window.refresh();
                }))
            .child(h_flex().gap_2().flex_wrap()
                .child(v_flex().gap_1().child("闲置分钟数").child(div().w(px(112.)).child(Input::new(&self.idle))))
                .child(v_flex().gap_1().child("上下文 Token 数").child(div().w(px(112.)).child(Input::new(&self.tokens)))))
            .child(Button::new("teams-cold-start-save").small().outline().label("保存确认设置")
                .debug_selector(|| "teams-cold-start-save".into())
                .on_click(move |_, window, cx| {
                    let value = positive(&idle.read(cx).value()).zip(positive(&tokens.read(cx).value()))
                        .map(|(idle_minutes, tokens)| ColdStartPreference { enabled: *state.read(cx), idle_minutes, tokens });
                    if let Some(owner) = owner.upgrade() {
                        owner.update(cx, |panel, cx| {
                            panel.settings_feedback = Some(match value {
                                None => (false, "分钟数和 Token 数必须为正整数".into()),
                                Some(value) => match value.persist() {
                                    Ok(()) => {
                                        panel.cold_start_preference = value;
                                        (true, "已保存确认设置".into())
                                    }
                                    Err(error) => (false, error.to_string()),
                                },
                            });
                            cx.notify();
                        });
                    }
                    window.refresh();
                }))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ColdRecipient {
    pub(super) id: String,
    name: String,
    idle_minutes: u64,
    tokens: u64,
}

fn cold_recipients<'a>(
    members: impl Iterator<Item = &'a Member>,
    mentioned: &[String],
    target: Option<&str>,
    preference: ColdStartPreference,
    now: DateTime<Utc>,
) -> Vec<ColdRecipient> {
    if !preference.enabled {
        return Vec::new();
    }
    let broadcast = mentioned.iter().any(|member| member == "all");
    members.filter_map(|member| {
        let addressed = broadcast || mentioned.contains(&member.id)
            || (mentioned.is_empty() && target == Some(member.id.as_str()));
        if !addressed || member.auto_ttl_reset || member.on_leave
            || matches!(member.state.as_str(), "offline" | "stopped" | "exited")
        {
            return None;
        }
        let active = DateTime::parse_from_rfc3339(member.last_session_active_at.as_deref()?).ok()?;
        let idle_minutes = u64::try_from(now.signed_duration_since(active).num_minutes()).ok()?;
        let tokens = member.last_input_tokens?;
        (idle_minutes >= preference.idle_minutes && tokens >= preference.tokens).then(|| ColdRecipient {
            id: member.id.clone(), name: format::member_name(member), idle_minutes, tokens,
        })
    }).collect()
}

pub(super) type ResetChatSession = Arc<dyn Fn(Option<HubEndpoint>, &str, &str) -> Result<(), String> + Send + Sync>;

pub(super) fn reset_chat_session(endpoint: Option<HubEndpoint>, project: &str, member: &str) -> Result<(), String> {
    endpoint.map(HubClient::new).unwrap_or_else(fetch::default_hub_client)
        .reset_session(project, member).map_err(|error| error.to_string())
}

impl TeamsPanel {
    pub(super) fn cold_chat_recipients(&self, thread: &str, body: &str) -> Vec<ColdRecipient> {
        // Routing recognizes team-wide handles before intersecting with channel membership.
        let mut mentioned = chat_mentions::mention_tokens(body, &self.data.members, true);
        mentioned.retain(|id| id != "approver");
        let target = self.data.threads.iter().find(|item| item.id == thread)
            .and_then(|item| item.default_target_id.as_deref());
        cold_recipients(self.chat_targets(), &mentioned, target, self.cold_start_preference, Utc::now())
    }

    pub(super) fn confirm_cold_send(
        &self,
        key: DraftKey,
        draft: SavedDraft,
        joint: bool,
        recipients: Vec<ColdRecipient>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let generation = self.generation;
        let owner = cx.entity().downgrade();
        let scroll = gpui::ScrollHandle::new();
        let members: Vec<String> = recipients.iter().map(|recipient| recipient.id.clone()).collect();
        crate::gpui_shell::prelude::open_dialog(window, cx, move |dialog, window, cx| {
            let mut content = v_flex().w_full().gap_2()
                .debug_selector(|| "teams-cold-start-dialog".into())
                .child("以下收件人的会话已闲置，且仍含有较大的上下文。");
            for recipient in &recipients {
                let id = recipient.id.clone();
                content = content.child(div().debug_selector(move || format!("teams-cold-start-member-{id}"))
                    .child(format!("{} · 闲置 {} 分钟 · {} Token", recipient.name, recipient.idle_minutes, recipient.tokens)));
            }
            let footer = DialogFooter::new().child(div().flex_1()).child(
                Button::new("teams-cold-start-cancel").label("取消")
                    .debug_selector(|| "teams-cold-start-cancel".into())
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            );
            let mut actions = footer;
            for (id, label, reset) in [
                ("teams-cold-start-send", "直接发送", false),
                ("teams-cold-start-reset-send", "重置并发送", true),
            ] {
                let button = Button::new(id).label(label).debug_selector(move || id.into());
                let button = if reset { button.primary() } else { button.outline() };
                let owner = owner.clone();
                let key = key.clone();
                let draft = draft.clone();
                let targets = if reset { members.clone() } else { Vec::new() };
                actions = actions.child(button.on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    if let Some(owner) = owner.upgrade() {
                        owner.update(cx, |panel, cx| {
                            if panel.generation == generation && panel.draft_key().as_ref() == Some(&key)
                                && panel.draft_snapshot(cx) == draft
                            {
                                panel.send_prepared_chat(key.clone(), draft.clone(), joint, targets.clone(), window, cx);
                            }
                        });
                    }
                }));
            }
            teams_dialog(dialog, window, cx, 350., &scroll, content)
                .title("发送前确认")
                .overlay_closable(false)
                .on_ok(|_, _, _| false)
                .footer(actions)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cold_start_requires_recipient_age_and_tokens_without_auto_reset() {
        let now = "2026-12-24T14:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let cold = Member {
            id: "dev".into(), state: "idle".into(), last_input_tokens: Some(50_000),
            last_session_active_at: Some("2026-12-24T13:00:00Z".into()), ..Default::default()
        };
        let members = [
            cold.clone(),
            Member { id: "qa".into(), ..cold.clone() },
            Member { id: "auto".into(), auto_ttl_reset: true, ..cold.clone() },
            Member { id: "small".into(), last_input_tokens: Some(49_999), ..cold.clone() },
            Member { id: "recent".into(), last_session_active_at: Some("2026-12-24T13:00:01Z".into()), ..cold },
        ];
        let ids = |mentioned: &[String], target, preference| {
            cold_recipients(members.iter(), mentioned, target, preference, now)
                .into_iter().map(|recipient| recipient.id).collect::<Vec<_>>()
        };
        let preference = ColdStartPreference::default();
        assert_eq!(ids(&["all".into()], None, preference), ["dev", "qa"]);
        assert_eq!(ids(&[], Some("qa"), preference), ["qa"]);
        assert!(ids(&["auto".into()], Some("dev"), preference).is_empty());
        assert!(ids(&["all".into()], None, ColdStartPreference { enabled: false, ..preference }).is_empty());
    }
}
