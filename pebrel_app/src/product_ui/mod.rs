//! GPUI 正式产品复用的 UI/终端领域模型。
//!
//! GPUI 消费的终端、配置和导航数据契约。模型源文件位于 `shared_ui/`，不依赖
//! legacy shell 的 OpenGL renderer；此处保留稳定的产品 facade，供 GPUI 复用。

#[path = "../shared_ui/background_color_model.rs"]
mod background_color_model;
#[path = "../shared_ui/color.rs"]
pub mod color;
#[path = "../shared_ui/command_completion.rs"]
mod command_completion;
#[path = "../shared_ui/command_palette.rs"]
pub(crate) mod command_palette;
#[path = "../shared_ui/content.rs"]
pub(crate) mod content;
#[path = "../shared_ui/context_menu_model.rs"]
pub(crate) mod context_menu;
#[path = "../shared_ui/document_model.rs"]
mod document_model;
#[path = "../shared_ui/file_dialog.rs"]
pub(crate) mod file_dialog;
#[path = "../shared_ui/file_operations.rs"]
mod file_operations;
#[path = "../shared_ui/hint.rs"]
pub(crate) mod hint;
#[path = "../shared_ui/image_viewer.rs"]
pub mod image_viewer;
#[path = "../shared_ui/input_state.rs"]
mod input_state;
#[path = "../shared_ui/keymap.rs"]
pub(crate) mod keymap;
#[path = "../shared_ui/network_proxy_model.rs"]
mod network_proxy_model;
#[path = "../shared_ui/program_identity.rs"]
mod program_identity;
#[path = "../shared_ui/side_panel/mod.rs"]
pub(crate) mod side_panel;
#[path = "../shared_ui/size_info.rs"]
mod size_info;
#[path = "../shared_ui/ssh_connect.rs"]
pub(crate) mod ssh_connect;
#[path = "../shared_ui/ssh_ui.rs"]
mod ssh_ui;
#[path = "../shared_ui/state.rs"]
pub(crate) mod state;
#[path = "../shared_ui/suggest_engine.rs"]
pub(crate) mod suggest_engine;
#[path = "../shared_ui/terminal_color.rs"]
pub(crate) mod terminal_color;
#[path = "../shared_ui/terminal_math.rs"]
pub(crate) mod terminal_math;
#[path = "../shared_ui/text_input.rs"]
mod text_input;
#[path = "../shared_ui/text_path_model.rs"]
mod text_path_model;
#[path = "../shared_ui/toast_kind.rs"]
mod toast_kind;
pub mod ui;

pub use crate::i18n::{LanguagePreference, UiLanguage};
pub use program_identity::AiLogo;
pub use size_info::SizeInfo;
pub(crate) use ssh_ui::merge_ssh_hosts;
pub use ssh_ui::{
    auth_sections, join_destination_port, join_destination_user, push_private_key,
    split_destination_port, split_destination_user,
};
pub use state::{
    AcceptKey, AiSessionIdentity, CompletionStyle, NebulaCompletionItem, NebulaCompletionKind,
    NebulaConfirm, NebulaInlineImage, NebulaPaneState, NebulaShell, SplitDirection, SplitNav,
};
pub use suggest_engine::SuggestEnv;
pub use toast_kind::ToastKind;
pub use ui::theme::NebulaTheme;

pub mod markdown_view {
    pub use super::document_model::viewable_file;
}

pub use background_color_model::BgPickerPart;
pub(crate) use background_color_model::{BACKGROUND_SWATCHES, hsv_to_rgb, rgb_to_hsv};

pub(crate) use command_completion::{
    NEBULA_GHOST_MAX, extract_program, nebula_command_hint, nebula_command_hints,
    nebula_commands_handle, nebula_is_command_position, nebula_path_wants_directory,
};
pub(crate) use file_operations::send_to_recycle_bin;
#[cfg(windows)]
pub(crate) use input_state::nebula_input_from_raw_grid;
pub(crate) use input_state::{
    nebula_clear_line, nebula_input_backspace, nebula_input_char, nebula_input_delete_word,
    nebula_input_text, nebula_prompt_line_from_raw_grid,
    nebula_shell_prompt_restored_from_raw_grid, nebula_shell_ready_from_raw_grid,
};
pub(crate) use network_proxy_model::{
    MANUAL_PROXY_PROTOCOL_OPTIONS, ManualProxyProtocol, ProxyTestStatus, compose_manual_proxy_url,
    manual_proxy_parts, manual_proxy_protocol_label, manual_proxy_value,
};
pub(crate) use program_identity::{ai_logo_for_program, prepare_ai_logo_texture, program_icon};
pub(crate) use text_path_model::{fit_tail, strip_file_scheme, truncate_tab_label};

pub(crate) const NEBULA_UNFOCUSED_SPLIT_DIM: f32 = 0.30;
pub(crate) const UI_CORNER_RADIUS_LOGICAL: f32 = ui::tokens::radius::OVERLAY;

pub(crate) fn nebula_data_dir() -> std::path::PathBuf {
    crate::platform::dirs::data_dir().to_path_buf()
}

pub(crate) use crate::logging::debug_log as nebula_debug_log;
