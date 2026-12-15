//! Keep the commit draft and selection across redraws.

use gpui::{App, AppContext as _, Entity, Window};
use gpui_component::input::InputState;

use crate::gpui_shell::config::ui_language;
use crate::i18n::Message;

pub(in crate::gpui_shell::workspace) struct CommitInput {
    pub(in crate::gpui_shell::workspace) input: Entity<InputState>,
}

#[cfg(all(test, feature = "gpui-test-support"))]
mod tests {
    use super::*;
    use gpui::{Element as _, IntoElement as _, Render, RenderOnce as _, div};
    use gpui_component::{ElementExt as _, input::Input};
    use std::sync::{Arc, Mutex};

    struct CommitInputProbe {
        commit: CommitInput,
        placeholder: Arc<Mutex<Option<String>>>,
    }

    impl Render for CommitInputProbe {
        fn render(
            &mut self,
            _window: &mut Window,
            _cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            let input = self.commit.input.clone();
            let placeholder = self.placeholder.clone();
            div().on_prepaint(move |_, window, cx| {
                let element = Input::new(&input).render(window, cx).into_element();
                let mut node = gpui::accesskit::Node::new(gpui::accesskit::Role::TextInput);
                element.write_a11y_info(&mut node);
                *placeholder.lock().unwrap() = node.placeholder().map(str::to_owned);
            })
        }
    }

    #[gpui::test]
    fn commit_placeholder_keeps_the_draft_across_settings_initialization(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        let placeholder = Arc::new(Mutex::new(None));
        let captured = placeholder.clone();
        let (probe, cx) = cx.add_window_view(|window, cx| CommitInputProbe {
            commit: CommitInput::new(window, cx),
            placeholder,
        });
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert_eq!(captured.lock().unwrap().as_deref(), Some("提交信息…"));
        let input = probe.read_with(cx, |probe, _| probe.commit.input.clone());
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                input.set_value("fix: 保留 draft", window, cx);
                input.set_selected_range(0..3, cx);
            });
        });
        let original_id = input.entity_id();
        let original_cursor = input.read_with(cx, |input, _| input.cursor_position());
        let original_selection = input.read_with(cx, |input, _| input.selected_value());
        assert_eq!(original_selection, "fix");
        {
            cx.update(|window, cx| {
                let settings =
                    crate::gpui_shell::config::Settings::load(pebrel_settings::ThemeName::Nord);
                cx.set_global(settings);
                probe.update(cx, |_, cx| cx.notify());
                let _ = window.draw(cx);
            });
            assert_eq!(captured.lock().unwrap().as_deref(), Some("提交信息…"));
            assert_eq!(probe.read_with(cx, |probe, _| probe.commit.input.entity_id()), original_id);
            assert_eq!(input.read_with(cx, |input, _| input.value()), "fix: 保留 draft");
            assert_eq!(input.read_with(cx, |input, _| input.cursor_position()), original_cursor);
            assert_eq!(input.read_with(cx, |input, _| input.selected_value()), original_selection);
        }
    }
}

impl CommitInput {
    pub(in crate::gpui_shell::workspace) fn new(window: &mut Window, cx: &mut App) -> Self {
        let language = ui_language(cx);
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(language.text(Message::VcsCommitPlaceholder))
        });
        Self { input }
    }


}

impl super::NebulaWorkspace {
    /// 提交按钮/Enter：读 GPUI 输入框的消息直达共享模型（git 提交暂存区、
    /// svn 提交工作副本），成功入队后清空输入。
    pub(in crate::gpui_shell::workspace) fn submit_vcs_commit(
        &mut self,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) {
        let message = self.git_commit_input.input.read(cx).value().trim().to_string();
        if message.is_empty() {
            return;
        }
        self.side_panel.vcs_commit_message(&message);
        self.git_commit_input.input.update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }
}
