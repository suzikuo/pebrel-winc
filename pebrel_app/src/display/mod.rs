impl Display {
    pub fn reset_appearance_settings(&mut self) {
        self.nebula_theme_preference = NebulaTheme::default();
        self.nebula_follow_system_theme = false;
        self.window.set_theme(self.nebula_window_theme_override);
        self.nebula_theme = self.nebula_theme_preference;
        let defaults = self.nebula_default_colors;
        self.nebula_theme.apply_term_colors(&mut self.colors, &defaults);
        write_nebula_prompt_theme(self.nebula_theme);
        self.nebula_window_opacity = 1.0;
        self.nebula_background = None;
        self.nebula_background_image = None;
        self.nebula_background_image_opacity = nebula_settings::DEFAULT_BACKGROUND_IMAGE_OPACITY;
        self.nebula_background_image_fit = BackgroundImageFit::default();
        self.nebula_background_image_alignment = BackgroundImageAlignment::default();
        self.nebula_background_image_cover_chrome = false;
        self.window.set_transparent(false);
        self.persist_nebula_settings();
        self.pending_update.dirty = true;
    }

    /// Toggle the command palette (Ctrl+Shift+P). `profiles` are the config's
    /// quick-launch profile names, refreshed on every open so live config
    /// reloads are reflected.
    pub fn toggle_command_palette(&mut self, profiles: &[crate::config::ui_config::Profile]) {
        self.nebula_palette.set_profiles(profiles);
        // 打开这一刻取一次窗口状态：「工作目录」组作用在哪个目录上、两个
        // 开关命令各自的勾选态。取样而不是每帧回读，见 `PaletteContext`。
        self.nebula_palette.set_context(command_palette::PaletteContext {
            cwd: self.nebula_focused_cwd.clone(),
            sidebar: !self.nebula_sidebar_collapsed,
            panel_resize: self.nebula_panel_resize,
            new_tab_inherits_cwd: self.startup_directory().is_none(),
        });
        self.nebula_palette.toggle();
        self.pending_update.dirty = true;
    }

    /// 在系统文件管理器里打开聚焦 pane 的工作目录。目录未知时什么也不做
    /// ——命令面板里那条命令此时根本不出现，这里只是兜底。
    pub fn reveal_focused_cwd(&mut self) {
        let Some(path) = self.nebula_focused_cwd.clone() else { return };
        #[cfg(windows)]
        let _ = std::process::Command::new("explorer.exe").arg(&path).spawn();
        #[cfg(target_os = "macos")]
        let _ = std::process::Command::new("open").arg(&path).spawn();
        #[cfg(all(not(windows), not(target_os = "macos")))]
        let _ = std::process::Command::new("xdg-open").arg(&path).spawn();
        self.pending_update.dirty = true;
    }

    /// 聚焦 pane 的工作目录，给「复制路径」用（剪贴板在输入层，不在这里）。
    pub fn focused_cwd_string(&self) -> Option<String> {
        self.nebula_focused_cwd.as_ref().map(|path| path.display().to_string())
    }

    /// 默认 shell 的短标（settings 覆盖优先），给 `TabLaunch::Default` 的行用。
    pub fn default_shell_tag(&self) -> String {
        let id =
            self.nebula_shell_id.as_deref().unwrap_or_else(|| self.nebula_shell.settings_value());
        crate::shell_detect::shell_short_tag(id)
    }

    /// 「恢复 AI 会话」面板：原生 Claude/Codex 档案与 Nebula hook 索引
    /// 合并去重；只展示已验证有 resume 语法的来源。
    pub fn open_ai_session_palette(&mut self) {
        let language = self.ui_language();
        let mut rows = Vec::new();
        for session in crate::ai_sessions::scan(30) {
            // 右列 = 「位置 · 相对时间」。来源不再挤进这段文字——行首
            // 品牌 logo + 右缘 chip 已经把 claude/codex 标满了。
            let time = crate::ai_sessions::relative_label(session.modified, language);
            let place = session.place_label();
            let hint = if place.is_empty() { time } else { format!("{place} · {time}") };
            let search =
                format!("{} {} {}", session.title, session.project, session.source.label());
            let Some(resume) = session.resume_command() else {
                continue;
            };
            rows.push(command_palette::AiSessionRow {
                label: session.title.clone(),
                hint: hint.clone(),
                search: format!("恢复 resume {search}"),
                command: resume,
                source: session.source,
            });
            if let Some(command) = session.fork_command() {
                rows.push(command_palette::AiSessionRow {
                    label: language.format(
                        crate::i18n::Message::WorkspaceForkLabel,
                        &[("title", &session.title)],
                    ),
                    hint,
                    search: format!("分叉 fork {search}"),
                    command,
                    source: session.source,
                });
            }
        }
        self.nebula_palette.open_ai_sessions(rows);
        self.pending_update.dirty = true;
        self.window.request_redraw();
    }

    /// Open the new-tab dropdown: detected shells (installed-shell order) plus
    /// any config profiles. Detection runs once and is cached — the chevron
    /// beside the "+" opens this — the familiar profile menu.
    pub fn open_shell_menu(&mut self, profiles: &[crate::config::ui_config::Profile]) {
        let ssh_rows: Vec<(String, String, String)> = self
            .nebula_ssh_hosts
            .iter()
            .map(|host| {
                let label =
                    self.nebula_ssh_labels.get(host).cloned().unwrap_or_else(|| host.clone());
                let icon = self
                    .nebula_ssh_icons
                    .get(host)
                    .cloned()
                    .unwrap_or_else(|| crate::display::ui::os_icons::DEFAULT_ID.to_owned());
                (label, host.clone(), icon)
            })
            .collect();
        let shells =
            self.nebula_detected_shells.get_or_insert_with(crate::shell_detect::detect_shells);
        let default_shell =
            self.nebula_shell_id.as_deref().unwrap_or_else(|| self.nebula_shell.settings_value());
        self.nebula_palette.set_shell_menu(shells, profiles, default_shell);
        self.nebula_palette.set_ssh_hosts_with_icons(&ssh_rows);
        self.nebula_palette.open_profiles();
        self.pending_update.dirty = true;
    }

    /// Ctrl+K：开/关 shell picker——与 "+" 旁 chevron 打开的是同一份列表
    /// （settings 页的 shell 下拉是另一回事，见 `toggle_shell_picker`）。
    /// 已开着的 shell picker 再按一次收起；其他 palette 模式则切换过来。
    pub fn toggle_shell_menu(&mut self, profiles: &[crate::config::ui_config::Profile]) {
        let picker_open = self.nebula_palette.is_picker()
            && !self.nebula_palette.is_picking_default()
            && !self.nebula_palette.is_picking_directory();
        if picker_open {
            self.nebula_palette.close();
            self.pending_update.dirty = true;
        } else {
            self.open_shell_menu(profiles);
        }
    }

    /// Open a terminal-directory picker backed by the same frecency model as
    /// ghost text and filesystem completion. No shell command is installed.
    pub fn open_directory_picker(&mut self) {
        let paths = self.directory_history.search("", 128);
        self.nebula_palette.set_directories(paths);
        self.nebula_palette.open_directories();
        self.pending_update.dirty = true;
    }

    fn refresh_directory_picker(&mut self) {
        if !self.nebula_palette.is_picking_directory() {
            return;
        }
        let query = self.nebula_palette.query().to_owned();
        let paths = self.directory_history.search(&query, 128);
        self.nebula_palette.set_directories(paths);
    }

    pub fn command_palette_open(&self) -> bool {
        self.nebula_palette.is_open()
    }

    /// One geometry contract for palette rendering and pointer input. Picker
    /// height depends on the live filtered row count, so callers must not
    /// reconstruct this from window dimensions alone.
    pub(super) fn command_palette_workspace_bounds(&self) -> Option<(f32, f32)> {
        if !self.nebula_palette.is_open() {
            return None;
        }
        let scale = self.window.scale_factor as f32;
        let width = self.ui_size_info().width();
        // 快捷面板族只占默认终端工作区：左侧 Tabs 与右侧文件抽屉都保留。
        // 三个面板共用这条边界，切换快捷键时宽度与水平基准才不会跳变。
        let sidebar = (self.sidebar_w_visual() * scale).round();
        let left = (sidebar - 4.0 * scale).round().clamp(0.0, width);
        let drawer = (self.drawer_w_visual() * scale).min(width * 0.42);
        let right = (width - drawer - 8.0 * scale).round().clamp(left, width);
        (right > left).then_some((left, right))
    }

    pub fn command_palette_layout(&self) -> command_palette::PaletteLayout {
        let size = self.ui_size_info();
        command_palette::palette_layout_with_workspace_bounds(
            &self.nebula_palette,
            size.width(),
            size.height(),
            self.window.scale_factor as f32,
            size.cell_width(),
            self.nebula_density,
            self.command_palette_workspace_bounds(),
        )
    }

    pub fn command_palette_picking_default(&self) -> bool {
        self.nebula_palette.is_picking_default()
    }

    pub fn command_palette_picker_open(&self) -> bool {
        self.nebula_palette.is_picker()
    }

    pub fn close_command_palette(&mut self) {
        self.nebula_palette.close();
        self.pending_update.dirty = true;
    }

    pub fn palette_input_char(&mut self, c: char) {
        self.nebula_palette.input_char(c);
        self.refresh_directory_picker();
        self.pending_update.dirty = true;
    }

    pub fn palette_input_text(&mut self, text: &str) {
        self.nebula_palette.input_text(text);
        self.refresh_directory_picker();
        self.pending_update.dirty = true;
    }

    pub fn palette_select_all(&mut self) {
        self.nebula_palette.select_all();
        self.pending_update.dirty = true;
    }

    pub fn palette_selected_text(&self) -> Option<String> {
        self.nebula_palette.selected_text()
    }

    pub fn palette_backspace(&mut self) {
        self.nebula_palette.backspace();
        self.refresh_directory_picker();
        self.pending_update.dirty = true;
    }

    pub fn palette_move(&mut self, delta: i32) {
        let max_rows = self.command_palette_layout().max_rows;
        self.nebula_palette.move_selection(delta, max_rows);
        self.pending_update.dirty = true;
    }

    pub fn palette_tab(&mut self, delta: i32) {
        if !self.nebula_palette.cycle_launcher_filter(delta) {
            self.palette_move(delta);
            return;
        }
        self.pending_update.dirty = true;
    }

    pub fn palette_select_launcher_filter(
        &mut self,
        filter: command_palette::LauncherFilter,
    ) -> bool {
        if self.nebula_palette.set_launcher_filter(filter) {
            self.pending_update.dirty = true;
            return true;
        }
        false
    }

    pub fn palette_scroll_by(&mut self, rows: i32, max_rows: usize) -> bool {
        if self.nebula_palette.scroll_by(rows, max_rows) {
            self.pending_update.dirty = true;
            return true;
        }
        false
    }

    pub fn palette_scrollbar_press(
        &mut self,
        x: f32,
        y: f32,
        layout: &command_palette::PaletteLayout,
    ) -> bool {
        let Some(scrollbar) = layout.scrollbar else { return false };
        if self.nebula_palette.scrollbar_press(x, y, layout.max_rows, scrollbar) {
            self.pending_update.dirty = true;
            return true;
        }
        false
    }

    pub fn palette_scrollbar_dragging(&self) -> bool {
        self.nebula_palette.scrollbar_dragging()
    }

    pub fn palette_scrollbar_drag_to(&mut self, y: f32) -> bool {
        let layout = self.command_palette_layout();
        let Some(scrollbar) = layout.scrollbar else { return false };
        if self.nebula_palette.scrollbar_drag_to(y, layout.max_rows, scrollbar) {
            self.pending_update.dirty = true;
            return true;
        }
        false
    }

    pub fn end_palette_scrollbar_drag(&mut self) -> bool {
        self.nebula_palette.end_scrollbar_drag()
    }

    /// Confirm the palette selection; returns the action for the input layer to
    /// dispatch (only it can reach both the display and the window context).
    pub fn palette_confirm(&mut self) -> Option<command_palette::PaletteAction> {
        let action = self.nebula_palette.confirm();
        self.pending_update.dirty = true;
        action
    }

    /// Mouse click on the palette's visible row `row` (0 = topmost visible):
    /// select and confirm it, returning the action to dispatch.
    pub fn palette_click(
        &mut self,
        row: usize,
        max_rows: usize,
    ) -> Option<command_palette::PaletteAction> {
        let action = self.nebula_palette.click(row, max_rows);
        self.pending_update.dirty = true;
        action
    }

    /// Update palette hover state. `row` is the visual row index, or `None` when
    /// the mouse left the palette area.
    pub fn palette_hover(
        &mut self,
        pos: (f32, f32),
        row: Option<usize>,
        chip: Option<command_palette::LauncherFilter>,
    ) -> bool {
        if self.nebula_palette.pointer_hover(pos, row, chip) {
            self.pending_update.dirty = true;
            return true;
        }
        false
    }

    /// Toggle the right-side drawer (directory tree / git status).
    ///
    /// Special tabs (settings / document / image) own the whole content area,
    /// so the drawer stays shut there. Guarding here rather than at each of the
    /// callers — sidebar button, panel header, keybinding, command palette —
    /// is what keeps a newly added entry point from reintroducing the squeeze.
    pub fn toggle_side_panel(&mut self, view: side_panel::PanelView) {
        if self.nebula_special_tab_active {
            return;
        }
        let was_open = self.nebula_side_panel.open;
        if self.nebula_sftp_panel.take().is_some() {
            self.nebula_side_panel.open = true;
            self.nebula_side_panel.view = view;
        } else {
            self.nebula_side_panel.toggle(view);
        }
        // The drawer reserves real grid width, so opening/closing it (not
        // just switching views) must reflow the grid like the left sidebar.
        if self.nebula_side_panel.open != was_open {
            let size =
                PhysicalSize::new(self.size_info.width() as u32, self.size_info.height() as u32);
            self.pending_update.set_dimensions(size);
        }
        self.window.request_redraw();
        self.pending_update.dirty = true;
    }

    // ---- tab rename caret editing (the rename box is a real text field) ----

    /// Insert `text` at the caret. A pending select-all is replaced wholesale
    /// (type-to-overwrite), matching every native text field.
    pub fn tab_rename_insert(&mut self, text: &str) {
        let text: String = text.chars().filter(|character| !character.is_control()).collect();
        if text.is_empty() {
            return;
        }
        let select_all = self.nebula_tab_rename_select_all;
        let caret = self.nebula_tab_rename_caret;
        let Some((_, buf)) = self.nebula_tab_rename.as_mut() else { return };
        if select_all {
            buf.clear();
            self.nebula_tab_rename_select_all = false;
            self.nebula_tab_rename_caret = 0;
        }
        let caret = if select_all { 0 } else { caret.min(buf.chars().count()) };
        let byte = buf.char_indices().nth(caret).map(|(b, _)| b).unwrap_or(buf.len());
        buf.insert_str(byte, &text);
        self.nebula_tab_rename_caret = caret + text.chars().count();
        self.pending_update.dirty = true;
    }

    /// Backspace at the caret; a pending select-all clears the whole name.
    pub fn tab_rename_backspace(&mut self) {
        let select_all = self.nebula_tab_rename_select_all;
        let caret = self.nebula_tab_rename_caret;
        let Some((_, buf)) = self.nebula_tab_rename.as_mut() else { return };
        if select_all {
            buf.clear();
            self.nebula_tab_rename_select_all = false;
            self.nebula_tab_rename_caret = 0;
        } else if caret > 0 {
            let caret = caret.min(buf.chars().count());
            if let Some((byte, _)) = buf.char_indices().nth(caret - 1) {
                buf.remove(byte);
                self.nebula_tab_rename_caret = caret - 1;
            }
        }
        self.pending_update.dirty = true;
    }

    pub fn tab_rename_select_all(&mut self) {
        if let Some((_, text)) = self.nebula_tab_rename.as_ref() {
            self.nebula_tab_rename_select_all = !text.is_empty();
            self.nebula_tab_rename_caret = text.chars().count();
            self.pending_update.dirty = true;
        }
    }

    pub fn tab_rename_selected_text(&self) -> Option<String> {
        self.nebula_tab_rename_select_all
            .then(|| self.nebula_tab_rename.as_ref().map(|(_, text)| text.clone()))
            .flatten()
    }

    /// Move the caret by `delta` chars. A select-all collapses to the matching
    /// end first (left → start, right → end) without moving further.
    pub fn tab_rename_move_caret(&mut self, delta: i32) {
        let Some((_, buf)) = self.nebula_tab_rename.as_ref() else { return };
        let len = buf.chars().count();
        if self.nebula_tab_rename_select_all {
            self.nebula_tab_rename_select_all = false;
            self.nebula_tab_rename_caret = if delta < 0 { 0 } else { len };
        } else {
            let caret = self.nebula_tab_rename_caret.min(len) as i64 + delta as i64;
            self.nebula_tab_rename_caret = caret.clamp(0, len as i64) as usize;
        }
        self.pending_update.dirty = true;
    }

    /// Jump the caret to the start/end (Home/End).
    pub fn tab_rename_caret_edge(&mut self, end: bool) {
        let Some((_, buf)) = self.nebula_tab_rename.as_ref() else { return };
        self.nebula_tab_rename_select_all = false;
        self.nebula_tab_rename_caret = if end { buf.chars().count() } else { 0 };
        self.pending_update.dirty = true;
    }

    /// Place the caret from a pointer press at window-space `x`: map the
    /// pixel offset from the buffer's first glyph (stashed by `draw_chrome`)
    /// into a char index, honoring CJK double-width glyphs. This is what lets
    /// users click where they want to edit instead of retyping the name.
    pub fn tab_rename_click(&mut self, x: f32) {
        let text_x = self.nebula_tab_rename_text_x;
        let cell_w = self.size_info.cell_width();
        let Some((_, buf)) = self.nebula_tab_rename.as_ref() else { return };
        let mut col = ((x - text_x) / cell_w).round().max(0.0) as usize;
        let mut caret = 0usize;
        for c in buf.chars() {
            let w = c.width().unwrap_or(0).max(1);
            if col < w {
                break;
            }
            col -= w;
            caret += 1;
        }
        self.nebula_tab_rename_select_all = false;
        self.nebula_tab_rename_caret = caret;
        self.pending_update.dirty = true;
    }

    /// Adopt the focused pane's cwd into the drawer (per drawn frame; cheap
    /// no-op unless the drawer is open and something changed).
    pub fn side_panel_sync(&mut self, cwd: Option<std::path::PathBuf>) {
        if self.sftp_view_active() {
            return;
        }
        if self.nebula_side_panel.sync(cwd) {
            self.pending_update.dirty = true;
        }
    }

    /// Whether the drawer currently shows the SFTP view. The SFTP panel is a
    /// window-level object, but its VIEW follows the focused pane: focusing a
    /// local tab flips the drawer back to the directory tree (the SFTP
    /// connection stays warm for the next switch), so the tree keeps
    /// following tab switches instead of being captured by one SSH session.
    pub(crate) fn sftp_view_active(&self) -> bool {
        self.nebula_sftp_panel.is_some() && self.nebula_sftp_routed
    }

    /// Re-route the drawer to the focused pane's identity, called every draw.
    /// `focused_ssh` is the pane's stable SSH destination, `None` for local
    /// panes.
    pub fn route_side_panel(&mut self, focused_ssh: Option<&str>) {
        let routed = match (self.nebula_sftp_panel.as_ref(), focused_ssh) {
            (Some(panel), Some(destination)) => panel.snapshot().destination == destination,
            _ => false,
        };
        if self.nebula_sftp_routed != routed {
            self.nebula_sftp_routed = routed;
            self.pending_update.dirty = true;
            self.window.request_redraw();
        }
    }

    pub fn choose_side_panel_directory(&mut self) {
        let Some(path) = file_dialog::pick_side_panel_directory(&self.window) else {
            return;
        };
        if self.nebula_side_panel.set_custom_root(path) {
            self.pending_update.dirty = true;
            self.window.request_redraw();
        }
    }

    pub fn follow_focused_directory(&mut self) {
        if self.nebula_side_panel.clear_custom_root() {
            self.pending_update.dirty = true;
            self.window.request_redraw();
        }
    }

    /// Geometry of the drawer for the current window size.
    pub fn side_panel_layout(&self) -> side_panel::PanelLayout {
        let size = self.size_info;
        let scale = self.window.scale_factor as f32;
        let reserve = chrome_reserve(scale);
        side_panel::panel_layout(
            size.width(),
            size.height(),
            reserve,
            reserve,
            scale,
            self.ui_animations.drawer_progress(),
            self.drawer_w_visual(),
        )
    }

    pub fn open_sftp_panel(
        &mut self,
        destination: String,
        proxy: winit::event_loop::EventLoopProxy<crate::event::Event>,
    ) -> Result<(), String> {
        // Same content-area contract as `toggle_side_panel`: a special tab is
        // never the right place to raise the remote browser, and opening it
        // here would also strand the controller behind a hidden drawer.
        if self.nebula_special_tab_active {
            return Ok(());
        }
        let was_open = self.nebula_side_panel.open;
        // 控制器只拿一个"响一声"的闭包；把事件代理和窗口 id 捆进闭包是宿主的
        // 活儿，远端浏览器本身对消息循环一无所知。
        let window_id = self.window.id();
        let wake: crate::ssh_sftp::WakeFn = std::sync::Arc::new(move || {
            let _ = proxy.send_event(crate::event::Event::new(
                crate::event::EventType::SftpUpdated,
                window_id,
            ));
        });
        let controller = crate::ssh_sftp::SftpController::new(destination, wake)
            .map_err(|err| format!("无法打开 SFTP: {err}"))?;
        self.nebula_side_panel.search_unfocus(false);
        self.nebula_side_panel.commit_unfocus();
        self.nebula_side_panel.open = true;
        self.nebula_sftp_panel = Some(sftp_panel::SftpPanel::new(controller));
        if !was_open {
            let size =
                PhysicalSize::new(self.size_info.width() as u32, self.size_info.height() as u32);
            self.pending_update.set_dimensions(size);
        }
        self.pending_update.dirty = true;
        self.window.request_redraw();
        Ok(())
    }

    pub fn close_sftp_panel(&mut self) {
        if let Some(panel) = self.nebula_sftp_panel.take() {
            panel.cancel_transfer();
        }
        if self.nebula_side_panel.open {
            self.nebula_side_panel.open = false;
            let size =
                PhysicalSize::new(self.size_info.width() as u32, self.size_info.height() as u32);
            self.pending_update.set_dimensions(size);
        }
        self.pending_update.dirty = true;
        self.window.request_redraw();
    }

    pub fn sftp_layout(&self) -> sftp_panel::SftpLayout {
        sftp_panel::layout(&self.side_panel_layout(), self.window.scale_factor as f32)
    }

    pub fn sftp_hit(&self, x: f32, y: f32) -> sftp_panel::SftpHit {
        // A hidden SFTP view (drawer re-routed to a local pane) must not eat
        // clicks that belong to the directory tree drawn in its place.
        if !self.sftp_view_active() {
            return sftp_panel::SftpHit::None;
        }
        let Some(panel) = self.nebula_sftp_panel.as_ref() else {
            return sftp_panel::SftpHit::None;
        };
        let working = panel.snapshot().phase == crate::ssh_sftp::SftpPhase::Working;
        sftp_panel::hit_test(&self.sftp_layout(), working, x, y)
    }

    pub fn sftp_set_hover(&mut self, hit: sftp_panel::SftpHit) -> bool {
        self.nebula_sftp_panel.as_mut().is_some_and(|panel| panel.set_hover(hit))
    }

    pub fn sftp_click(&mut self, hit: sftp_panel::SftpHit) {
        use sftp_panel::SftpHit;
        match hit {
            SftpHit::Close => self.close_sftp_panel(),
            SftpHit::Path => {
                if let Some(panel) = self.nebula_sftp_panel.as_mut() {
                    panel.begin_path();
                }
            },
            SftpHit::Filter => {
                if let Some(panel) = self.nebula_sftp_panel.as_mut() {
                    panel.begin_filter();
                }
            },
            SftpHit::Row(index) => {
                let selected =
                    self.nebula_sftp_panel.as_mut().and_then(|panel| panel.select_row(index));
                if let Some((entry, true)) = selected {
                    let navigated =
                        self.nebula_sftp_panel.as_mut().is_some_and(|panel| panel.navigate(&entry));
                    if !navigated {
                        self.sftp_download_entry(entry);
                    }
                }
            },
            SftpHit::Cancel => {
                if let Some(panel) = self.nebula_sftp_panel.as_ref() {
                    panel.cancel_transfer();
                }
            },
            SftpHit::None | SftpHit::Inside => {},
        }
        self.pending_update.dirty = true;
        self.window.request_redraw();
    }

    pub fn sftp_refresh(&mut self) {
        if let Some(panel) = self.nebula_sftp_panel.as_ref() {
            panel.refresh();
        }
    }

    pub fn sftp_pick_upload_files(&mut self) {
        let paths = file_dialog::pick_upload_files(&self.window);
        if !paths.is_empty()
            && let Some(panel) = self.nebula_sftp_panel.as_ref()
        {
            panel.upload_paths(paths);
        }
    }

    pub fn sftp_pick_upload_directory(&mut self) {
        if let Some(path) = file_dialog::pick_upload_directory(&self.window)
            && let Some(panel) = self.nebula_sftp_panel.as_ref()
        {
            panel.upload_paths(vec![path]);
        }
    }

    pub fn sftp_begin_create_directory(&mut self) {
        if let Some(panel) = self.nebula_sftp_panel.as_mut() {
            panel.begin_create_directory();
        }
    }

    pub fn sftp_upload_dropped_paths(&mut self, paths: Vec<std::path::PathBuf>) -> bool {
        if paths.is_empty() {
            return false;
        }
        let Some(panel) = self.nebula_sftp_panel.as_ref() else { return false };
        panel.upload_paths(paths);
        self.pending_update.dirty = true;
        self.window.request_redraw();
        true
    }

    pub fn sftp_download_row(&mut self, index: usize) {
        if let Some(entry) =
            self.nebula_sftp_panel.as_ref().and_then(|panel| panel.visible_entry(index))
        {
            self.sftp_download_entry(entry);
        }
    }

    fn sftp_download_entry(&mut self, entry: crate::ssh_sftp::SftpEntry) {
        let Some(directory) = file_dialog::pick_download_directory(&self.window) else {
            return;
        };
        if let Some(panel) = self.nebula_sftp_panel.as_ref() {
            panel.download(entry, directory);
        }
    }

    pub fn sftp_begin_rename_row(&mut self, index: usize) {
        let entry = self.nebula_sftp_panel.as_ref().and_then(|panel| panel.visible_entry(index));
        if let (Some(panel), Some(entry)) = (self.nebula_sftp_panel.as_mut(), entry) {
            panel.begin_rename(entry);
        }
    }

    pub fn sftp_request_delete_row(&mut self, index: usize) {
        if let Some(entry) =
            self.nebula_sftp_panel.as_ref().and_then(|panel| panel.visible_entry(index))
        {
            self.nebula_confirm = Some(NebulaConfirm::DeleteSftp { entry });
        }
    }

    pub fn sftp_confirm_delete(&mut self, entry: crate::ssh_sftp::SftpEntry) {
        self.nebula_confirm = None;
        if let Some(panel) = self.nebula_sftp_panel.as_ref() {
            panel.delete(entry);
        }
    }

    fn settings_toggle_targets(&self) -> [bool; settings::SETTINGS_TOGGLE_COUNT] {
        let provider =
            self.provider_edit_index().and_then(|index| self.nebula_providers.providers.get(index));
        [
            self.nebula_follow_system_theme,
            self.nebula_ghost_enabled,
            self.nebula_cursor_blink,
            self.nebula_copy_on_select,
            self.nebula_panel_resize,
            self.nebula_cjk_bold_regular,
            self.nebula_fetch_enabled,
            self.nebula_powerline_enabled,
            self.nebula_blur,
            self.nebula_keep_session,
            self.nebula_restore_session,
            self.nebula_sync_auto_pull,
            self.nebula_background_image_cover_chrome,
            provider.is_some_and(|provider| provider.codex_goals),
            provider.is_some_and(|provider| provider.codex_remote_compaction),
            self.nebula_resume_ai,
            self.nebula_tray,
        ]
    }

    /// 高级：「常驻托盘图标」开关。翻转即生效：托盘线程收到 enable/disable
    /// 后立刻挂上或摘掉通知区图标。
    pub fn toggle_tray(&mut self) {
        self.nebula_tray = !self.nebula_tray;
        crate::tray::set_enabled(self.nebula_tray);
        self.persist_nebula_settings();
        self.pending_update.dirty = true;
    }

    /// 高级·会话：「恢复时接续 AI 对话」开关。
    pub fn toggle_resume_ai(&mut self) {
        self.nebula_resume_ai = !self.nebula_resume_ai;
        self.persist_nebula_settings();
        self.pending_update.dirty = true;
    }

    pub fn step_chrome_anims(&mut self) {
        let toggle_targets = self.settings_toggle_targets();
        self.ui_animations.step(
            !self.nebula_sidebar_collapsed,
            self.nebula_side_panel.open,
            self.nebula_ssh_editor_open,
            toggle_targets,
            settings::settings_toggle_slot(self.nebula_settings_pressed),
            settings::settings_toggle_slot(self.nebula_settings_hover),
        );
    }

    pub fn chrome_animating(&self) -> bool {
        self.ui_animations.animating(
            !self.nebula_sidebar_collapsed,
            self.nebula_side_panel.open,
            self.settings_toggle_targets(),
            settings::settings_toggle_slot(self.nebula_settings_pressed),
            settings::settings_toggle_slot(self.nebula_settings_hover),
        )
    }

    pub fn left_sidebar_progress(&self) -> f32 {
        self.ui_animations.sidebar_progress()
    }

    pub fn left_sidebar_visible(&self) -> bool {
        self.ui_animations.sidebar_visible(!self.nebula_sidebar_collapsed)
    }

    /// DPI 变化时按同一比例重标 UI 角色字号（等价于配置字号 × 新缩放）。
    /// Apply a monitor scale change after any native move transaction has
    /// settled. Keeping this in Display makes the immediate and deferred paths
    /// use exactly the same font/UI invalidation sequence.
    pub(crate) fn apply_scale_factor_change(&mut self, scale_factor: f64, config: &UiConfig) {
        let old_scale_factor = mem::replace(&mut self.window.scale_factor, scale_factor);
        if (old_scale_factor - scale_factor).abs() <= f64::EPSILON {
            return;
        }

        let font_scale = scale_factor as f32 / old_scale_factor as f32;
        self.font_size = self.font_size.scale(font_scale);
        self.rescale_ui_font(font_scale);

        let font = self.effective_font(&config.font);
        let font_size = self.font_size;
        self.pending_update.set_font(font.with_size(font_size));
    }

    pub(crate) fn rescale_ui_font(&mut self, factor: f32) {
        if factor.is_finite() && factor > 0.0 {
            self.nebula_ui_font.px *= factor;
        }
    }

    /// UI 角色字号相对当前终端字号的比率。仅供尚未角色化的历史缩放路径
    /// （`begin_chrome_text_scaled`、链接预览的手动锚定）使用；新代码一律
    /// 走 `draw_chrome_text*` / `draw_ui_text*`，它们直接从字体角色取真实
    /// 字号与 metrics。
    pub(crate) fn ui_text_scale(&self) -> f32 {
        let cur = self.font_size.as_px();
        if cur <= 0.0 || self.nebula_ui_font.px <= 0.0 {
            return 1.0;
        }
        self.nebula_ui_font.px / cur
    }

    /// [`Self::size_info`] 的 UI 版本：cell 尺寸来自 UI 字体角色的真实
    /// 栅格 metrics（[`Self::refresh_ui_font`] 量取）。chrome / 设置 /
    /// 浮层的布局与命中测试统一用它，与按同一角色栅格化的 UI 文本严格
    /// 同源；终端网格、damage、光标继续用原 `size_info`。
    pub(crate) fn ui_size_info(&self) -> SizeInfo {
        let mut ui = self.size_info;
        let (cell_w, cell_h) = self.nebula_ui_font.cell;
        ui.cell_width = cell_w;
        ui.cell_height = cell_h;
        ui
    }

    /// Pin the glyph cache's UI font role to the anchor size and refresh the
    /// cell the chrome layout steps by. Runs at construction and on every
    /// terminal font change — zoom, family, DPI all funnel through the font
    /// update, so this is the single place the role can go stale.
    fn refresh_ui_font(&mut self, config: &UiConfig) {
        let ui_size = FontSize::from_px(self.nebula_ui_font.px);
        let metrics = self.glyph_cache.set_ui_font_size(ui_size);
        // 原生界面的字体单元格不受单元格宽度模式影响——该偏好只控制终端
        // 内容网格的列宽。这里固定用上游的向下取整。
        self.nebula_ui_font.cell =
            compute_cell_size(config, &metrics, settings::CellWidthMode::Compact);
        // 同步把 UI 域的生效列宽交给 glyph_cache，使 UI 文本里的内建
        // 字形（光标形状预览的 │ █ ▁）与 chrome 网格列宽对齐。
        self.glyph_cache.set_ui_cell_width(self.nebula_ui_font.cell.0 as usize);
        let ratio = self.ui_text_scale();
        // Unconditional breadcrumb (tiny, a handful of lines per session):
        // diagnosing "the sidebar zooms with the terminal" reports needs this
        // from USER instances, which never run with NEBULA_DEBUG_LOG set.
        let line = format!(
            "[{}] ui_anchor ratio={ratio:.3} ui_font_px={:.1} font_px={:.1} scale={:.2} term_cell={}x{} ui_cell={:?}\n",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            self.nebula_ui_font.px,
            self.font_size.as_px(),
            self.window.scale_factor,
            self.size_info.cell_width,
            self.size_info.cell_height,
            self.nebula_ui_font.cell
        );
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(nebula_data_dir().join("ui_anchor.log"))
        {
            use std::io::Write as _;
            let _ = file.write_all(line.as_bytes());
        }
    }

    /// Geometry of the rounded terminal card in physical pixels `(x, y, w, h)`.
    /// The card floats on the shell backdrop: flush-ish against the sidebar on
    /// the left and the top bar above (they share the shell color, so no seam
    /// is needed there), with a visible [`UI_CARD_SEAM_LOGICAL`] gap of shell
    /// color on the right and bottom edges. The grid's own padding
    /// (`content_pad_x` / `chrome_reserve`) is larger than the card inset, so
    /// all cell content lands inside the card.
    pub(crate) fn terminal_card_rect(&self) -> (f32, f32, f32, f32) {
        let scale = self.window.scale_factor as f32;
        let s = |v: f32| (v * scale).round();
        let seam = s(UI_CARD_SEAM_LOGICAL);
        // Left edge rides the sidebar's fold animation (same swift-out cubic
        // as the panel slide in `chrome_tab_layout`), so collapsing the
        // sidebar reads as the terminal card gliding left to claim the space
        // instead of snapping. Resting expanded: just past the sidebar
        // panel's right edge (`sw - 12` logical, see `chrome_tab_layout`);
        // resting collapsed: the chrome margin.
        let t = self.left_sidebar_progress().clamp(0.0, 1.0);
        let sw = (self.sidebar_w_visual() * scale).round();
        let x = s(8.0) + t * (sw - s(4.0) - s(8.0));
        // Top edge: the top bar's bottom (margin 8 + bar height 40, matching
        // `draw_chrome`), plus a seam so the card visibly floats below it.
        let y = s(8.0 + 40.0) + seam;
        // Right edge follows the file/git drawer the same way: as it slides
        // in, the card cedes its width (drawer width + margin) plus the seam.
        let dt = self.ui_animations.drawer_progress().clamp(0.0, 1.0);
        let drawer =
            dt * ((self.drawer_w_visual() * scale).min(self.size_info.width() * 0.42) + s(8.0));
        let w = (self.size_info.width() - drawer - seam - x).max(0.0);
        let h = (self.size_info.height() - seam - y).max(0.0);
        (x, y, w, h)
    }

    pub fn side_panel_visible(&self) -> bool {
        self.ui_animations.drawer_visible(self.nebula_side_panel.open)
    }

    /// Sidebar content model for `chrome_tab_layout` — the single place the
    /// section states are read, so drawing / hit-testing / wheel agree.
    pub(super) fn sidebar_model(&self) -> chrome::SidebarModel {
        chrome::SidebarModel {
            tab_count: self.nebula_tab_labels.len().max(1),
            // Saved SSH destinations belong in the launcher/settings. The
            // home tab rail is reserved for actual sessions, so no second
            // SSH HOSTS section is laid out underneath TABS.
            host_count: 0,
            tabs_open: self.nebula_tabs_section_open,
            hosts_open: false,
            tabs_scroll: self.nebula_tabs_scroll,
            hosts_scroll: self.nebula_hosts_scroll,
            sidebar_w: self.sidebar_w_visual(),
            hosts_band: self.nebula_hosts_band,
        }
    }

    /// Toggle a sidebar section's accordion fold (click on its caption).
    pub fn toggle_sidebar_section(&mut self, hosts: bool) {
        if hosts {
            self.nebula_hosts_section_open = !self.nebula_hosts_section_open;
        } else {
            self.nebula_tabs_section_open = !self.nebula_tabs_section_open;
        }
        self.pending_update.dirty = true;
    }

    /// Toggle the queue entry now; the expanded panel will consume the same
    /// state in the next integration stage, so the entry's hit contract does
    /// not need to change when real queue content lands.
    pub fn toggle_message_queue_entry(&mut self) {
        self.nebula_message_queue_entry.toggle();
        self.pending_update.dirty = true;
        self.window.request_redraw();
    }

    /// Route a mouse-wheel tick over the sidebar into the section under the
    /// pointer. Returns true when consumed (pointer was over a section band).
    pub fn sidebar_wheel(&mut self, x: f32, y: f32, rows: i32) -> bool {
        if !self.left_sidebar_visible() {
            return false;
        }
        let layout = chrome_tab_layout(
            &self.ui_size_info(),
            self.window.scale_factor as f32,
            self.sidebar_model(),
            self.left_sidebar_progress(),
        );
        let (px, _, pw, _) = layout.panel;
        if pw <= 0.0 || x < px || x > px + pw {
            return false;
        }
        let scroll =
            |cur: usize, max: usize| -> usize { (cur as i32 + rows).clamp(0, max as i32) as usize };
        // Band membership includes each section's header so the wheel works
        // right up against the caption.
        if y >= layout.tabs_header.1 && y <= layout.tabs_band.1 {
            self.nebula_tabs_scroll = scroll(self.nebula_tabs_scroll, layout.tabs_max_scroll);
        } else if y >= layout.hosts_header.1
            && y <= layout.hosts_band.1.max(layout.hosts_header.1 + layout.hosts_header.3)
        {
            self.nebula_hosts_scroll = scroll(self.nebula_hosts_scroll, layout.hosts_max_scroll);
        } else {
            return false;
        }
        self.pending_update.dirty = true;
        true
    }

    pub fn sidebar_scrollbar_press(&mut self, x: f32, y: f32) -> bool {
        if !self.left_sidebar_visible() {
            return false;
        }
        let layout = chrome_tab_layout(
            &self.ui_size_info(),
            self.window.scale_factor as f32,
            self.sidebar_model(),
            self.left_sidebar_progress(),
        );
        let (kind, bar, max) =
            if let Some(bar) = layout.tabs_scrollbar.filter(|bar| bar.hit_test(x, y)) {
                (chrome::SidebarScrollKind::Tabs, bar, layout.tabs_max_scroll)
            } else if let Some(bar) = layout.hosts_scrollbar.filter(|bar| bar.hit_test(x, y)) {
                (chrome::SidebarScrollKind::Hosts, bar, layout.hosts_max_scroll)
            } else {
                return false;
            };
        let grab = if contains_rect(bar.thumb, x, y) { y - bar.thumb.1 } else { bar.thumb.3 * 0.5 };
        self.nebula_sidebar_scroll_drag = Some(chrome::SidebarScrollDrag { kind, grab });
        let target = bar.target_offset(y, grab, max);
        match kind {
            chrome::SidebarScrollKind::Tabs => self.nebula_tabs_scroll = target,
            chrome::SidebarScrollKind::Hosts => self.nebula_hosts_scroll = target,
        }
        self.pending_update.dirty = true;
        true
    }

    pub fn sidebar_scrollbar_drag_to(&mut self, y: f32) -> bool {
        let Some(drag) = self.nebula_sidebar_scroll_drag else { return false };
        let layout = chrome_tab_layout(
            &self.ui_size_info(),
            self.window.scale_factor as f32,
            self.sidebar_model(),
            self.left_sidebar_progress(),
        );
        let (bar, max, current) = match drag.kind {
            chrome::SidebarScrollKind::Tabs => {
                (layout.tabs_scrollbar, layout.tabs_max_scroll, self.nebula_tabs_scroll)
            },
            chrome::SidebarScrollKind::Hosts => {
                (layout.hosts_scrollbar, layout.hosts_max_scroll, self.nebula_hosts_scroll)
            },
        };
        let Some(bar) = bar else { return false };
        let target = bar.target_offset(y, drag.grab, max);
        if target == current {
            return false;
        }
        match drag.kind {
            chrome::SidebarScrollKind::Tabs => self.nebula_tabs_scroll = target,
            chrome::SidebarScrollKind::Hosts => self.nebula_hosts_scroll = target,
        }
        self.pending_update.dirty = true;
        true
    }

    pub fn sidebar_scrollbar_dragging(&self) -> bool {
        self.nebula_sidebar_scroll_drag.is_some()
    }

    pub fn end_sidebar_scrollbar_drag(&mut self) -> bool {
        self.nebula_sidebar_scroll_drag.take().is_some()
    }

    /// Auto-save an SSH destination the user typed and successfully connected
    /// to — armed at OSC 133;C, confirmed by a remote `NEBULA|` title or a
    /// session that outlived [`crate::ssh::SAVE_MIN_SESSION`]. Recents: most recent first, deduped, capped. An already-listed host
    /// only refreshes its recency (for the next launch) — the visible list
    /// never jumps while the user is looking at it.
    pub fn nebula_save_ssh_host(&mut self, host: &str) {
        const SAVED_HOSTS_CAP: usize = 20;
        if host.is_empty() {
            return;
        }
        self.nebula_saved_hosts.retain(|h| h != host);
        self.nebula_hidden_hosts.retain(|h| h != host);
        self.nebula_saved_hosts.insert(0, host.to_owned());
        self.nebula_saved_hosts.truncate(SAVED_HOSTS_CAP);
        if !self.nebula_ssh_hosts.iter().any(|h| h == host) {
            // New host: insert below the pinned block, above everything else.
            let at = self
                .nebula_ssh_hosts
                .iter()
                .take_while(|h| self.nebula_pinned_hosts.contains(h))
                .count();
            self.nebula_ssh_hosts.insert(at, host.to_owned());
        }
        self.persist_nebula_settings();
        self.pending_update.dirty = true;
    }

    // ---- 键位自定义（spec 002）----

    /// 设置页点击某行的 keycap：进入捕获态（下一次按键成为新绑定）。
    pub fn keymap_begin_capture(&mut self, row: usize) {
        if row < keymap::editable_row_count() {
            self.nebula_keymap_capture = Some(row);
            self.nebula_keymap_capture_preview.clear();
            self.nebula_quick_hotkey_error = None;
            self.pending_update.dirty = true;
        }
    }

    pub fn keymap_cancel_capture(&mut self) {
        if self.nebula_keymap_capture.take().is_some() {
            self.nebula_keymap_capture_preview.clear();
            self.pending_update.dirty = true;
        }
    }

    /// 捕获态的实时修饰键回显（ModifiersChanged 与纯修饰键按下都会走到
    /// 这里）：按住 Ctrl 立即显示 "Ctrl+…"，全部松开回到占位提示。
    pub fn keymap_capture_preview(&mut self, mods: crate::input_types::BindingModifiers) {
        if self.nebula_keymap_capture.is_none() {
            return;
        }
        let prefix = keymap::mods_prefix(mods);
        if self.nebula_keymap_capture_preview != prefix {
            self.nebula_keymap_capture_preview = prefix;
            self.pending_update.dirty = true;
            self.window.request_redraw();
        }
    }

    /// Apply the shared rebinding policy, then refresh the editor.
    pub fn keymap_assign(&mut self, row: usize, combo: String) {
        if row == keymap::QUICK_TERMINAL_ROW {
            self.nebula_keymap_capture = None;
            self.nebula_keymap_capture_preview.clear();
            self.nebula_quick_terminal_hotkey = combo;
            self.nebula_quick_hotkey_error = None;
            self.nebula_quick_hotkey_request = Some(self.nebula_quick_terminal_hotkey.clone());
            self.persist_nebula_settings();
            self.pending_update.dirty = true;
            return;
        }
        let Some((action, ..)) = keymap::EDITABLE_ACTIONS.get(row - 1) else { return };
        keymap::rebind_action(&mut self.nebula_keybinds, action, combo);
        self.keymap_commit();
    }

    pub fn active_tab_index(&self) -> usize {
        self.nebula_active_tab
    }

    /// Bare Backspace disables the action, preserving pass-through on reload.
    pub fn keymap_clear_custom(&mut self, row: usize) {
        if row == keymap::QUICK_TERMINAL_ROW {
            self.nebula_keymap_capture = None;
            self.nebula_keymap_capture_preview.clear();
            self.nebula_quick_terminal_hotkey.clear();
            self.nebula_quick_hotkey_error = None;
            self.nebula_quick_hotkey_request = Some(self.nebula_quick_terminal_hotkey.clone());
            self.persist_nebula_settings();
            self.pending_update.dirty = true;
            return;
        }
        let action_row = row.saturating_sub(1);
        let Some((action, ..)) = keymap::EDITABLE_ACTIONS.get(action_row) else { return };
        keymap::clear_action(&mut self.nebula_keybinds, action);
        self.keymap_commit();
    }

    fn keymap_commit(&mut self) {
        self.nebula_keymap_capture = None;
        self.nebula_keymap_capture_preview.clear();
        self.nebula_keymap = keymap::build_bindings(&self.nebula_keybinds);
        self.persist_nebula_settings();
        self.pending_update.dirty = true;
    }

    /// 取走一次性全局快捷键更新请求，由输入层送到 Processor 的全局管理器。
    pub(crate) fn take_quick_hotkey_request(&mut self) -> Option<String> {
        self.nebula_quick_hotkey_request.take()
    }

    /// Processor 完成注册后的确认/回滚。失败时恢复磁盘与界面中的旧值，
    /// 防止设置页把未注册的组合误显示成当前快捷键。
    pub(crate) fn quick_hotkey_registration_done(
        &mut self,
        requested: &str,
        accepted: bool,
        error: Option<&str>,
        fallback: &str,
    ) {
        if accepted {
            self.nebula_quick_hotkey_error = None;
            return;
        }
        if self.nebula_quick_terminal_hotkey == requested {
            self.nebula_quick_terminal_hotkey = fallback.to_owned();
            self.persist_nebula_settings();
        }
        self.nebula_quick_hotkey_error = error.map(str::to_owned);
        self.pending_update.dirty = true;
        self.window.request_redraw();
    }

    pub(crate) fn persist_nebula_settings(&mut self) {
        settings::nebula_settings_write(&settings::NebulaRuntimeSettings {
            language: self.nebula_language_preference,
            ghost: self.nebula_ghost_enabled,
            accept: self.nebula_accept,
            completion_style: self.nebula_completion_style,
            shell: self.nebula_shell,
            shell_id: self.nebula_shell_id.clone(),
            startup_directory: self.nebula_startup_directory.clone(),
            font_family: self.nebula_font_family.clone(),
            fetch: self.nebula_fetch_enabled,
            powerline: self.nebula_powerline_enabled,
            blur: self.nebula_blur,
            keep_session: self.nebula_keep_session,
            restore_session: self.nebula_restore_session,
            resume_ai: self.nebula_resume_ai,
            tray: self.nebula_tray,
            opacity: self.nebula_window_opacity,
            background: self.nebula_background,
            background_image: self.nebula_background_image.clone(),
            background_image_opacity: self.nebula_background_image_opacity,
            background_image_fit: self.nebula_background_image_fit,
            background_image_alignment: self.nebula_background_image_alignment,
            background_image_cover_chrome: self.nebula_background_image_cover_chrome,
            font_size: Some(self.font_size.as_px() / self.window.scale_factor as f32),
            cursor_shape: self.nebula_cursor_shape,
            cursor_blink: self.nebula_cursor_blink,
            copy_on_select: self.nebula_copy_on_select,
            cjk_bold_regular: self.nebula_cjk_bold_regular,
            tabs_position: self.nebula_tabs_position,
            tab_reveal: self.nebula_tab_reveal_motion,
            density: self.nebula_density,
            new_tab_position: self.nebula_new_tab_position,
            cell_width_mode: self.nebula_cell_width_mode,
            theme: self.nebula_theme_preference,
            follow_system_theme: self.nebula_follow_system_theme,
            pinned_hosts: self.nebula_pinned_hosts.clone(),
            saved_hosts: self.nebula_saved_hosts.clone(),
            hidden_hosts: self.nebula_hidden_hosts.clone(),
            panel_resize: self.nebula_panel_resize,
            sidebar_w: self.nebula_sidebar_w,
            drawer_w: self.nebula_drawer_w,
            hosts_band: self.nebula_hosts_band,
            keybinds: self.nebula_keybinds.clone(),
            quick_terminal_hotkey: self.nebula_quick_terminal_hotkey.clone(),
            ssh_proxy_mode: self.nebula_ssh_proxy_mode,
            ssh_proxy_url: self.nebula_ssh_proxy_url.clone(),
            ssh_proxy_no_proxy: self.nebula_ssh_proxy_no_proxy.clone(),
        });
        self.nebula_settings_mtime = settings::nebula_settings_mtime();
    }

    fn reload_nebula_settings_if_changed(&mut self, config: &UiConfig) {
        let mtime = settings::nebula_settings_mtime();
        if mtime == self.nebula_settings_mtime {
            return;
        }

        let settings = settings::nebula_settings_load(config);
        self.nebula_language_preference = settings.language;
        self.nebula_language = settings.language.resolved();
        self.nebula_palette.set_language(self.nebula_language);
        let image_changed = settings.background_image != self.nebula_background_image;
        let font_changed = settings.font_family != self.nebula_font_family;
        self.nebula_theme_preference = settings.theme;
        let follow_system_changed = self.nebula_follow_system_theme != settings.follow_system_theme;
        self.nebula_follow_system_theme = settings.follow_system_theme;
        if follow_system_changed {
            self.window.set_theme(if settings.follow_system_theme {
                None
            } else {
                self.nebula_window_theme_override
            });
            if settings.follow_system_theme {
                self.nebula_system_theme =
                    system_theme_snapshot(self.nebula_system_theme, self.window.theme());
            }
        }
        let active_theme = if settings.follow_system_theme {
            self.nebula_system_theme
                .map(|system| {
                    settings.theme.for_system_appearance(matches!(system, WinitTheme::Light))
                })
                .unwrap_or(settings.theme)
        } else {
            settings.theme
        };
        if active_theme != self.nebula_theme {
            // Hand-edited theme or automatic-mode setting: apply and publish
            // it exactly like an in-panel selection would.
            self.apply_nebula_theme(active_theme);
        }
        self.nebula_ghost_enabled = settings.ghost;
        self.nebula_accept = settings.accept;
        self.nebula_completion_style = settings.completion_style;
        self.nebula_shell = settings.shell;
        self.nebula_shell_id = settings.shell_id;
        self.nebula_startup_directory = settings.startup_directory;
        self.nebula_font_family = settings.font_family;
        if font_changed {
            #[cfg(windows)]
            {
                self.nebula_font_families = self.glyph_cache.refresh_private_fonts();
                self.nebula_font_families
                    .retain(|family| family != crate::font_install::REQUIRED_FONT_FAMILY);
                self.nebula_font_families
                    .insert(0, crate::font_install::REQUIRED_FONT_FAMILY.to_owned());
            }
            let font = self.effective_font(&config.font).with_size(self.font_size);
            self.pending_update.set_font(font);
        }
        self.nebula_fetch_enabled = settings.fetch;
        self.nebula_powerline_enabled = settings.powerline;
        self.nebula_blur = settings.blur;
        self.nebula_keep_session = settings.keep_session;
        self.nebula_restore_session = settings.restore_session;
        self.nebula_resume_ai = settings.resume_ai;
        if self.nebula_tray != settings.tray {
            self.nebula_tray = settings.tray;
            crate::tray::set_enabled(settings.tray);
        }
        self.nebula_panel_resize = settings.panel_resize;
        // 手改文件把宽度调了的话，和拖拽一样要触发一次 reflow。
        let panel_dims_changed = (self.nebula_sidebar_w - settings.sidebar_w).abs() > 0.5
            || (self.nebula_drawer_w - settings.drawer_w).abs() > 0.5;
        self.nebula_sidebar_w = settings.sidebar_w;
        self.nebula_drawer_w = settings.drawer_w;
        self.nebula_hosts_band = settings.hosts_band;
        if panel_dims_changed {
            let size =
                PhysicalSize::new(self.size_info.width() as u32, self.size_info.height() as u32);
            self.pending_update.set_dimensions(size);
        }
        if self.nebula_cjk_bold_regular != settings.cjk_bold_regular {
            // 字形层策略变了：已缓存的 bold CJK 位图作废，清缓存重栅格。
            self.nebula_cjk_bold_regular = settings.cjk_bold_regular;
            self.glyph_cache.wide_bold_use_regular = settings.cjk_bold_regular;
            self.reset_glyph_cache();
        }
        self.nebula_tabs_position = settings.tabs_position;
        self.nebula_tab_reveal_motion = settings.tab_reveal;
        self.nebula_density = settings.density;
        self.nebula_new_tab_position = settings.new_tab_position;
        self.nebula_cell_width_mode = settings.cell_width_mode;
        self.nebula_window_opacity = settings.opacity;
        self.nebula_background = if settings.follow_system_theme {
            Some(active_theme.palette().term_bg)
        } else {
            settings.background
        };
        self.nebula_background_image = settings.background_image;
        self.nebula_background_image_opacity = settings.background_image_opacity;
        self.nebula_background_image_fit = settings.background_image_fit;
        self.nebula_background_image_alignment = settings.background_image_alignment;
        self.nebula_background_image_cover_chrome = settings.background_image_cover_chrome;
        // Sync the host lists too: another window shares the settings file,
        // and skipping this would let this window's next persist overwrite a
        // host that window just saved or pinned.
        self.nebula_pinned_hosts = settings.pinned_hosts;
        self.nebula_saved_hosts = settings.saved_hosts;
        self.nebula_hidden_hosts = settings.hidden_hosts;
        // Hand-edited keybind lines take effect on the next keypress; an
        // in-flight capture is dropped so it can't overwrite the file edit.
        self.nebula_keymap = keymap::build_bindings(&settings.keybinds);
        self.nebula_keybinds = settings.keybinds;
        if self.nebula_quick_terminal_hotkey != settings.quick_terminal_hotkey {
            self.nebula_quick_terminal_hotkey = settings.quick_terminal_hotkey.clone();
            self.nebula_quick_hotkey_request = Some(self.nebula_quick_terminal_hotkey.clone());
            self.nebula_quick_hotkey_error = None;
        }
        self.nebula_keymap_capture = None;
        // 代理键也参与「手改文件即生效」：下一次连接读到的就是新值，这里
        // 只需让设置页与下一次 persist 不吐回旧值。
        let proxy_changed = self.nebula_ssh_proxy_mode != settings.ssh_proxy_mode
            || self.nebula_ssh_proxy_url != settings.ssh_proxy_url
            || self.nebula_ssh_proxy_no_proxy != settings.ssh_proxy_no_proxy;
        self.nebula_ssh_proxy_mode = settings.ssh_proxy_mode;
        self.nebula_ssh_proxy_url = settings.ssh_proxy_url;
        self.nebula_ssh_proxy_no_proxy = settings.ssh_proxy_no_proxy;
        if proxy_changed {
            self.nebula_ssh_proxy_draft.clear();
            self.invalidate_proxy_test();
        }
        self.nebula_ssh_proxy_protocol = settings::manual_proxy_parts(&self.nebula_ssh_proxy_url).0;
        self.nebula_ssh_proxy_choice = self
            .nebula_local_proxies
            .iter()
            .position(|proxy| proxy.url() == self.nebula_ssh_proxy_url)
            .map(settings::ProxyChoice::Detected)
            .unwrap_or_else(|| {
                if crate::ssh_proxy::jump_target(&self.nebula_ssh_proxy_url).is_some() {
                    settings::ProxyChoice::Jump
                } else if crate::ssh_proxy::command_target(&self.nebula_ssh_proxy_url).is_some() {
                    settings::ProxyChoice::Command
                } else {
                    settings::ProxyChoice::Manual
                }
            });
        if self.nebula_ssh_proxy_mode == crate::ssh_proxy::ProxyMode::System {
            self.refresh_system_proxy_probe();
        }
        self.nebula_ssh_hosts = merge_ssh_hosts(
            &self.nebula_saved_hosts,
            &self.nebula_pinned_hosts,
            &self.nebula_hidden_hosts,
        );
        if image_changed {
            self.renderer.invalidate_background_image();
        }
        self.nebula_settings_mtime = mtime;
        self.update_window_transparency();
        self.pending_update.dirty = true;
    }

    fn draw_background_image(&mut self) {
        let Some(path) = self.nebula_background_image.as_deref() else {
            return;
        };
        let path = path.trim().trim_matches('"');
        if path.is_empty() {
            return;
        }

        // Keep PNG wallpaper loading in the renderer cache. The setting stores a
        // user path verbatim (usually `D:\...` on Windows); `cover` scaling and
        // alpha are handled by the image renderer.
        let target = if self.nebula_background_image_cover_chrome {
            (0.0, 0.0, self.size_info.width(), self.size_info.height())
        } else {
            self.terminal_card_rect()
        };
        // 卡片模式必须携带卡片圆角：矩形壁纸盖上去会吃掉终端卡的圆角。
        let clip_radius = if self.nebula_background_image_cover_chrome {
            0.0
        } else {
            (UI_SHELL_RADIUS_LOGICAL * self.window.scale_factor as f32).round()
        };
        self.renderer.draw_background_image(
            &self.size_info,
            Path::new(path),
            self.nebula_background_image_opacity,
            self.nebula_background_image_fit,
            self.nebula_background_image_alignment,
            target,
            target,
            clip_radius,
        );
    }

    /// Compose the stable frame backdrop once per frame.
    ///
    /// 层模型（2026-07-24 修订）：清屏完全透明，终端卡底永远先铺主题底
    /// 色（用户透明度），壁纸再以自身不透明度叠在其上——降低壁纸不透
    /// 明度时图片淡向主题底色（浅色主题→白、深色主题→黑），而不是透出
    /// 窗口后面的桌面（旧模型有壁纸时不画卡底，深色主题下低不透明度会
    /// 透出刺眼的白）。卡以外的壳由 chrome pass 的一体化壳层负责（同一
    /// 用户透明度）。
    /// 壳层合成色：panel 预合成在 shell_bg 上（保住面板 token 的调子），
    /// alpha 直接取用户不透明度。chrome 的条带与 backdrop 的凹角/清屏兜底
    /// **必须同源**取这一个值——各算各的迟早漂出色差接缝。
    pub(crate) fn shell_frame_color(&self) -> Rgba {
        let palette = self.nebula_theme.palette();
        let shell_alpha =
            surface_opacity::SurfaceOpacityPolicy::new(self.nebula_window_opacity).chrome;
        let pa = palette.panel.a as f32 / 255.0;
        let comp = |p: u8, b: u8| (p as f32 * pa + b as f32 * (1.0 - pa)).round() as u8;
        Rgba::new(
            comp(palette.panel.r, palette.shell_bg.r),
            comp(palette.panel.g, palette.shell_bg.g),
            comp(palette.panel.b, palette.shell_bg.b),
            (shell_alpha * 255.0).round().clamp(0.0, 255.0) as u8,
        )
    }

    fn draw_window_backdrop(&mut self, terminal_background: Rgb) {
        // rgb 兜底取壳合成色（panel-over-shell_bg）：不透明窗口下 DWM 忽略
        // alpha，尚未被壳/卡覆盖的像素本来就在壳区，取纯 shell_bg 会比
        // 条带暗一档，正是四角亮线里混进的那个杂色。
        let shell = self.shell_frame_color();
        self.renderer.clear(Rgb::new(shell.r, shell.g, shell.b), 0.0);
        {
            let (card_x, card_y, card_w, card_h) = self.terminal_card_rect();
            let scale = self.window.scale_factor as f32;
            let alpha = (self.nebula_window_opacity * 255.0).round().clamp(0.0, 255.0) as u8;
            // 与 chrome 壳层同径同 round：半径差出小数像素就是一圈错位细缝。
            let radius =
                (UI_SHELL_RADIUS_LOGICAL * scale).round().min(card_w * 0.5).min(card_h * 0.5);
            // 2026-08-09 白角根因修复：凹角补片从 chrome 壳层挪到这里、画在
            // 卡片**之前**。原先卡与补片是两条独立 AA 弧按顺序 over，弧上
            // 必然残留 i(1-i)·清屏色 的交叉项——四角浮出一圈亮线，透明窗
            // 直接漏桌面。补片先把角块铺满壳色，卡的凸圆角向「已铺满的壳」
            // 过渡，成为唯一可见 AA 边，交叉项从结构上消失。
            let mut quads = Vec::with_capacity(5);
            if radius > 0.0 && card_w > 0.0 && card_h > 0.0 {
                quads.push(UiQuad::concave_corner(card_x, card_y, radius, 0, shell));
                quads.push(UiQuad::concave_corner(
                    card_x + card_w - radius,
                    card_y,
                    radius,
                    1,
                    shell,
                ));
                quads.push(UiQuad::concave_corner(
                    card_x + card_w - radius,
                    card_y + card_h - radius,
                    radius,
                    2,
                    shell,
                ));
                quads.push(UiQuad::concave_corner(
                    card_x,
                    card_y + card_h - radius,
                    radius,
                    3,
                    shell,
                ));
            }
            quads.push(UiQuad::solid(
                card_x,
                card_y,
                card_w,
                card_h,
                radius,
                Rgba::new(
                    terminal_background.r,
                    terminal_background.g,
                    terminal_background.b,
                    alpha,
                ),
            ));
            self.renderer.draw_ui(&self.size_info, &quads);
        }

        // The image is intentionally independent of the terminal tint: its own
        // opacity means image strength, not a value that disappears at 100%
        // terminal opacity.
        self.draw_background_image();
    }

    /// Whether a wallpaper path is configured for the terminal card.
    fn has_background_image(&self) -> bool {
        self.nebula_background_image
            .as_deref()
            .map(|p| !p.trim().trim_matches('"').is_empty())
            .unwrap_or(false)
    }

    /// Sync the OS transparency flag with the user opacity slider. 壁纸不
    /// 透明度不再参与：卡底永远先铺主题底色，壁纸变淡是淡向主题色而非
    /// 透出窗口后面的桌面。
    fn update_window_transparency(&mut self) {
        let transparent = self.nebula_window_opacity < 1.0;
        self.window.set_transparent(transparent);
        #[cfg(target_os = "macos")]
        self.window.set_has_shadow(!transparent);
    }

    #[inline]
    pub fn gl_context(&self) -> &PossiblyCurrentContext {
        &self.context
    }

    pub fn make_not_current(&mut self) {
        if self.context.is_current() {
            self.context.make_not_current_in_place().expect("failed to disable context");
        }
    }

    pub fn make_current(&mut self) {
        let is_current = self.context.is_current();

        // Attempt to make the context current if it's not.
        let context_loss = if is_current {
            self.renderer.was_context_reset()
        } else {
            match self.context.make_current(&self.surface) {
                Err(err) if err.error_kind() == ErrorKind::ContextLost => {
                    info!("Context lost for window {:?}", self.window.id());
                    true
                },
                _ => false,
            }
        };

        if !context_loss {
            return;
        }

        let gl_display = self.context.display();
        let gl_config = self.context.config();
        let raw_window_handle = Some(self.window.raw_window_handle());
        let context = platform::create_gl_context(&gl_display, &gl_config, raw_window_handle)
            .expect("failed to recreate context.");

        // Drop the old context and renderer.
        unsafe {
            ManuallyDrop::drop(&mut self.renderer);
            ManuallyDrop::drop(&mut self.context);
        }

        // Activate new context.
        let context = context.treat_as_possibly_current();
        self.context = ManuallyDrop::new(context);
        self.context.make_current(&self.surface).expect("failed to reativate context after reset.");

        // Recreate renderer.
        let renderer = Renderer::new(&self.context, self.renderer_preference)
            .expect("failed to recreate renderer after reset");
        self.renderer = ManuallyDrop::new(renderer);

        // Resize the renderer.
        self.renderer.resize(&self.size_info);

        self.reset_glyph_cache();
        self.damage_tracker.frame().mark_fully_damaged();

        debug!("Recovered window {:?} from gpu reset", self.window.id());
    }

    fn swap_buffers(&self) {
        #[allow(clippy::single_match)]
        let res = match (self.surface.deref(), &self.context.deref()) {
            #[cfg(not(any(target_os = "macos", windows)))]
            (Surface::Egl(surface), PossiblyCurrentContext::Egl(context))
                if matches!(self.raw_window_handle, RawWindowHandle::Wayland(_))
                    && !self.damage_tracker.debug =>
            {
                let damage = self.damage_tracker.shape_frame_damage(self.size_info.into());
                surface.swap_buffers_with_damage(context, &damage)
            },
            (surface, context) => surface.swap_buffers(context),
        };
        if let Err(err) = res {
            debug!("error calling swap_buffers: {err}");
        }
    }

    /// Update font size and cell dimensions.
    ///
    /// This will return a tuple of the cell width and height.
    fn update_font_size(
        glyph_cache: &mut GlyphCache,
        config: &UiConfig,
        font: &Font,
        cell_width_mode: settings::CellWidthMode,
    ) -> (f32, f32) {
        let _ = glyph_cache.update_font_size(font);

        // Compute new cell sizes.
        let cell_dimensions =
            compute_cell_size(config, &glyph_cache.font_metrics(), cell_width_mode);

        // The built-in box-drawing / Powerline glyphs fill exactly the
        // effective cell width; pin it so they stop re-flooring the advance
        // (a 1px drift under the relaxed mode that splits lines into dashes).
        glyph_cache.set_cell_width(cell_dimensions.0 as usize);

        cell_dimensions
    }

    /// Re-derive the OS-enforced window floor from the current cell size and
    /// chrome, so the grid can never be dragged below
    /// [`SizeInfo::MIN_USABLE_COLUMNS`].
    ///
    /// Must be re-applied whenever the cell size or sidebar width changes: a
    /// floor computed for a 7px cell stops protecting anything once the user
    /// zooms to a 21px one.
    #[cfg(windows)]
    fn apply_min_window_size(&self, config: &UiConfig, cell_width: f32, cell_height: f32) {
        apply_min_window_size(&self.window, config, cell_width, cell_height, self.nebula_sidebar_w);
    }

    /// Reset glyph cache.
    fn reset_glyph_cache(&mut self) {
        let cache = &mut self.glyph_cache;
        self.renderer.with_loader(|mut api| {
            cache.reset_glyph_cache(&mut api);
        });
    }

    // XXX: this function must not call to any `OpenGL` related tasks. Renderer updates are
    // performed in [`Self::process_renderer_update`] right before drawing.
    //
    /// Process update events.
    pub fn handle_update<T>(
        &mut self,
        // Grid resizes are committed together with the PTY by the window
        // context (leading edge / settle); the handle stays in the signature
        // so the call sites don't churn if an immediate path returns.
        _terminal: &mut Term<T>,
        // PTY resizes are deferred to the settle timer (see
        // `nebula_pty_resize_pending`); the handle stays in the signature so
        // the call sites don't churn if an immediate path returns.
        _pty_resize_handle: &mut dyn OnResize,
        message_buffer: &MessageBuffer,
        search_state: &mut SearchState,
        config: &UiConfig,
    ) where
        T: EventListener,
    {
        let pending_update = mem::take(&mut self.pending_update);

        let (mut cell_width, mut cell_height) =
            (self.size_info.cell_width(), self.size_info.cell_height());

        if pending_update.font().is_some() || pending_update.cursor_dirty() {
            let renderer_update = self.pending_renderer_update.get_or_insert(Default::default());
            renderer_update.clear_font_cache = true
        }

        // Update font size and cell dimensions.
        if let Some(font) = pending_update.font() {
            let cell_width_mode = self.nebula_cell_width_mode;
            let cell_dimensions =
                Self::update_font_size(&mut self.glyph_cache, config, font, cell_width_mode);
            cell_width = cell_dimensions.0;
            cell_height = cell_dimensions.1;

            info!("Cell size: {cell_width} x {cell_height}");

            // The window floor is derived from the cell size, so it has to be
            // re-derived here or zooming in would leave the old (smaller) floor
            // in place and reopen the narrow-collapse hole.
            #[cfg(windows)]
            self.apply_min_window_size(config, cell_width, cell_height);

            // Every zoom / font / DPI change funnels through a font update,
            // so this is the single point where the UI font role can go
            // stale.
            self.refresh_ui_font(config);

            // Mark entire terminal as damaged since glyph size could change without cell size
            // changes.
            self.damage_tracker.frame().mark_fully_damaged();
        }

        let (mut width, mut height) = (self.size_info.width(), self.size_info.height());
        if let Some(dimensions) = pending_update.dimensions() {
            width = dimensions.width as f32;
            height = dimensions.height as f32;
        }

        let padding = config.window.padding(self.window.scale_factor as f32);
        let chrome = chrome_reserve(self.window.scale_factor as f32);

        let scale = self.window.scale_factor as f32;
        let content_pad = content_pad_x(scale);
        let sidebar = sidebar_width(scale, self.nebula_sidebar_collapsed, self.nebula_sidebar_w);
        // The file/git drawer occupies real layout space: the grid cedes its
        // width (plus the window margin) on the right, exactly like the left
        // sidebar reserve — it does not float over the terminal.
        let drawer = if self.nebula_side_panel.open {
            ((self.nebula_drawer_w * scale).min(width * 0.42) + 8.0 * scale).round()
        } else {
            0.0
        };
        let mut new_size = SizeInfo::new_fully_asymmetric(
            width,
            height,
            cell_width,
            cell_height,
            padding.0 + content_pad + sidebar,
            padding.0 + content_pad + drawer,
            padding.1 + chrome,
            padding.1 + bottom_content_reserve(scale),
        );

        // Update number of column/lines in the viewport.
        let search_active = search_state.history_index.is_some();
        let message_bar_lines = message_buffer.message().map_or(0, |m| m.text(&new_size).len());
        let search_lines = usize::from(search_active);
        new_size.reserve_lines(message_bar_lines + search_lines);

        // Update resize increments.
        if config.window.resize_increments {
            let increments = self
                .window
                .allows_drag_resize()
                .then_some(PhysicalSize::new(cell_width, cell_height));
            self.window.set_resize_increments(increments);
        }

        // Update the visible terminal viewport when its dimensions have changed.
        if self.size_info.screen_lines() != new_size.screen_lines
            || self.size_info.columns() != new_size.columns()
        {
            // Defer the PTY resize to the settle timer instead of notifying
            // per tick: the in-box ConPTY repaints its entire viewport on
            // every resize, so drag-resizing would flood the scrollback with
            // dozens of shredded repaints (and TUIs like Claude Code redraw
            // storms).  The window context commits the grid and ConPTY
            // together at the leading/trailing edges; until then rendering is
            // clipped to the last committed grid, so both sides retain the
            // same reflow history.
            self.nebula_pty_resize_pending = true;

            // Resize damage tracking.
            self.damage_tracker.resize(new_size.screen_lines(), new_size.columns());

            // Flash a transient "cols × rows" HUD, skipping the first (startup)
            // resize so nothing flashes when the window is first created.
            if self.nebula_resize_hud_armed {
                self.nebula_resize_hud =
                    Some(ResizeHud::new(new_size.columns(), new_size.screen_lines()));
            }
            self.nebula_resize_hud_armed = true;
            nebula_link_log(format!(
                "viewport_resize {}x{} px={width}x{height} pad_x={} pad_r={} pad_y={} \
                 cell={cell_width}x{cell_height} drawer={drawer} sidebar={sidebar} \
                 reserved={}",
                new_size.columns(),
                new_size.screen_lines(),
                new_size.padding_x(),
                new_size.padding_right(),
                new_size.padding_y(),
                message_bar_lines + search_lines,
            ));
        }

        // Check if dimensions have changed.
        if new_size != self.size_info {
            // Queue renderer update.
            let renderer_update = self.pending_renderer_update.get_or_insert(Default::default());
            renderer_update.resize = true;

            // Clear focused search match.
            search_state.clear_focused_match();
        }
        self.size_info = new_size;
    }

    // NOTE: Renderer updates are split off, since platforms like Wayland require resize and other
    // OpenGL operations to be performed right before rendering. Otherwise they could lock the
    // back buffer and render with the previous state. This also solves flickering during resizes.
    //
    /// Update the state of the renderer.
    pub fn process_renderer_update(&mut self) {
        let renderer_update = match self.pending_renderer_update.take() {
            Some(renderer_update) => renderer_update,
            _ => return,
        };

        // Resize renderer.
        if renderer_update.resize {
            let width = NonZeroU32::new(self.size_info.width() as u32).unwrap();
            let height = NonZeroU32::new(self.size_info.height() as u32).unwrap();
            self.surface.resize(&self.context, width, height);
        }

        // Ensure we're modifying the correct OpenGL context.
        self.make_current();

        if renderer_update.clear_font_cache {
            self.reset_glyph_cache();
        }

        self.renderer.resize(&self.size_info);

        info!("Padding: {} x {}", self.size_info.padding_x(), self.size_info.padding_y());
        info!("Width: {}, Height: {}", self.size_info.width(), self.size_info.height());
    }

    /// Draw the screen.
    ///
    /// A reference to Term whose state is being drawn must be provided.
    ///
    /// This call may block if vsync is enabled.
    /// Render a single terminal into the region described by `view`.
    ///
    /// This paints grid cells, cursor, overlays (search/IME/message bar) and the
    /// inline ghost suggestion, but it does NOT clear (unless `clear_first`),
    /// draw the window chrome, or present — those are the caller's job so that
    /// multiple panes can share one frame. `force_focus` overrides the terminal's
    /// own focus state for split panes (`None` keeps the real window focus).
    #[allow(clippy::too_many_arguments)]
    fn draw_pane<T: EventListener>(
        &mut self,
        mut terminal: MutexGuard<'_, Term<T>>,
        message_buffer: &MessageBuffer,
        config: &UiConfig,
        search_state: &mut SearchState,
        pane_state: &mut NebulaPaneState,
        view: SizeInfo,
        force_focus: Option<bool>,
        clear_first: bool,
    ) {
        // Override focus for split panes so the unfocused side shows a hollow
        // cursor; in single-pane mode keep the real window focus state.
        if let Some(focused) = force_focus {
            terminal.is_focused = focused;
        }

        // 把设置页的光标默认值同步进每一个被渲染的终端。事件路径只覆盖
        // "当前聚焦"的那一个 Term，新建 tab、分屏或后台 pane 都会漏掉；
        // set_default_cursor_style 内部有相等短路，逐帧调用无重绘代价。
        terminal.set_default_cursor_style(self.nebula_default_cursor_style());

        // Tell the renderer the full window height so pane viewports flip
        // correctly into OpenGL's bottom-left origin — matters for top/bottom
        // splits, where panes occupy different vertical bands of the window.
        self.renderer.set_window_height(self.size_info.height());

        // Collect renderable content before the terminal is dropped.
        let custom_background = self.nebula_background;
        let clickable_matches = hint::visible_clickable_matches(&terminal, config);
        let mut content = RenderableContent::new(config, self, &terminal, search_state, &view);
        let mut grid_cells = Vec::new();
        let mut grid_pad_bg = None;
        for cell in &mut content {
            if grid_pad_bg.is_none() && cell.bg_alpha > 0.0 {
                grid_pad_bg = Some(cell.bg);
            }
            grid_cells.push(cell);
        }
        let selection_range = content.selection_range();
        nebula_debug_log(format!(
            "render_pane clear_first={clear_first} view={}x{} pad=({:.0},{:.0},{:.0},{:.0}) selection={selection_range:?}",
            view.width(),
            view.height(),
            view.padding_x(),
            view.padding_right(),
            view.padding_y(),
            view.padding_bottom(),
        ));
        let foreground_color = content.color(NamedColor::Foreground as usize);
        let background_color =
            custom_background.unwrap_or_else(|| content.color(NamedColor::Background as usize));
        let display_offset = content.display_offset();
        let viewport_origin = content.viewport_origin();
        let cursor = content.cursor();

        let cursor_point = terminal.grid().cursor.point;
        // Ghost text is suppressed on the alt screen (vim/less/etc.).
        let alt_screen = terminal.mode().contains(TermMode::ALT_SCREEN);
        let total_lines = terminal.grid().total_lines();
        let metrics = self.glyph_cache.font_metrics();
        let size_info = view;

        let vi_mode = terminal.mode().contains(TermMode::VI);
        let vi_cursor_point = if vi_mode { Some(terminal.vi_mode_cursor.point) } else { None };
        #[cfg(windows)]
        let line_override = if alt_screen || vi_mode || search_state.regex().is_some() {
            None
        } else {
            nebula_input_from_raw_grid(
                &terminal,
                cursor_point,
                &pane_state.line_buf,
                &pane_state.suggest_env,
            )
        };
        #[cfg(windows)]
        let row_preview = if alt_screen || vi_mode || search_state.regex().is_some() {
            None
        } else {
            Some(nebula_raw_grid_row_preview(&terminal, cursor_point))
        };

        // 打字（含 IME 组词）不影响网格内容，扫描保持开启；一旦这里随
        // preedit 关断，中文输入的每次拼音组合都会让全部公式闪回原文。
        //
        // 扫描不按 AI CLI 进程名门控：WSL/SSH 中只能看到 wsl.exe/ssh.exe。
        // 四类标准定界符使用同一内容判定；Vi、搜索和选区仍由终端接管。
        let terminal_math_overlays =
            if !vi_mode && search_state.regex().is_none() && selection_range.is_none() {
                // 光标所在逻辑行是活动输入，扫描必须放过它，否则正在敲的
                // 命令会被当成公式替换掉。备用屏幕里同样要放过：编辑器
                // （vim/nvim 看 .tex/.md）的光标就压在你要改的那一行上，
                // 把它换成渲染图等于让人没法编辑自己的源码。
                let visible_cursor = term::point_to_viewport_from(viewport_origin, cursor_point)
                    .filter(|point| {
                        point.line < view.screen_lines() && point.column.0 < view.columns()
                    });
                terminal_math::scan_visible(
                    &mut pane_state.terminal_math,
                    &terminal,
                    &view,
                    &grid_cells,
                    alt_screen,
                    visible_cursor,
                    foreground_color,
                    |_| true,
                )
            } else {
                Vec::new()
            };
        let math_pixel_size = self.glyph_cache.font_size.as_px();
        let math_pixels_per_point = crate::math::pixels_per_point(self.window.scale_factor as f32);
        let prepared_math = terminal_math::prepare_overlays(
            &mut pane_state.terminal_math,
            &terminal_math_overlays,
            &view,
            math_pixel_size,
            math_pixels_per_point,
        );
        let math_coverage =
            terminal_math::CoverageMask::build(&terminal_math_overlays, &prepared_math);
        pane_state.terminal_math.update_projection(&terminal_math_overlays, &prepared_math, true);
        let frame_images = inline_image::capture(
            &terminal,
            &mut pane_state.inline_images,
            &view,
            &pane_state.terminal_math,
        );

        // Add damage from the terminal, keeping a pane-local copy: the shared
        // tracker gets flooded with a full-window mark every frame further
        // down, so "did the grid actually change?" (hint invalidation) must
        // be judged from the terminal's own report captured here.
        let mut term_damage_full = false;
        let mut term_damage_lines = Vec::new();
        match terminal.damage() {
            TermDamage::Full => {
                term_damage_full = true;
                self.damage_tracker.frame().mark_fully_damaged();
            },
            TermDamage::Partial(damaged_lines) => {
                for damage in damaged_lines {
                    self.damage_tracker.frame().damage_line(damage);
                    term_damage_lines.push(damage);
                }
            },
        }
        terminal.reset_damage();

        // Drop terminal as early as possible to free lock.
        drop(terminal);

        // Invalidate highlighted hints if grid has changed. Only the pane
        // that owns the hover may judge that: `highlighted_hint` is hit-tested
        // against the focused pane, so a background pane's output (build log,
        // `top`) must not tear down the foreground's highlight.
        if force_focus != Some(false) {
            self.validate_hint_highlights(viewport_origin, term_damage_full, &term_damage_lines);
        }

        self.nebula_frame_images.extend(frame_images);

        // Refresh the inline ghost-text suggestion. On Windows the input is read
        // off the grid (screen truth, never desyncs); elsewhere the tracked
        // `line_buf` is used. Only on the primary screen, never during vi/search
        // overlays.
        if alt_screen || vi_mode || search_state.regex().is_some() {
            pane_state.completion_popup_requested = false;
            pane_state.clear_completion_hints();
        } else {
            #[cfg(windows)]
            {
                // No prompt arrow before the cursor (or a mid-line edit) means we
                // cannot trust a hint here — clear it rather than guess.
                if !pane_state.line_buf.is_empty()
                    || line_override.as_ref().is_some_and(|s| !s.is_empty())
                {
                    nebula_debug_log(format!(
                        "grid_input cwd={:?} line_buf={:?} raw={:?} cursor=line:{} col:{} row={:?}",
                        pane_state.cwd,
                        pane_state.line_buf,
                        line_override,
                        cursor_point.line.0,
                        cursor_point.column.0,
                        row_preview
                    ));
                }
                match line_override {
                    Some(line) => {
                        pane_state.screen_line = line.clone();
                        self.nebula_update_suggestion(pane_state, Some(line));
                    },
                    None => {
                        pane_state.screen_line.clear();
                        pane_state.completion_popup_requested = false;
                        pane_state.clear_completion_hints();
                    },
                }
            }
            #[cfg(not(windows))]
            self.nebula_update_suggestion(pane_state, None);
        }

        // Add damage from nebula's UI elements overlapping terminal.

        // Nebula always redraws and presents the full window: the chrome
        // (clock, ambient glow, gradient border) is painted every frame, and
        // partial damage would leave terminal content (prompt, scrollback)
        // stale after the window is occluded or sent to the background.
        let _ = (self.visual_bell.intensity(), self.hint_state.active(), search_state.regex());
        self.damage_tracker.frame().mark_fully_damaged();
        self.damage_tracker.next_frame().mark_fully_damaged();

        let vi_cursor_viewport_point = vi_cursor_point.and_then(|cursor| {
            term::point_to_viewport_from(viewport_origin, cursor).filter(|point| {
                point.line < size_info.screen_lines() && point.column.0 < size_info.columns()
            })
        });
        self.damage_tracker.damage_vi_cursor(vi_cursor_viewport_point);
        self.damage_tracker.damage_selection(selection_range, display_offset);

        // Make sure this window's OpenGL context is active. The caller is
        // expected to have already activated it; calling again is cheap and
        // keeps `draw_pane` safe to invoke standalone.
        self.make_current();

        // Only the first pane of a frame clears the whole window; subsequent
        // panes paint on top of the shared, already-cleared backdrop.
        if clear_first {
            // Layer model: the window clears to the opaque shell color (the
            // chrome backdrop), then the terminal is painted as a rounded
            // `term_bg` card floating on it. Default-background cells draw no
            // background of their own (bg_alpha == 0), so they show the card.
            nebula_debug_log(format!(
                "render_clear path=pane window={}x{} alpha={:.3}",
                self.size_info.width(),
                self.size_info.height(),
                self.nebula_window_opacity,
            ));
            self.draw_window_backdrop(background_color);
        }

        // 分屏渲染时每个 pane 都有独立的 viewport/projection；否则右侧内容会沿用上一帧
        // 或左侧 pane 的坐标系，最终叠到左边而不是显示在右边。
        self.renderer.resize(&size_info);

        let mut lines = RenderLines::new();

        // Optimize loop hint comparator.
        let has_highlighted_hint =
            self.highlighted_hint.is_some() || self.vi_highlighted_hint.is_some();

        // Draw grid.
        let mut powerline_icons = Vec::new();
        {
            let _sampler = self.meter.sampler();

            // Ensure macOS hasn't reset our viewport.
            #[cfg(target_os = "macos")]
            self.renderer.set_viewport(&size_info);

            let glyph_cache = &mut self.glyph_cache;
            let highlighted_hint = &self.highlighted_hint;
            let vi_highlighted_hint = &self.vi_highlighted_hint;
            let damage_tracker = &mut self.damage_tracker;
            let mut clickable_index = 0usize;

            let cells = grid_cells.into_iter().filter_map(|mut cell| {
                let source_point = cell.point;
                // Hide formula source glyphs while retaining each terminal
                // cell's resolved background.
                let formula_source =
                    !math_coverage.is_empty() && math_coverage.covers(source_point);
                if formula_source {
                    cell.character = ' ';
                    cell.flags.remove(Flags::ALL_UNDERLINES | Flags::STRIKEOUT);
                    cell.extra = None;
                }
                // 这里只改 RenderableCell 副本的屏幕列，terminal grid 中的
                // 源列始终不动；宽字符、背景和装饰随后都会读取同一个 point。
                cell.point = if formula_source {
                    pane_state
                        .terminal_math
                        .project_formula_background(source_point, size_info.columns())?
                } else {
                    pane_state.terminal_math.project_cell(source_point, size_info.columns())?
                };
                match cell.character {
                    NEBULA_FOLDER_ICON_MARKER => {
                        powerline_icons.push(NebulaPowerlineIcon {
                            kind: NebulaPowerlineIconKind::Folder,
                            point: cell.point,
                        });
                        cell.character = ' ';
                    },
                    NEBULA_GIT_BRANCH_ICON_MARKER => {
                        powerline_icons.push(NebulaPowerlineIcon {
                            kind: NebulaPowerlineIconKind::GitBranch,
                            point: cell.point,
                        });
                        cell.character = ' ';
                    },
                    _ => (),
                }

                let point = term::viewport_to_point_from(viewport_origin, source_point);
                while clickable_matches
                    .get(clickable_index)
                    .is_some_and(|bounds| bounds.end() < &point)
                {
                    clickable_index += 1;
                }
                let is_clickable = clickable_matches
                    .get(clickable_index)
                    .is_some_and(|bounds| bounds.contains(&point));
                if is_clickable {
                    // 点击目标的虚线直接继承每个 cell 的文字色；不能统一成主题色，
                    // 否则 ls 的目录/可执行文件颜色语义会被下划线悄悄抹平。
                    cell.flags.remove(Flags::ALL_UNDERLINES);
                    cell.flags.insert(Flags::DASHED_UNDERLINE);
                    cell.underline = cell.fg;
                }

                // Underline hints hovered by mouse or vi mode cursor. Persistent
                // clickable ranges stay dashed; other hint states retain the
                // stronger solid underline used by keyboard/vi highlighting.
                if has_highlighted_hint {
                    let hyperlink = cell.extra.as_ref().and_then(|extra| extra.hyperlink.as_ref());

                    let should_highlight = |hint: &Option<HintMatch>| {
                        hint.as_ref().is_some_and(|hint| hint.should_highlight(point, hyperlink))
                    };
                    if should_highlight(highlighted_hint) || should_highlight(vi_highlighted_hint) {
                        damage_tracker.frame().damage_point(source_point);
                        if !is_clickable {
                            cell.flags.insert(Flags::UNDERLINE);
                        }
                    }
                }

                // Update underline/strikeout.
                lines.update(&cell);

                Some(cell)
            });
            self.renderer.draw_cells(&size_info, glyph_cache, cells);
        }

        let mut rects = lines.rects(&metrics, &size_info);

        if alt_screen {
            if let Some(pad_bg) = grid_pad_bg {
                let (_, card_y, _, card_h) = self.terminal_card_rect();
                let x = size_info.padding_x();
                let w = size_info.width() - size_info.padding_x() - size_info.padding_right();
                // 备用屏幕会给整张网格着色。补齐背景时只能填当前 Pane 的边缘；
                // 下方 Pane 若从整张卡片顶部开始填，会在最后绘制时盖住上方 Pane。
                for (y, height) in
                    alt_screen_vertical_padding_bands(&self.size_info, &size_info, card_y, card_h)
                        .into_iter()
                        .flatten()
                {
                    rects.push(RenderRect::new(x, y, w, height, pad_bg, 1.0));
                }
            }
        }

        if let Some(vi_cursor_point) = vi_cursor_point {
            // Indicate vi mode by showing the cursor's position in the top right corner.
            let line = (-vi_cursor_point.line.0 + size_info.bottommost_line().0) as usize;
            let obstructed_column = Some(vi_cursor_point)
                .filter(|point| point.line == -(display_offset as i32))
                .map(|point| point.column);
            self.draw_line_indicator(config, total_lines, obstructed_column, line);
        } else if search_state.regex().is_some() {
            // Show current display offset in vi-less search to indicate match position.
            self.draw_line_indicator(config, total_lines, None, display_offset);
        };

        // Draw cursor.
        rects.extend(cursor.rects(&size_info, config.cursor.thickness()));

        // Push visual bell after url/underline/strikeout rects.
        let visual_bell_intensity = self.visual_bell.intensity();
        if visual_bell_intensity != 0. {
            let visual_bell_rect = RenderRect::new(
                0.,
                0.,
                size_info.width(),
                size_info.height(),
                config.bell.color,
                visual_bell_intensity as f32,
            );
            rects.push(visual_bell_rect);
        }

        // Handle IME positioning and search bar rendering.
        let ime_position = match search_state.regex() {
            Some(regex) => {
                let search_label = match search_state.direction() {
                    Direction::Right => FORWARD_SEARCH_LABEL,
                    Direction::Left => BACKWARD_SEARCH_LABEL,
                };

                let search_text = Self::format_search(regex, search_label, size_info.columns());

                // Render the search bar.
                self.draw_search(config, &search_text);

                // Draw search bar cursor.
                let line = size_info.screen_lines();
                let column = Column(search_text.chars().count() - 1);

                // Add cursor to search bar if IME is not active.
                if self.ime.preedit().is_none() {
                    let fg = config.colors.footer_bar_foreground();
                    let shape = CursorShape::Underline;
                    let cursor_width = NonZeroU32::new(1).unwrap();
                    let cursor =
                        RenderableCursor::new(Point::new(line, column), shape, fg, cursor_width);
                    rects.extend(cursor.rects(&size_info, config.cursor.thickness()));
                }

                Some(Point::new(line, column))
            },
            None => {
                let num_lines = size_info.screen_lines();
                match vi_cursor_viewport_point {
                    None => term::point_to_viewport_from(viewport_origin, cursor_point).filter(
                        |point| point.line < num_lines && point.column.0 < size_info.columns(),
                    ),
                    point => point,
                }
            },
        };

        // Handle IME.
        if self.ime.is_enabled() {
            if let Some(point) = ime_position {
                let (fg, bg) = if search_state.regex().is_some() {
                    (config.colors.footer_bar_foreground(), config.colors.footer_bar_background())
                } else {
                    (foreground_color, background_color)
                };

                self.draw_ime_preview(point, fg, bg, &mut rects, config);
            }
        }

        if let Some(message) = message_buffer.message() {
            let search_offset = usize::from(search_state.regex().is_some());
            let text = message.text(&size_info);

            // Create a new rectangle for the background.
            let start_line = size_info.screen_lines() + search_offset;
            let bar = message_bar::message_bar_rect(&size_info, search_offset != 0);

            let bg = match message.ty() {
                MessageType::Error => config.colors.normal.red,
                MessageType::Warning => config.colors.normal.yellow,
            };

            let x = bar.x as i32;
            let y = bar.y as i32;
            let width = bar.width as i32;
            let height = bar.height as i32;
            let message_bar_rect = RenderRect::new(bar.x, bar.y, bar.width, bar.height, bg, 1.);

            // Push message_bar in the end, so it'll be above all other content.
            rects.push(message_bar_rect);

            // Always damage message bar, since it could have messages of the same size in it.
            self.damage_tracker.frame().add_viewport_rect(&size_info, x, y, width, height);

            // Draw rectangles.
            self.renderer.draw_rects(&size_info, &metrics, rects);

            // Relay messages to the user.
            let glyph_cache = &mut self.glyph_cache;
            let fg = config.colors.primary.background;
            for (i, message_text) in text.iter().enumerate() {
                let point = Point::new(start_line + i, Column(0));
                self.renderer.draw_string(
                    point,
                    fg,
                    bg,
                    message_text.chars(),
                    &size_info,
                    glyph_cache,
                );
            }

            // 关闭按钮交给 chrome pass 自绘：这里是终端文字管线，画不了圆角
            // 底和图标墨迹。发布几何 + 墨色，`draw_message_close` 随后照着画，
            // 与 `message_close_button_rect` 共用同一份矩形。
            self.nebula_message_close =
                message_bar::message_close_button_rect(&size_info, search_offset != 0)
                    .map(|rect| ((rect.x, rect.y, rect.width, rect.height), fg));
        } else {
            self.nebula_message_close = None;
            self.nebula_message_close_hover = false;
            // Draw rectangles.
            self.renderer.draw_rects(&size_info, &metrics, rects);
        }

        terminal_math::draw_overlays(
            &mut self.renderer,
            &mut self.glyph_cache,
            &mut pane_state.terminal_math,
            &terminal_math_overlays,
            &prepared_math,
            &size_info,
            math_pixels_per_point,
        );

        self.draw_powerline_icons(&powerline_icons, size_info);
        // `draw_powerline_icons` uses the full-window UI renderer and restores
        // a full-window viewport; bind the pane projection again before drawing
        // the inline ghost suggestion.
        self.renderer.resize(&size_info);

        // Draw inline ghost-text autosuggestion directly after the cursor,
        // once everything else for the cell row is on screen. The color is
        // the theme's faintest ink (not a fixed gray), so on light themes it
        // stays clearly weaker than the near-black real input instead of
        // colliding with it.
        if !pane_state.suggestion.is_empty() && self.ime.preedit().is_none() {
            if let Some(point) = term::point_to_viewport_from(viewport_origin, cursor_point)
                .filter(|p| p.line < size_info.screen_lines() && p.column.0 < size_info.columns())
            {
                let avail = size_info.columns() - point.column.0;
                let ghost: String = pane_state.suggestion.chars().take(avail).collect();
                let ghost_fg = self.nebula_theme.skin().ink_faint;
                let glyph_cache = &mut self.glyph_cache;
                self.renderer.draw_string(
                    point,
                    ghost_fg,
                    background_color,
                    ghost.chars(),
                    &size_info,
                    glyph_cache,
                );
            }
        }

        // Popup-style completion list (弹窗补齐): candidate rows anchored to
        // the prompt cursor, keyboard-selected. Mutually exclusive with the
        // ghost above by construction; same IME suppression.
        if !pane_state.completion_items.is_empty() && self.ime.preedit().is_none() {
            if let Some(anchor) = term::point_to_viewport_from(viewport_origin, cursor_point)
                .filter(|p| p.line < size_info.screen_lines() && p.column.0 < size_info.columns())
            {
                self.draw_completion_popup(
                    &pane_state.completion_items,
                    pane_state.completion_selected,
                    anchor,
                    &size_info,
                    background_color,
                );
            }
        }

        self.draw_render_timer(config);

        // Draw hyperlink uri preview.
        if has_highlighted_hint {
            let cursor_point = vi_cursor_point.or(Some(cursor_point));
            self.draw_hyperlink_preview(config, cursor_point, viewport_origin);
        }

        // Overlay scrollbar on the right edge while scrolled into history.
        self.draw_scrollbar(&size_info, display_offset, total_lines);
    }

    /// Draw the screen for a single, full-window terminal.
    ///
    /// A reference to the Term whose state is being drawn must be provided.
    /// This call may block if vsync is enabled.
    pub fn draw<T: EventListener>(
        &mut self,
        terminal: MutexGuard<'_, Term<T>>,
        scheduler: &mut Scheduler,
        message_buffer: &MessageBuffer,
        config: &UiConfig,
        search_state: &mut SearchState,
        pane_state: &mut NebulaPaneState,
    ) {
        let view = self.size_info;
        self.make_current();
        self.reload_nebula_settings_if_changed(config);
        // 光标聚焦态以 winit 的窗口焦点为唯一权威：`Term::is_focused` 是由
        // Focused 事件维护的缓存，只写"当时聚焦"的那一个 Term——切 tab /
        // 分屏又并回后残留旧值，表现为聚焦窗口里光标随机空心、不闪。每帧
        // 用真实焦点覆盖，残留状态无处藏身。
        self.draw_pane(
            terminal,
            message_buffer,
            config,
            search_state,
            pane_state,
            view,
            Some(self.window.has_focus()),
            true,
        );
        self.present_frame(scheduler);
    }

    /// Begin a multi-pane frame: bind the GL context and refresh themed
    /// settings before the per-pane draws.
    pub fn begin_pane_frame(&mut self, config: &UiConfig) {
        self.reload_nebula_settings_if_changed(config);
        self.make_current();
    }

    /// Draw a document-viewer tab's frame: the shell backdrop and terminal
    /// card exactly like a pane frame (same layer model), then the document
    /// instead of a grid, then the normal chrome via `present_frame`.
    pub fn draw_doc_frame(
        &mut self,
        doc: &mut markdown_view::DocView,
        _view: SizeInfo,
        scheduler: &mut Scheduler,
    ) {
        self.renderer.set_window_height(self.size_info.height());

        nebula_debug_log(format!(
            "render_clear path=document window={}x{} alpha={:.3}",
            self.size_info.width(),
            self.size_info.height(),
            self.nebula_window_opacity,
        ));
        let card_bg = self.nebula_background.unwrap_or(self.colors[NamedColor::Background]);
        self.draw_window_backdrop(card_bg);
        let scale = self.window.scale_factor as f32;
        let area = self.doc_view_area();
        let skin = self.nebula_theme.skin();
        let size = self.size_info;
        markdown_view::draw(
            doc,
            &mut self.renderer,
            &mut self.glyph_cache,
            &size,
            &skin,
            area,
            scale,
            doc.scrollbar_hover(),
        );

        self.present_frame(scheduler);
    }

    pub fn draw_image_frame(
        &mut self,
        image: &image_viewer::ImageView,
        _view: SizeInfo,
        scheduler: &mut Scheduler,
    ) {
        self.renderer.set_window_height(self.size_info.height());
        let card_bg = self.nebula_background.unwrap_or(self.colors[NamedColor::Background]);
        self.draw_window_backdrop(card_bg);
        let scale = self.window.scale_factor as f32;
        let area = self.image_view_area();
        image.draw(&mut self.renderer, &self.size_info, area, scale);
        self.present_frame(scheduler);
    }

    /// Draw the Settings special tab. Its controls are emitted by the chrome
    /// pass so they retain the same hit geometry and icon texture pipeline as
    /// the rest of Nebula, but the base is a normal tab content card.
    pub fn draw_settings_frame(&mut self, scheduler: &mut Scheduler) {
        self.renderer.set_window_height(self.size_info.height());

        nebula_debug_log(format!(
            "render_clear path=settings window={}x{} alpha={:.3}",
            self.size_info.width(),
            self.size_info.height(),
            self.nebula_window_opacity,
        ));
        let card_bg = self.nebula_background.unwrap_or(self.colors[NamedColor::Background]);
        self.draw_window_backdrop(card_bg);

        self.present_frame(scheduler);
    }

    /// Draw one pane of a multi-pane layout into `view`. `clear_first` clears
    /// the whole window before the first pane; later panes paint on top.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_pane_view<T: EventListener>(
        &mut self,
        terminal: MutexGuard<'_, Term<T>>,
        message_buffer: &MessageBuffer,
        config: &UiConfig,
        search_state: &mut SearchState,
        pane_state: &mut NebulaPaneState,
        view: SizeInfo,
        focused: bool,
        clear_first: bool,
    ) {
        self.draw_pane(
            terminal,
            message_buffer,
            config,
            search_state,
            pane_state,
            view,
            Some(focused),
            clear_first,
        );
    }

    /// Overlay split chrome over the drawn panes: dim every unfocused pane and
    /// paint divider hairlines. Rectangles are screen-space `(x, y, w, h)` with
    /// a top-left origin. Focus reads as a brightness difference
    /// `unfocused-split-opacity`) rather than an outline.
    pub fn draw_split_overlays(
        &mut self,
        dim_rects: &[(f32, f32, f32, f32)],
        divider_rects: &[(f32, f32, f32, f32)],
    ) {
        let palette = self.nebula_theme.palette();
        let veil = Rgba::new(0, 0, 0, 0).with_alpha(NEBULA_UNFOCUSED_SPLIT_DIM);
        let line_color = palette.edge_l.with_alpha(0.35);

        let mut quads: Vec<UiQuad> = Vec::with_capacity(dim_rects.len() + divider_rects.len() + 1);
        for &(x, y, w, h) in dim_rects {
            if w > 0.0 && h > 0.0 {
                quads.push(UiQuad::solid(x, y, w, h, 0.0, veil));
            }
        }
        for &(x, y, w, h) in divider_rects {
            if w > 0.0 && h > 0.0 {
                quads.push(UiQuad::solid(x, y, w, h, 0.0, line_color));
            }
        }

        // Freshly split pane slides in: a bg-coloured cover anchored at the
        // pane's far edge shrinks away over ~160ms (ease-out), so the new pane
        // wipes in from the divider instead of popping. Timestamp-derived, no
        // per-frame allocation (same discipline as the quick-terminal slide).
        if let Some(mut reveal) = self.nebula_split_reveal {
            reveal.motion.step(self.ui_animations.frame());
            let e = reveal.motion.value();
            if !reveal.motion.is_active() {
                self.nebula_split_reveal = None;
            } else {
                self.nebula_split_reveal = Some(reveal);
                let (x, y, w, h) = reveal.rect;
                let bg = self.nebula_background.unwrap_or(Rgb::new(15, 17, 26));
                let cover = Rgba::new(bg.r, bg.g, bg.b, 255);
                let (cx, cy, cw, chh) = match reveal.direction {
                    SplitDirection::LeftRight => (x + w * e, y, w * (1.0 - e), h),
                    SplitDirection::TopBottom => (x, y + h * e, w, h * (1.0 - e)),
                };
                if cw > 0.5 && chh > 0.5 {
                    quads.push(UiQuad::solid(cx, cy, cw, chh, 0.0, cover));
                }
                self.window.request_redraw();
            }
        }

        self.renderer.draw_ui(&self.size_info, &quads);
    }

    /// Finish a multi-pane frame: draw window chrome and present.
    pub fn finish_pane_frame(&mut self, scheduler: &mut Scheduler) {
        self.present_frame(scheduler);
    }

    /// Paint the divider between two split panes and dim the unfocused one.
    /// (Removed: superseded by `draw_split_overlays` + the layout tree in
    /// `window_context/split.rs`.)
    #[cfg(any())]
    fn _removed_split_helpers() {}

    /// Overlay scrollbar on the right edge of a pane, shown only while scrolled
    /// up into the scrollback (auto-hides at the bottom).
    /// overlay-style `scrollbar`: a thin, semi-transparent thumb floating over
    /// the grid's right edge, sized to the visible fraction of total content.
    fn draw_scrollbar(&mut self, view: &SizeInfo, display_offset: usize, total_lines: usize) {
        let Some(geo) = self.scrollbar_geometry(view, display_offset, total_lines) else { return };
        let (thumb_x, thumb_y, thumb_w, thumb_h) = geo;

        // Skinned so it reads as chrome on both light and dark themes; a bit
        // more opaque while grabbed so the drag has visible feedback.
        let alpha = if self.nebula_scrollbar_drag.is_some() { 0.62 } else { 0.40 };
        let thumb_color = self.nebula_theme.skin().scrollbar_thumb.with_alpha(alpha);
        let quad = UiQuad::solid(thumb_x, thumb_y, thumb_w, thumb_h, thumb_w * 0.5, thumb_color);
        self.renderer.draw_ui(&self.size_info, &[quad]);
    }

    /// Scrollbar thumb rect `(x, y, w, h)` for a pane `view` — the single
    /// source of truth shared by rendering and input hit-testing. `None` while
    /// the bar is hidden (at the bottom, or no history).
    fn scrollbar_geometry(
        &self,
        view: &SizeInfo,
        display_offset: usize,
        total_lines: usize,
    ) -> Option<(f32, f32, f32, f32)> {
        let screen_lines = view.screen_lines();
        // Nothing to show when sitting at the bottom or when there's no history.
        if display_offset == 0 || total_lines <= screen_lines {
            return None;
        }

        let scale = self.window.scale_factor as f32;
        let total = total_lines as f32;
        let track_top = view.padding_y();
        let track_h = screen_lines as f32 * view.cell_height();
        if track_h <= 1.0 {
            return None;
        }

        // Thumb height = visible fraction of total content, with a sane minimum.
        let min_thumb = (24.0 * scale).min(track_h);
        let thumb_h = (track_h * (screen_lines as f32 / total)).clamp(min_thumb, track_h);

        // Lines of history above the current viewport top (0 = top, history = bottom).
        let history = total_lines - screen_lines;
        let above = (history - display_offset) as f32;
        let max_y = (track_h - thumb_h).max(0.0);
        let thumb_y = track_top + (track_h * (above / total)).clamp(0.0, max_y);

        // Float over the grid's right edge (overlay style, like macOS scrollbars).
        let thumb_w = (4.0 * scale).max(2.0);
        let grid_right = view.padding_x() + view.columns() as f32 * view.cell_width();
        let thumb_x = grid_right - thumb_w;

        Some((thumb_x, thumb_y, thumb_w, thumb_h))
    }

    /// Hit-test a press against the scrollbar. The 4px thumb gets a widened
    /// grab zone; a hit returns the pointer's y-offset inside the thumb so the
    /// drag doesn't jump. A press on the track (above/below the thumb) recenters
    /// the thumb there (`grab = thumb_h / 2`).
    pub fn scrollbar_grab(
        &self,
        view: &SizeInfo,
        display_offset: usize,
        total_lines: usize,
        x: f32,
        y: f32,
    ) -> Option<f32> {
        let (thumb_x, thumb_y, thumb_w, thumb_h) =
            self.scrollbar_geometry(view, display_offset, total_lines)?;
        let scale = self.window.scale_factor as f32;
        let slop = 8.0 * scale;
        // Horizontal band around the thumb column.
        if x < thumb_x - slop || x > thumb_x + thumb_w + slop {
            return None;
        }
        // Vertical: inside the track at all?
        let track_top = view.padding_y();
        let track_h = view.screen_lines() as f32 * view.cell_height();
        if y < track_top || y > track_top + track_h {
            return None;
        }
        if y >= thumb_y && y <= thumb_y + thumb_h {
            Some(y - thumb_y) // grab inside the thumb
        } else {
            Some(thumb_h / 2.0) // track press: jump so the thumb centers on it
        }
    }

    /// Map a dragged pointer `y` back to a scrollback `display_offset`,
    /// inverting the thumb-position math (`grab` = offset captured at press).
    pub fn scrollbar_target_offset(
        &self,
        view: &SizeInfo,
        total_lines: usize,
        y: f32,
        grab: f32,
    ) -> usize {
        let screen_lines = view.screen_lines();
        let history = total_lines.saturating_sub(screen_lines);
        if history == 0 {
            return 0;
        }
        let track_top = view.padding_y();
        let track_h = (screen_lines as f32 * view.cell_height()).max(1.0);
        let above = ((y - grab - track_top) / track_h * total_lines as f32).round();
        let above = above.clamp(0.0, history as f32) as usize;
        history - above
    }

    /// Centered modal for confirmations and mandatory setup gates.
    fn draw_confirm_modal(&mut self) {
        let Some(confirm) = self.nebula_confirm.clone() else {
            self.nebula_confirm_buttons = None;
            return;
        };
        let size = self.ui_size_info();
        let scale = self.window.scale_factor as f32;
        let s = |v: f32| v * scale;
        let cell_w = size.cell_width();
        let cell_h = size.cell_height();

        // Same tokens as the settings shell (design discipline: one flat
        // surface, hairline stroke, semantic color only on the primary
        // action). Danger red for destructive closes, theme accent for paste.
        // All from the theme skin, so light themes get a pale card + dark ink.
        let sk = self.nebula_theme.skin();
        let accent = Rgba::new(sk.accent.r, sk.accent.g, sk.accent.b, 255);
        let txt = sk.ink;
        let dim = sk.ink_dim;

        let (title, body, danger) = confirmation_text::text_for(&confirm, self.ui_language());

        let is_backup_passphrase = matches!(confirm, NebulaConfirm::BackupPassphrase { .. });
        let body = if is_backup_passphrase {
            match &self.nebula_backup_status {
                Some((message, true)) => format!("{body} {message}"),
                _ => body,
            }
        } else {
            body
        };

        let text_w = |t: &str| -> f32 {
            let cols: usize = t.chars().map(|c| c.width().unwrap_or(1)).sum();
            cols as f32 * cell_w
        };

        // Buttons: right-aligned row, primary rightmost (Windows order). 文案
        // 统一"是 / 否"（2026-07-23 用户裁定）。
        //
        // 2026-07-27 用户反馈：Enter / Esc 一直生效，但按钮上只有"是""否"
        // 两个字，键位从没画出来——同文件的 SSH 撤销条却老实写着 Ctrl+Z，
        // 标准不一致。`can_dismiss()` 恒真，故两个键位都名副其实。
        //
        // 键位画成键帽（描边小方框）而不是裸文字：v0.5/v0.6 起 welcome 页的
        // 快捷键就是灰底药丸 + 亮墨的键帽（`welcome.rs` 的 `kbd`），用户记
        // 的"白色的框"就是它。那边是终端文本（ANSI + powerline 圆头字形），
        // 这里走 draw_ui + chrome text，因此使用本文件既有的惯用法
        // 手画：外圈描边 quad + 内层填充 quad，只露 1px 圆环。描边取按钮
        // 自己的墨色，深色主题下自然读作白框，浅色主题下是深框。
        let language = self.ui_language();
        let primary_label = language.text(crate::i18n::Message::CommonYes);
        let cancel_label = language.text(crate::i18n::Message::CommonNo);
        let primary_key = "Enter";
        let cancel_key = "Esc";
        let btn_h = s(34.0);
        let btn_pad = s(18.0);
        let btn_min_w = s(88.0);
        // Keycap: text plus breathing room, and a hair taller than the glyph so
        // the ring never clips ascenders. Gap sits between label and cap.
        let cap_pad = s(6.0);
        let cap_h = cell_h + s(6.0);
        let key_gap = s(8.0);
        let cap_w = |key: &str| text_w(key) + 2.0 * cap_pad;
        let btn_w = |label: &str, key: &str| -> f32 {
            (text_w(label) + key_gap + cap_w(key) + 2.0 * btn_pad).max(btn_min_w)
        };
        let primary_w = btn_w(primary_label, primary_key);
        let cancel_w = btn_w(cancel_label, cancel_key);

        // Card sized to title/buttons, clamped into the window, and capped at
        // 520 logical px: a long body WRAPS instead of stretching the card
        // into a full-width banner (2026-07-23 用户反馈"警告框太宽").
        let pad = s(26.0);
        let head_w = text_w(&title).max(primary_w + s(12.0) + cancel_w);
        let box_w = (head_w + 2.0 * pad).max(s(380.0)).min(s(520.0)).min(size.width() - s(32.0));
        let body_cols = (((box_w - 2.0 * pad) / cell_w).floor() as usize).max(8);
        let body_lines = wrap_display_cols(&body, body_cols);
        let line_h = cell_h + s(6.0);
        let body_h = body_lines.len() as f32 * line_h - s(6.0);
        let input_h = if is_backup_passphrase { s(38.0) } else { 0.0 };
        let input_space = if is_backup_passphrase { input_h + s(14.0) } else { 0.0 };
        let box_h = pad + cell_h + s(10.0) + body_h + input_space + s(24.0) + btn_h + pad * 0.75;
        let bx = ((size.width() - box_w) * 0.5).max(s(16.0));
        let by = ((size.height() - box_h) * 0.5).max(s(16.0));

        // 确认框是 Modal：它要求一个决策、有后果、必须应答，所以画遮罩。
        // 面板底、遮罩、外阴影、同心描边、圆角全部来自同一个配方，与命令
        // 面板/右键菜单共用——此前这里是手写的「遮罩 + 描边 + 填充」三件套，
        // 圆角 12/13 与别处的 8 对不上，而且**根本没有外阴影**：一个要求
        // 用户停下来应答的东西，却比随手开关的命令面板浮得还低。
        let mut quads = Vec::new();
        ui::surface::push_surface(
            &mut quads,
            (bx, by, box_w, box_h),
            (size.width(), size.height()),
            scale,
            &sk,
            self.nebula_density,
            ui::surface::Elevation::Modal,
            1.0,
        );

        let backup_input_rect = is_backup_passphrase.then(|| {
            (bx + pad, by + pad + cell_h + s(10.0) + body_h + s(14.0), box_w - 2.0 * pad, input_h)
        });
        if let Some(input_rect) = backup_input_rect {
            ui::surface::push_stroke(
                &mut quads,
                input_rect,
                s(ui::tokens::radius::CONTROL),
                scale,
                sk.hairline,
            );
            quads.push(UiQuad::solid(
                input_rect.0,
                input_rect.1,
                input_rect.2,
                input_rect.3,
                s(ui::tokens::radius::CONTROL),
                sk.input,
            ));
            if self.nebula_backup_passphrase_select_all.is_selected()
                && !self.nebula_backup_passphrase.is_empty()
            {
                quads.push(UiQuad::solid(
                    input_rect.0 + s(8.0),
                    input_rect.1 + s(6.0),
                    (self.nebula_backup_passphrase.chars().count() as f32 * cell_w)
                        .min(input_rect.2 - s(16.0)),
                    input_rect.3 - s(12.0),
                    ui::tokens::radius::CHIP * scale,
                    sk.accent_soft,
                ));
            }
        }

        // Button geometry (kept for the mouse hit-test).
        let btn_y = by + box_h - pad * 0.75 - btn_h;
        let primary_x = bx + box_w - pad + s(2.0) - primary_w;
        let cancel_x = primary_x - s(12.0) - cancel_w;
        let primary_rect = (primary_x, btn_y, primary_w, btn_h);
        let cancel_rect = (cancel_x, btn_y, cancel_w, btn_h);
        self.nebula_confirm_buttons = Some((primary_rect, cancel_rect));

        let primary_fill = if danger { sk.danger } else { accent };
        // Ink first: the keycap ring is derived from the ink it wraps, so both
        // buttons' text colors have to exist before the quads are built.
        let on_primary = if danger { Rgb::new(255, 244, 246) } else { sk.ink_on_accent };
        // Keycap geometry, shared by the ring quads and the glyph runs below.
        let cap_y = btn_y + (btn_h - cap_h) / 2.0;
        let cancel_cap_x = cancel_x + btn_pad + text_w(cancel_label) + key_gap;
        let primary_cap_x = primary_x + btn_pad + text_w(primary_label) + key_gap;

        // Cancel: quiet ghost button (hairline + faint fill).
        let control_r = s(ui::tokens::radius::CONTROL);
        ui::surface::push_stroke(&mut quads, cancel_rect, control_r, scale, sk.hairline);
        quads.push(UiQuad::solid(cancel_x, btn_y, cancel_w, btn_h, control_r, sk.panel));
        quads.push(UiQuad::solid(cancel_x, btn_y, cancel_w, btn_h, control_r, sk.surface));
        // Primary: the single loud element on the card.
        quads.push(UiQuad::solid(primary_x, btn_y, primary_w, btn_h, control_r, primary_fill));

        // Keycaps: 图8 键帽规范（2026-07-29）——与 Ctrl+K/设置页共用
        // `keycap::push_chip` 配方（hairline 圈 + panel/surface 叠底），
        // 不再按按钮墨色自造描边圈。该配方只用于中性底的取消键；中性
        // panel 在深色主题里近黑，放到 accent 主按钮上会读成一块突兀的
        // 深色（issue #35），主键帽因此改走 `push_chip_on_fill`：底与
        // 底边从按钮自己的墨（`on_primary`）派生，深浅主题都成立。
        let cap = |x: f32, key: &str| -> Vec<UiQuad> {
            let mut out = Vec::new();
            ui::keycap::push_chip(&mut out, &sk, x, cap_y, cap_w(key), cap_h, scale);
            out
        };
        quads.extend(cap(cancel_cap_x, cancel_key));
        ui::keycap::push_chip_on_fill(
            &mut quads,
            on_primary,
            primary_cap_x,
            cap_y,
            cap_w(primary_key),
            cap_h,
            scale,
        );
        self.renderer.draw_ui(&size, &quads);

        // Text: free-pixel chrome text (no opaque cell backgrounds), left
        // aligned like a native Windows dialog.
        let glyph_cache = &mut self.glyph_cache;
        let tx = bx + pad;
        self.renderer.draw_chrome_text(&size, tx, by + pad, txt, &title, glyph_cache);
        let btn_text_y = btn_y + (btn_h - cell_h) / 2.0;
        // Body wraps to the card's inner width; lines carry a small leading.
        let mut line_y = by + pad + cell_h + s(10.0);
        for line in &body_lines {
            self.renderer.draw_chrome_text(&size, tx, line_y, dim, line, glyph_cache);
            line_y += line_h;
        }
        self.renderer.draw_chrome_text(
            &size,
            cancel_x + btn_pad,
            btn_text_y,
            txt,
            cancel_label,
            glyph_cache,
        );
        if let Some(input_rect) = backup_input_rect {
            let max_cols = (((input_rect.2 - s(20.0)) / cell_w) as usize).max(1);
            let count = self.nebula_backup_passphrase.chars().count();
            let (masked, input_ink) = if count == 0 {
                (language.pick("输入口令", "Passphrase").to_owned(), sk.ink_faint)
            } else if count > max_cols {
                (format!("…{}", "•".repeat(max_cols.saturating_sub(1))), sk.ink)
            } else {
                ("•".repeat(count), sk.ink)
            };
            self.renderer.draw_chrome_text(
                &size,
                input_rect.0 + s(10.0),
                input_rect.1 + (input_rect.3 - cell_h) / 2.0,
                input_ink,
                &masked,
                glyph_cache,
            );
        }

        // Key text is centered in its cap. The cap shares the button's text
        // centerline by construction, so `btn_text_y` needs no adjustment.
        // Ink stays full strength: the ring already marks this run as a key,
        // dimming it too would push it under the contrast floor.
        self.renderer.draw_chrome_text(
            &size,
            cancel_cap_x + cap_pad,
            btn_text_y,
            txt,
            cancel_key,
            glyph_cache,
        );
        // Danger keeps pale ink (red is dark in both modes); the accent
        // button contrast flips with the theme.
        self.renderer.draw_chrome_text(
            &size,
            primary_x + btn_pad,
            btn_text_y,
            on_primary,
            primary_label,
            glyph_cache,
        );
        // 主键帽文字随键帽底走按钮墨（`on_primary`）：键帽底就是这支墨的
        // 低透明度洗色，满强度的同一支墨在其上必然可读；取消键帽仍是中性
        // chip + sk.ink。
        self.renderer.draw_chrome_text(
            &size,
            primary_cap_x + cap_pad,
            btn_text_y,
            on_primary,
            primary_key,
            glyph_cache,
        );
    }

    /// Bottom-center reversible-action bar for SSH deletion. Its action rect is
    /// published to input after layout, keeping hover/click geometry identical
    /// to the pixels on screen.
    /// 助手建议条（spec 001）：底部居中浮条，SSH 撤销条同款组件语言（中性
    /// 壳、accent/danger 只在 ✦/⚠ 一处，渐变预算不动）。Pending 一行"正在
    /// 分析"，Ready 是图标 + 命令 + 暗色解释 + 键位提示；一律只贴不执行。
    /// 撤销条在场时让位——它 8 秒自清，之后建议条自然浮现。
    fn draw_ai_fix_bar(&mut self) {
        use crate::ai_assistant::AiFixState;
        if self.nebula_ssh_delete_undo.is_some() {
            return;
        }
        let Some(state) = self.nebula_ai_fix_bar.clone() else { return };

        let size = self.ui_size_info();
        let scale = self.window.scale_factor as f32;
        let s = |value: f32| value * scale;
        let cell_w = size.cell_width();
        let cell_h = size.cell_height();
        let sk = self.nebula_theme.skin();
        let language = self.ui_language();
        let text_cols =
            |text: &str| -> usize { text.chars().map(|ch| ch.width().unwrap_or(1).max(1)).sum() };

        let accent = Rgba::new(sk.accent.r, sk.accent.g, sk.accent.b, 255);
        let (icon, icon_color, command, explain, hint) = match &state {
            AiFixState::Pending { .. } => (
                "✦",
                accent,
                language.pick("正在分析失败原因…", "Analyzing failure…").to_owned(),
                String::new(),
                String::new(),
            ),
            AiFixState::Ready { fix, .. } => (
                if fix.danger { "⚠" } else { "✦" },
                if fix.danger { sk.danger } else { accent },
                fix.command.clone(),
                fix.explain.clone(),
                language.pick("Ctrl+. 贴入 · Esc 关闭", "Ctrl+. paste · Esc dismiss").to_owned(),
            ),
        };

        // Budget: icon + command are non-negotiable; the explain is the first
        // thing dropped, then the command itself is HEAD-truncated (unlike
        // paths, a command's identity lives at its start).
        let pad = s(14.0);
        let gap = s(10.0);
        let max_w = size.width() - s(24.0);
        let fixed = pad * 2.0 + cell_w * 2.0 + gap + text_cols(&hint) as f32 * cell_w;
        let cmd_budget = (((max_w - fixed) / cell_w) as usize).max(12);
        let command = truncate_tab_label(&command, cmd_budget.min(96));
        let explain_budget =
            cmd_budget.saturating_sub(text_cols(&command)).saturating_sub(3).min(60);
        let explain =
            if text_cols(&explain) + 8 > explain_budget { String::new() } else { explain };

        let mut content_cols = 2 + text_cols(&command);
        if !explain.is_empty() {
            content_cols += 3 + text_cols(&explain);
        }
        if !hint.is_empty() {
            content_cols += 2 + text_cols(&hint);
        }
        let bar_h = s(44.0).max(cell_h + s(12.0));
        let bar_w = (pad * 2.0 + content_cols as f32 * cell_w).max(s(320.0)).min(max_w);
        let bar_x = (size.width() - bar_w) * 0.5;
        let bar_y = size.height() - bar_h - s(18.0);

        // 通知条是 Menu 层级的浮层：贴着窗口底边、不阻断交互，靠真外阴影
        // 与内容分层。此前这里是 `UiQuad::glow` 冒充阴影——glow 向外扩散
        // 亮度而不是压暗，在浅色主题上只会让条子四周发灰。
        let mut quads = Vec::new();
        ui::surface::push_surface(
            &mut quads,
            (bar_x, bar_y, bar_w, bar_h),
            (size.width(), size.height()),
            scale,
            &sk,
            self.nebula_density,
            ui::surface::Elevation::Menu,
            1.0,
        );
        self.renderer.draw_ui(&size, &quads);

        let text_y = bar_y + (bar_h - cell_h) * 0.5;
        let mut x = bar_x + pad;
        let gc = &mut self.glyph_cache;
        self.renderer.draw_chrome_text(
            &size,
            x,
            text_y,
            Rgb::new(icon_color.r, icon_color.g, icon_color.b),
            icon,
            gc,
        );
        x += cell_w * 2.0;
        self.renderer.draw_chrome_text(&size, x, text_y, sk.ink_strong, &command, gc);
        x += text_cols(&command) as f32 * cell_w;
        if !explain.is_empty() {
            self.renderer.draw_chrome_text(
                &size,
                x + cell_w,
                text_y,
                sk.ink_dim,
                &format!("— {explain}"),
                gc,
            );
            x += (3 + text_cols(&explain)) as f32 * cell_w;
        }
        if !hint.is_empty() {
            let hint_x = (bar_x + bar_w - pad - text_cols(&hint) as f32 * cell_w).max(x + gap);
            self.renderer.draw_chrome_text(&size, hint_x, text_y, sk.ink_dim, &hint, gc);
        }
    }

    fn draw_ssh_delete_undo(&mut self) {
        let Some(undo) = self.nebula_ssh_delete_undo.as_ref() else {
            self.nebula_ssh_delete_undo_rect = None;
            self.nebula_ssh_delete_undo_hover = false;
            return;
        };
        if undo.started_at.elapsed() >= SSH_DELETE_UNDO_DURATION {
            self.expire_ssh_delete_undo();
            return;
        }

        let size = self.ui_size_info();
        let scale = self.window.scale_factor as f32;
        let s = |value: f32| value * scale;
        let cell_w = size.cell_width();
        let cell_h = size.cell_height();
        let sk = self.nebula_theme.skin();

        let fixed_cols = 20usize;
        let host_budget = (((size.width() - s(300.0)).max(cell_w * 8.0) / cell_w) as usize)
            .saturating_sub(fixed_cols)
            .max(8);
        let host = truncate_tab_label(&undo.host, host_budget.min(28));
        let message = if undo.from_config {
            format!("已隐藏 {host}（SSH config 未修改）")
        } else {
            format!("已移除 {host}")
        };
        let hint = "Ctrl+Z";
        let action = "撤销";
        let text_cols =
            |text: &str| -> usize { text.chars().map(|ch| ch.width().unwrap_or(1).max(1)).sum() };

        let pad = s(14.0);
        let gap = s(12.0);
        let action_w = s(76.0);
        let bar_h = s(48.0).max(cell_h + s(12.0));
        let content_w = (text_cols(&message) + text_cols(hint) + 2) as f32 * cell_w;
        let bar_w =
            (pad * 2.0 + content_w + gap + action_w).max(s(360.0)).min(size.width() - s(24.0));
        let bar_x = (size.width() - bar_w) * 0.5;
        let bar_y = size.height() - bar_h - s(18.0);
        let action_rect =
            (bar_x + bar_w - pad - action_w, bar_y + (bar_h - s(34.0)) * 0.5, action_w, s(34.0));
        self.nebula_ssh_delete_undo_rect = Some(action_rect);

        // 撤销条同上：Menu 层级的浮层配方，真外阴影而不是 glow。
        let mut quads = Vec::new();
        ui::surface::push_surface(
            &mut quads,
            (bar_x, bar_y, bar_w, bar_h),
            (size.width(), size.height()),
            scale,
            &sk,
            self.nebula_density,
            ui::surface::Elevation::Menu,
            1.0,
        );
        quads.push(UiQuad::solid(
            action_rect.0,
            action_rect.1,
            action_rect.2,
            action_rect.3,
            s(ui::tokens::radius::CONTROL),
            if self.nebula_ssh_delete_undo_hover { sk.hover_strong } else { sk.surface },
        ));
        if self.nebula_ssh_delete_undo_hover {
            quads.push(UiQuad::solid(
                action_rect.0,
                action_rect.1 + action_rect.3 - s(2.0),
                action_rect.2,
                s(2.0),
                s(1.0),
                Rgba::new(sk.accent.r, sk.accent.g, sk.accent.b, 220),
            ));
        }
        self.renderer.draw_ui(&size, &quads);

        let text_y = bar_y + (bar_h - cell_h) * 0.5;
        let message_x = bar_x + pad;
        self.renderer.draw_chrome_text(
            &size,
            message_x,
            text_y,
            sk.ink,
            &message,
            &mut self.glyph_cache,
        );
        let hint_x = action_rect.0 - gap - text_cols(hint) as f32 * cell_w;
        self.renderer.draw_chrome_text(
            &size,
            hint_x,
            text_y,
            sk.ink_faint,
            hint,
            &mut self.glyph_cache,
        );
        let action_x = action_rect.0 + (action_rect.2 - text_cols(action) as f32 * cell_w) * 0.5;
        let action_y = action_rect.1 + (action_rect.3 - cell_h) * 0.5;
        self.renderer.draw_chrome_text_styled(
            &size,
            action_x,
            action_y,
            if self.nebula_ssh_delete_undo_hover { sk.ink_strong } else { sk.accent },
            pebrel_terminal::term::cell::Flags::BOLD,
            action,
            &mut self.glyph_cache,
        );
    }

    /// Draw the window chrome and present the accumulated frame.
    /// Overlay a transient, fading "cols × rows" HUD centered in the window,
    /// shown briefly after a resize (a resize overlay HUD). Keeps requesting
    /// redraws until it fades out, then clears itself.
    /// 每帧同步聚焦 pane 的身份。连接卡片据此决定画在哪个 pane 里——
    /// `nebula_pane_view` 只给几何，不给身份。
    pub fn set_focused_pane(&mut self, pane: u64) {
        self.nebula_focused_pane = pane;
    }

    /// 后台 SSH runtime 上报的连接阶段。
    ///
    /// `Ready` 直接移除状态：卡片退场，持续重绘随之停止，不会留下一个连完
    /// 还在后台跑粒子的 tab。
    pub fn ssh_connect_stage(
        &mut self,
        pane: u64,
        destination: String,
        stage: crate::ssh_session::SshStage,
    ) {
        if matches!(stage, crate::ssh_session::SshStage::Ready) {
            self.nebula_ssh_connect.remove(&pane);
            return;
        }
        match self.nebula_ssh_connect.entry(pane) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut().set_stage(stage),
            std::collections::hash_map::Entry::Vacant(entry) => {
                // 只有 `Resolve` 能开一张新卡片。`Ready` 时状态已被移除，若
                // 任何后续阶段都能重建，一次会话中途断线就会让连接卡片在一
                // 个用了半天的终端上凭空复活。
                if matches!(stage, crate::ssh_session::SshStage::Resolve) {
                    entry.insert(ssh_connect::SshConnectState::new(destination));
                }
            },
        }
    }

    /// pane 关闭时丢弃它的连接状态。
    pub fn forget_ssh_connect(&mut self, pane: u64) {
        self.nebula_ssh_connect.remove(&pane);
    }

    /// 卡片当前占据的矩形 = 聚焦 pane 的内容区。绘制与命中共用它，两者不会
    /// 漂移。
    fn ssh_connect_rect(&self) -> (f32, f32, f32, f32) {
        let view = self.pane_view();
        (
            view.padding_x(),
            view.padding_y(),
            view.width() - view.padding_x() - view.padding_right(),
            view.height() - view.padding_y() - view.padding_bottom(),
        )
    }

    /// 聚焦 pane 是否正被连接卡片接管（遮罩已经在画了）。
    pub fn ssh_connect_active(&self) -> bool {
        self.nebula_ssh_connect.get(&self.nebula_focused_pane).is_some_and(|state| state.visible())
    }

    /// 遮罩盖住整个 pane，所以卡片在场时 pane 内的一切点击都归卡片，不能
    /// 漏进终端去起拖选——侧栏拖拽残影那个 bug 的同类。
    pub fn ssh_connect_covers(&self, x: f32, y: f32) -> bool {
        self.ssh_connect_active() && ssh_connect::covers(self.ssh_connect_rect(), x, y)
    }

    pub fn ssh_connect_hit(&self, x: f32, y: f32) -> ssh_connect::SshConnectHit {
        let Some(state) = self.nebula_ssh_connect.get(&self.nebula_focused_pane) else {
            return ssh_connect::SshConnectHit::None;
        };
        if !state.visible() {
            return ssh_connect::SshConnectHit::None;
        }
        ssh_connect::hit_test(
            state,
            &self.ui_size_info(),
            self.ssh_connect_rect(),
            self.window.scale_factor as f32,
            self.nebula_language,
            self.nebula_density,
            x,
            y,
        )
    }

    /// 更新悬停并返回是否需要重绘。
    pub fn ssh_connect_set_hover(&mut self, hit: ssh_connect::SshConnectHit) -> bool {
        let pane = self.nebula_focused_pane;
        self.nebula_ssh_connect.get_mut(&pane).is_some_and(|state| state.set_hover(hit))
    }

    /// Logs 折叠是纯显示状态，就地处理；其余动作要关 pane 或重连，交给
    /// `window_context`。
    pub fn ssh_connect_toggle_logs(&mut self) {
        let pane = self.nebula_focused_pane;
        if let Some(state) = self.nebula_ssh_connect.get_mut(&pane) {
            state.toggle_logs();
        }
    }

    /// 聚焦 pane 的连接目标，供"重试"重新发起同一个连接。
    pub fn ssh_connect_destination(&self) -> Option<String> {
        self.nebula_ssh_connect
            .get(&self.nebula_focused_pane)
            .map(|state| state.destination().to_owned())
    }

    /// SSH 连接卡片：星云轨道 + 粒子流，画在聚焦 pane 内的浮层。
    fn draw_ssh_connect(&mut self) {
        let pane = self.nebula_focused_pane;
        if !self.nebula_ssh_connect.contains_key(&pane) {
            return;
        }
        let delta = self.ui_animations.frame().delta;
        // 借用分离：绘制要同时摸 renderer 与 glyph_cache，先把状态摘出来。
        let mut states = std::mem::take(&mut self.nebula_ssh_connect);
        if let Some(state) = states.get_mut(&pane) {
            state.step(delta);
            if state.visible() {
                let size = self.ui_size_info();
                let scale = self.window.scale_factor as f32;
                let view = self.pane_view();
                // pane 的内容矩形：padding 编码了 pane 在窗口里的位置，
                // 分屏时左右两半的 padding 是非对称的。
                let rect = (
                    view.padding_x(),
                    view.padding_y(),
                    view.width() - view.padding_x() - view.padding_right(),
                    view.height() - view.padding_y() - view.padding_bottom(),
                );
                let mut quads = Vec::new();
                // 遮罩用 pane 的真实底色，这样卡片浮在一块与终端同色的板上，
                // 而不是凭空多出一层灰。
                let bg = self.nebula_background.unwrap_or(self.colors[NamedColor::Background]);
                let backdrop = crate::renderer::ui::Rgba::opaque(bg);
                let language = self.nebula_language;
                ssh_connect::push_quads(
                    state,
                    &self.nebula_theme,
                    &mut quads,
                    &size,
                    rect,
                    scale,
                    language,
                    self.nebula_density,
                    backdrop,
                );
                self.renderer.draw_ui(&size, &quads);
                let glyph_cache = &mut self.glyph_cache;
                ssh_connect::draw_text(
                    state,
                    &self.nebula_theme,
                    language,
                    &mut self.renderer,
                    glyph_cache,
                    &size,
                    rect,
                    scale,
                    self.nebula_density,
                );
            }
            // 门槛期内也要保持帧循环，否则永远到不了该显示的那一帧。
            // 失败态不再有动画，交给事件驱动即可。
            if !state.failed() {
                self.window.request_redraw();
            }
        }
        self.nebula_ssh_connect = states;
    }

    fn draw_resize_hud(&mut self) {
        let Some(mut hud) = self.nebula_resize_hud else { return };
        hud.opacity.step(self.ui_animations.frame());
        if !hud.opacity.is_active() {
            self.nebula_resize_hud = None;
            return;
        }
        self.nebula_resize_hud = Some(hud);
        let cols = hud.columns;
        let rows = hud.rows;
        let fade = hud.opacity.value().clamp(0.0, 1.0);

        // UI-anchored metrics: the HUD is chrome, so its box and label must
        // not inflate with the terminal zoom it is reporting.
        let size = self.ui_size_info();
        let scale = self.window.scale_factor as f32;
        let cw = size.cell_width();
        let ch = size.cell_height();

        let text = format!("{cols} × {rows}");
        let text_cols: usize = text.chars().map(|c| c.width().unwrap_or(1)).sum();

        // Centered translucent rounded box (fades out), skinned by the theme
        // so it reads as chrome on light panels too.
        let sk = self.nebula_theme.skin();
        let hud_rgb = Rgb::new(sk.panel.r, sk.panel.g, sk.panel.b);
        let pad = 12.0 * scale;
        let box_w = text_cols as f32 * cw + 2.0 * pad;
        let box_h = ch + 2.0 * pad;
        let box_x = ((size.width() - box_w) * 0.5).max(0.0);
        let box_y = ((size.height() - box_h) * 0.5).max(0.0);
        let bg = Rgba::new(hud_rgb.r, hud_rgb.g, hud_rgb.b, 0).with_alpha(0.85 * fade);
        let quad = UiQuad::solid(box_x, box_y, box_w, box_h, 8.0 * scale, bg);
        self.renderer.draw_ui(&size, &[quad]);

        // The label shares the box's pixel coordinate system — the old
        // grid-cell placement centered on the TERMINAL area (whose origin
        // carries the asymmetric sidebar padding), so the text drifted out of
        // the window-centered box whenever the sidebar was open. Ink fades
        // with the box by mixing toward the panel color.
        let mix = |a: u8, b: u8| (a as f32 * fade + b as f32 * (1.0 - fade)).round() as u8;
        let ink = Rgb::new(
            mix(sk.ink_strong.r, hud_rgb.r),
            mix(sk.ink_strong.g, hud_rgb.g),
            mix(sk.ink_strong.b, hud_rgb.b),
        );
        let glyph_cache = &mut self.glyph_cache;
        self.renderer.draw_chrome_text(&size, box_x + pad, box_y + pad, ink, &text, glyph_cache);

        // Keep the frame loop alive so the HUD animates out.
        self.window.request_redraw();
    }

    fn present_frame(&mut self, scheduler: &mut Scheduler) {
        // 本帧的 UI 锚定比率：chrome/设置/浮层文本按它反向补偿终端缩放。
        // 终端网格与文档正文不经过 chrome-text 路径，不受影响。
        let ui_scale = self.ui_text_scale();
        self.renderer.set_ui_text_scale(ui_scale);
        nebula_debug_log(format!(
            "render_present window={}x{} pane_view={} frame_images={} chrome_logos={}",
            self.size_info.width(),
            self.size_info.height(),
            self.nebula_pane_view.is_some(),
            self.nebula_frame_images.len(),
            self.nebula_chrome_logo_draws.len(),
        ));
        // OSC 1337 inline images collected by the pane passes: draw above the
        // cells, below the chrome/modals.
        inline_image::paint(
            &mut self.renderer,
            &self.size_info,
            std::mem::take(&mut self.nebula_frame_images),
        );

        // Draw Nebula window chrome (title bar and tab sidebar).
        chrome::draw_chrome(self);

        // AI brand logos staged by the chrome pass: drawn only now, after the
        // last chrome text flush, because draw_inline_image's viewport/blend
        // round-trip poisons any glyph batch that follows it.
        if !self.nebula_chrome_logo_draws.is_empty() {
            let size = self.size_info;
            let logos = std::mem::take(&mut self.nebula_chrome_logo_draws);
            for (id, rgba, px, rect) in &logos {
                self.renderer.draw_inline_image(&size, *id, rgba, *px, *rect);
            }
        }

        // SSH 连接卡片：在 chrome 之上，resize HUD 之下。
        self.draw_ssh_connect();

        // Transient resize HUD painted on top of the chrome.
        self.draw_resize_hud();
        context_menu::draw(self);
        self.draw_ssh_delete_undo();
        // 消息栏的关闭按钮：横幅由终端 pass 画，按钮必须在它之上。
        self.draw_message_close();
        // 轻提示：右下角，在浮条之上、模态之下（模态要求决策，不该被提示压住）。
        toast::draw(self);
        self.draw_ai_fix_bar();
        self.draw_ssh_editor_modal();
        self.draw_confirm_modal();

        // Notify winit that we're about to present.
        self.window.pre_present_notify();

        // Highlight damage for debugging.
        if self.damage_tracker.debug {
            let metrics = self.glyph_cache.font_metrics();
            let damage = self.damage_tracker.shape_frame_damage(self.size_info.into());
            let mut rects = Vec::with_capacity(damage.len());
            self.highlight_damage(&mut rects);
            self.renderer.draw_rects(&self.size_info, &metrics, rects);
        }

        // Clearing debug highlights from the previous frame requires full redraw.
        self.swap_buffers();

        if matches!(self.raw_window_handle, RawWindowHandle::Xcb(_) | RawWindowHandle::Xlib(_)) {
            // On X11 `swap_buffers` does not block for vsync. However the next OpenGl command
            // will block to synchronize (this is `glClear` in Nebula), which causes a
            // permanent one frame delay.
            self.renderer.finish();
        }

        // XXX: Request the new frame after swapping buffers, so the
        // time to finish OpenGL operations is accounted for in the timeout.
        if !matches!(self.raw_window_handle, RawWindowHandle::Wayland(_)) {
            self.request_frame(scheduler);
        }

        self.damage_tracker.swap_damage();
    }

    /// Geometry that input and hint hit-testing should use: the focused pane's
    /// half-width view when a split is active, otherwise the full window.
    #[inline]
    pub fn pane_view(&self) -> SizeInfo {
        self.nebula_pane_view.unwrap_or(self.size_info)
    }

    /// Update to a new configuration.
    pub fn update_config(&mut self, config: &UiConfig) {
        self.nebula_config_paths.clone_from(&config.config_paths);
        self.nebula_profiles.clone_from(&config.profiles);
        self.damage_tracker.debug = config.debug.highlight_damage;
        self.visual_bell.update_config(&config.bell);
        // Refresh the base scheme, then re-apply the active theme's restyle.
        self.nebula_default_colors = List::from(&config.colors);
        let defaults = self.nebula_default_colors;
        self.nebula_theme.apply_term_colors(&mut self.colors, &defaults);
    }

    /// Update the mouse/vi mode cursor hint highlighting.
    ///
    /// This will return whether the highlighted hints changed.
    pub fn update_highlighted_hints<T>(
        &mut self,
        term: &Term<T>,
        config: &UiConfig,
        mouse: &Mouse,
        point: Point,
        modifiers: crate::input_types::BindingModifiers,
    ) -> bool {
        // Update vi mode cursor hint.
        let vi_highlighted_hint = if term.mode().contains(TermMode::VI) {
            let mods = crate::input_types::BindingModifiers::all();
            let point = term.vi_mode_cursor.point;
            hint::highlighted_at(term, config, point, mods)
        } else {
            None
        };
        let mut dirty = vi_highlighted_hint != self.vi_highlighted_hint;
        self.vi_highlighted_hint = vi_highlighted_hint;
        self.vi_highlighted_hint_age = 0;

        // Force full redraw if the vi mode highlight was cleared.
        if dirty {
            self.damage_tracker.frame().mark_fully_damaged();
        }

        // Abort if mouse highlighting conditions are not met.
        if !self.window.mouse_visible()
            || !mouse.inside_text_area
            || !term.selection.as_ref().is_none_or(Selection::is_empty)
        {
            if self.highlighted_hint.take().is_some() {
                self.damage_tracker.frame().mark_fully_damaged();
                dirty = true;
            }
            return dirty;
        }

        // `point` has already passed through the focused pane's math projection,
        // so hover and click resolve the same immutable source cell.
        let highlighted_hint = hint::highlighted_at(term, config, point, modifiers);

        // Update cursor shape.
        if highlighted_hint.is_some() {
            // If mouse changed the line, we should update the hyperlink preview, since the
            // highlighted hint could be disrupted by the old preview.
            dirty = self.hint_mouse_point.is_some_and(|p| p.line != point.line);
            self.hint_mouse_point = Some(point);
            self.window.set_mouse_cursor(CursorIcon::Pointer);
        } else if self.highlighted_hint.is_some() {
            self.hint_mouse_point = None;
            if term.mode().intersects(TermMode::MOUSE_MODE) && !term.mode().contains(TermMode::VI) {
                self.window.set_mouse_cursor(CursorIcon::Default);
            } else {
                // Nebula: normal arrow over the terminal area (no I-beam).
                self.window.set_mouse_cursor(CursorIcon::Default);
            }
        }

        let mouse_highlight_dirty = self.highlighted_hint != highlighted_hint;
        dirty |= mouse_highlight_dirty;
        self.highlighted_hint = highlighted_hint;
        self.highlighted_hint_age = 0;

        // Force full redraw if the mouse cursor highlight was changed.
        if mouse_highlight_dirty {
            self.damage_tracker.frame().mark_fully_damaged();
        }

        dirty
    }

    /// Render the popup completion list on the terminal cell grid: one padded
    /// row per candidate directly below the cursor (above when the prompt sits
    /// near the bottom), the selected row on the theme accent. Cell-grid
    /// `draw_string` keeps this inside the pane projection — no chrome quads,
    /// so splits and scrolled panes behave like the ghost text does.
    fn draw_completion_popup(
        &mut self,
        items: &[NebulaCompletionItem],
        selected: Option<usize>,
        anchor: Point<usize>,
        size_info: &SizeInfo,
        term_bg: Rgb,
    ) {
        let columns = size_info.columns();
        let screen_lines = size_info.screen_lines();
        if columns < 12 || screen_lines < 2 {
            return;
        }

        // Rows: prefer the space below the cursor, else above; clamp count.
        let below = screen_lines.saturating_sub(anchor.line + 1);
        let above = anchor.line;
        let want = items.len().min(8);
        let (rows, start_line) = if below >= want || below >= above {
            (want.min(below), anchor.line + 1)
        } else {
            (want.min(above), anchor.line - want.min(above))
        };
        if rows == 0 {
            return;
        }
        // When the list is cut short keep an explicitly selected row visible.
        let selected = selected.filter(|index| *index < items.len());
        let offset =
            selected.filter(|index| *index >= rows).map(|index| index + 1 - rows).unwrap_or(0);

        let language = self.nebula_language;
        let tag = |kind: NebulaCompletionKind| -> &'static str {
            match kind {
                NebulaCompletionKind::History => language.pick("历史", "hist"),
                NebulaCompletionKind::Command => language.pick("命令", "cmd"),
                NebulaCompletionKind::Dir => language.pick("目录", "dir"),
                NebulaCompletionKind::File => language.pick("文件", "file"),
            }
        };
        let icon = |kind: NebulaCompletionKind| -> char {
            match kind {
                NebulaCompletionKind::History => '↶',
                NebulaCompletionKind::Command => '›',
                NebulaCompletionKind::Dir => '/',
                NebulaCompletionKind::File => '·',
            }
        };
        let cell_width =
            |text: &str| -> usize { text.chars().map(|c| c.width().unwrap_or(0)).sum() };

        let visible = &items[offset..(offset + rows).min(items.len())];
        let tag_w = visible.iter().map(|item| cell_width(tag(item.kind))).max().unwrap_or(0);
        let label_w_max = visible.iter().map(|item| cell_width(&item.label)).max().unwrap_or(0);

        // ` label  tag ` — 1 cell padding each side, 2 cells between.
        let mut start_col = anchor.column.0;
        let mut avail = columns - start_col;
        let full_w = label_w_max + tag_w + 4;
        if full_w > avail {
            // Slide left rather than shrink first; narrow panes then clamp.
            let slide = (full_w - avail).min(start_col);
            start_col -= slide;
            avail += slide;
        }
        let width = full_w.min(avail);
        let label_w = width.saturating_sub(tag_w + 4);
        if label_w == 0 {
            return;
        }

        let sk = self.nebula_theme.skin();
        let opaque = |c: Rgb| Rgba::new(c.r, c.g, c.b, 255);
        let rgb = |c: Rgba| Rgb::new(c.r, c.g, c.b);
        let row_bg = rgb(ui::icons::blend_over(opaque(term_bg), sk.panel));
        let scale = self.window.scale_factor as f32;
        let cell_w = size_info.cell_width();
        let cell_h = size_info.cell_height();
        let content_x = size_info.padding_x() + start_col as f32 * cell_w;
        let content_y = size_info.padding_y() + start_line as f32 * cell_h;
        let content_w = width as f32 * cell_w;
        let content_h = rows as f32 * cell_h;
        let panel_pad = (4.0 * scale).round();
        let panel = (
            content_x - panel_pad,
            content_y - panel_pad,
            content_w + panel_pad * 2.0,
            content_h + panel_pad * 2.0,
        );
        let mut quads = Vec::with_capacity(4);
        ui::surface::push_surface_with_radius(
            &mut quads,
            panel,
            (0.0, 0.0, size_info.width(), size_info.height()),
            0.0,
            scale,
            &sk,
            ui::surface::Elevation::Menu,
            1.0,
            8.0,
        );
        if let Some(selected) = selected.filter(|index| *index >= offset && *index < offset + rows)
        {
            let row = selected - offset;
            quads.push(UiQuad::solid(
                content_x,
                content_y + row as f32 * cell_h,
                content_w,
                cell_h,
                6.0 * scale,
                sk.accent_soft,
            ));
        }
        self.renderer.draw_ui(size_info, &quads);

        for (row, item) in visible.iter().enumerate() {
            let line = start_line + row;
            if line >= screen_lines {
                break;
            }
            let is_selected = Some(offset + row) == selected;
            let (label_fg, tag_fg, style) = if is_selected {
                (sk.ink_strong, sk.ink_strong, Flags::BOLD)
            } else {
                (sk.ink, sk.ink_faint, Flags::empty())
            };
            let label =
                format!("{} {}", icon(item.kind), nebula_pad_to_cells(&item.label, label_w + 1));
            let tag_text = format!("{} ", nebula_pad_to_cells(tag(item.kind), tag_w));
            let glyph_cache = &mut self.glyph_cache;
            self.renderer.draw_string_styled(
                Point::new(line, Column(start_col)),
                label_fg,
                row_bg,
                label.chars(),
                style,
                0.0,
                size_info,
                glyph_cache,
            );
            // Fits by construction (start_col + width <= columns); the
            // renderer clips at the grid edge regardless.
            let tag_col = start_col + 1 + label_w + 2;
            let glyph_cache = &mut self.glyph_cache;
            self.renderer.draw_string_styled(
                Point::new(line, Column(tag_col)),
                tag_fg,
                row_bg,
                tag_text.chars(),
                Flags::empty(),
                0.0,
                size_info,
                glyph_cache,
            );
        }
    }

    fn draw_powerline_icons(&mut self, icons: &[NebulaPowerlineIcon], view: SizeInfo) {
        if icons.is_empty() {
            return;
        }

        let size = view;
        let cell_w = size.cell_width();
        let cell_h = size.cell_height();
        let pad_x = size.padding_x();
        let pad_y = size.padding_y();
        let palette = self.nebula_theme.palette();
        let folder_color = Rgb::new(palette.edge_r.r, palette.edge_r.g, palette.edge_r.b);
        let branch_color = Rgb::new(palette.edge_l.r, palette.edge_l.g, palette.edge_l.b);

        let mut quads = Vec::with_capacity(icons.len() * 8);
        for icon in icons {
            if icon.point.line >= size.screen_lines() {
                continue;
            }

            let x = pad_x + icon.point.column.0 as f32 * cell_w;
            let y = pad_y + icon.point.line as f32 * cell_h;

            match icon.kind {
                NebulaPowerlineIconKind::Folder => {
                    Self::push_folder_icon(&mut quads, x, y, cell_w, cell_h, folder_color);
                },
                NebulaPowerlineIconKind::GitBranch => {
                    Self::push_git_branch_icon(&mut quads, x, y, cell_w, cell_h, branch_color);
                },
            }
        }

        self.renderer.draw_ui(&self.size_info, &quads);
    }

    fn push_folder_icon(
        quads: &mut Vec<UiQuad>,
        cell_x: f32,
        cell_y: f32,
        cell_w: f32,
        cell_h: f32,
        color: Rgb,
    ) {
        let icon_w = (cell_w * 1.18).clamp(8.0, cell_h * 0.72);
        let icon_h = (icon_w * 0.74).clamp(6.0, cell_h * 0.58);
        let x = cell_x + (cell_w - icon_w) * 0.5;
        let y = cell_y + (cell_h - icon_h) * 0.5 + cell_h * 0.02;
        let radius = (icon_h * 0.16).max(1.4);

        let glow = Self::rgba_from_rgb(color, 46);
        let main = Self::rgba_towards_white(color, 0.16, 236);
        let light = Self::rgba_towards_white(color, 0.34, 246);
        let shade = Self::rgba_towards_black(color, 0.16, 230);
        let shine = Rgba::new(255, 255, 255, 82);

        quads.push(UiQuad::glow(
            x - icon_w * 0.20,
            y - icon_h * 0.22,
            icon_w * 1.40,
            icon_h * 1.45,
            glow,
        ));
        quads.push(UiQuad::gradient(
            x + icon_w * 0.03,
            y + icon_h * 0.08,
            icon_w * 0.48,
            icon_h * 0.30,
            radius * 0.70,
            light,
            main,
            Gradient::Axis([0.9, 0.35]),
        ));
        quads.push(UiQuad::gradient(
            x,
            y + icon_h * 0.25,
            icon_w,
            icon_h * 0.68,
            radius,
            main,
            shade,
            Gradient::Axis([0.85, 0.45]),
        ));
        quads.push(UiQuad::solid(
            x + icon_w * 0.14,
            y + icon_h * 0.48,
            icon_w * 0.72,
            (cell_h * 0.035).max(1.0),
            0.8,
            shine,
        ));
    }

    fn push_git_branch_icon(
        quads: &mut Vec<UiQuad>,
        cell_x: f32,
        cell_y: f32,
        cell_w: f32,
        cell_h: f32,
        color: Rgb,
    ) {
        let icon = (cell_w * 1.12).clamp(7.0, cell_h * 0.68);
        let x = cell_x + (cell_w - icon) * 0.5;
        let y = cell_y + (cell_h - icon) * 0.5;
        let stroke = (icon * 0.13).clamp(1.15, 2.4);
        let node = (icon * 0.27).clamp(2.8, 5.0);
        let radius = node * 0.5;

        let main = Self::rgba_towards_white(color, 0.12, 240);
        let glow = Self::rgba_from_rgb(color, 42);
        let line = Self::rgba_towards_black(color, 0.08, 218);

        let trunk_x = x + icon * 0.34;
        let top_y = y + icon * 0.23;
        let mid_y = y + icon * 0.43;
        let bottom_y = y + icon * 0.78;
        let branch_x = x + icon * 0.70;

        quads.push(UiQuad::glow(x - icon * 0.20, y - icon * 0.18, icon * 1.42, icon * 1.40, glow));
        Self::push_icon_line(quads, trunk_x, top_y, trunk_x, bottom_y, stroke, line);
        Self::push_icon_line(quads, trunk_x, mid_y, branch_x, top_y, stroke, line);

        for (cx, cy) in [(trunk_x, top_y), (branch_x, top_y), (trunk_x, bottom_y)] {
            quads.push(UiQuad::solid(cx - node * 0.5, cy - node * 0.5, node, node, radius, main));
        }
    }

    fn push_icon_line(
        quads: &mut Vec<UiQuad>,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        width: f32,
        color: Rgba,
    ) {
        let dx = x1 - x0;
        let dy = y1 - y0;
        let len = (dx * dx + dy * dy).sqrt();
        if len <= f32::EPSILON {
            return;
        }

        let nx = -dy / len * width * 0.5;
        let ny = dx / len * width * 0.5;
        quads.push(UiQuad::poly(
            [[x0 + nx, y0 + ny], [x0 - nx, y0 - ny], [x1 + nx, y1 + ny], [x1 - nx, y1 - ny]],
            color,
            color,
            Gradient::None,
        ));
    }

    fn rgba_from_rgb(color: Rgb, alpha: u8) -> Rgba {
        Rgba::new(color.r, color.g, color.b, alpha)
    }

    fn rgba_towards_white(color: Rgb, amount: f32, alpha: u8) -> Rgba {
        Self::rgba_mix(color, Rgb::new(255, 255, 255), amount, alpha)
    }

    fn rgba_towards_black(color: Rgb, amount: f32, alpha: u8) -> Rgba {
        Self::rgba_mix(color, Rgb::new(0, 0, 0), amount, alpha)
    }

    fn rgba_mix(from: Rgb, to: Rgb, amount: f32, alpha: u8) -> Rgba {
        let t = amount.clamp(0.0, 1.0);
        let mix = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
        Rgba::new(mix(from.r, to.r), mix(from.g, to.g), mix(from.b, to.b), alpha)
    }

    #[inline(never)]
    fn draw_ime_preview(
        &mut self,
        point: Point<usize>,
        fg: Rgb,
        bg: Rgb,
        rects: &mut Vec<RenderRect>,
        config: &UiConfig,
    ) {
        let preedit = match self.ime.preedit() {
            Some(preedit) => preedit,
            None => {
                // In case we don't have preedit, just set the popup point.
                self.window.update_ime_position(point, &self.size_info);
                return;
            },
        };

        let num_cols = self.size_info.columns();

        // Get the visible preedit.
        let visible_text: String = match (preedit.cursor_byte_offset, preedit.cursor_end_offset) {
            (Some(byte_offset), Some(end_offset)) if end_offset.0 > num_cols => StrShortener::new(
                &preedit.text[byte_offset.0..],
                num_cols,
                ShortenDirection::Right,
                Some(SHORTENER),
            ),
            _ => {
                StrShortener::new(&preedit.text, num_cols, ShortenDirection::Left, Some(SHORTENER))
            },
        }
        .collect();

        let visible_len = visible_text.chars().count();

        let end = cmp::min(point.column.0 + visible_len, num_cols);
        let start = end.saturating_sub(visible_len);

        let start = Point::new(point.line, Column(start));
        let end = Point::new(point.line, Column(end - 1));

        let glyph_cache = &mut self.glyph_cache;
        let metrics = glyph_cache.font_metrics();

        self.renderer.draw_string(
            start,
            fg,
            bg,
            visible_text.chars(),
            &self.size_info,
            glyph_cache,
        );

        // Damage preedit inside the terminal viewport.
        if point.line < self.size_info.screen_lines() {
            let damage = LineDamageBounds::new(start.line, 0, num_cols);
            self.damage_tracker.frame().damage_line(damage);
            self.damage_tracker.next_frame().damage_line(damage);
        }

        // Add underline for preedit text.
        let underline = RenderLine { start, end, color: fg };
        rects.extend(underline.rects(Flags::UNDERLINE, &metrics, &self.size_info));

        let ime_popup_point = match preedit.cursor_end_offset {
            Some(cursor_end_offset) => {
                // Use hollow block when multiple characters are changed at once.
                let (shape, width) = if let Some(width) =
                    NonZeroU32::new((cursor_end_offset.0 - cursor_end_offset.1) as u32)
                {
                    (CursorShape::HollowBlock, width)
                } else {
                    (CursorShape::Beam, NonZeroU32::new(1).unwrap())
                };

                let cursor_column = Column(
                    (end.column.0 as isize - cursor_end_offset.0 as isize + 1).max(0) as usize,
                );
                let cursor_point = Point::new(point.line, cursor_column);
                let cursor = RenderableCursor::new(cursor_point, shape, fg, width);
                rects.extend(cursor.rects(&self.size_info, config.cursor.thickness()));
                cursor_point
            },
            _ => end,
        };

        self.window.update_ime_position(ime_popup_point, &self.size_info);
    }

    /// Format search regex to account for the cursor and fullwidth characters.
    fn format_search(search_regex: &str, search_label: &str, max_width: usize) -> String {
        let label_len = search_label.len();

        // Skip `search_regex` formatting if only label is visible.
        if label_len > max_width {
            return search_label[..max_width].to_owned();
        }

        // The search string consists of `search_label` + `search_regex` + `cursor`.
        let mut bar_text = String::from(search_label);
        bar_text.extend(StrShortener::new(
            search_regex,
            max_width.wrapping_sub(label_len + 1),
            ShortenDirection::Left,
            Some(SHORTENER),
        ));

        // Add place for cursor.
        bar_text.push(' ');

        bar_text
    }

    /// Draw preview for the currently highlighted `Hyperlink`.
    #[inline(never)]
    /// Draw a compact "open this link" tooltip near the hovered hint.
    ///
    /// 2026-07-23 用户反馈重构：上一版是整行 opaque `draw_string`，锚在鼠
    /// 标 cell 上——指针沿链接滑动时提示逐格跳动（被感知为"闪烁"），路
    /// 径还能占满整行（"显示太长"）。现在锚定到 hint 自己的起始 cell（指
    /// 针滑动时纹丝不动）、提示词压缩为 `Ctrl+点击`，并以 0.85× UI 锚定
    /// 字号画进圆角小气泡。
    ///
    /// 2026-07-26 用户反馈"显示不全"三连修：① file URI percent-decode 后
    /// 再展示（见 [`strip_file_scheme`]）；② 48 列硬帽退役，预算放开到整
    /// 个视口宽（fit_tail 仍兜底真溢出）；③ 气泡宽度按渲染器真实步进
    /// `average_advance × scale` 量取——`cell_w` 是 floor 后的值，48 列累
    /// 积下来尾部文字会戳出气泡右缘。
    fn draw_hyperlink_preview(
        &mut self,
        config: &UiConfig,
        _cursor_point: Option<Point>,
        viewport_origin: Line,
    ) {
        let num_cols = self.size_info.columns();

        // The destination under the mouse (first highlighted hint with a URI)
        // plus that hint's start cell as the anchor.
        let Some((uri, hint_start)) =
            self.highlighted_hint.iter().chain(&self.vi_highlighted_hint).find_map(|hint| {
                hint.effective_hyperlink_uri().map(|uri| (uri.to_owned(), *hint.bounds().start()))
            })
        else {
            return;
        };
        // Hint start scrolled out of the viewport → fall back to the mouse cell.
        let anchor = term::point_to_viewport_from(viewport_origin, hint_start).or_else(|| {
            self.hint_mouse_point.and_then(|p| term::point_to_viewport_from(viewport_origin, p))
        });
        let Some(anchor) = anchor else {
            return;
        };

        // Strip the `file://` scheme (and its leading slash before a Windows
        // drive) so a local path reads as a path, not a URL.
        let target = strip_file_scheme(&uri);
        const HINT: &str = " · Ctrl+点击";
        let width = |s: &str| -> usize { s.chars().map(|c| c.width().unwrap_or(0)).sum() };
        let hint_w = width(HINT);
        let target_budget = num_cols.saturating_sub(hint_w + 1);
        let target = fit_tail(&target, target_budget);
        let label = format!("{target}{HINT}");

        // Position: one row below the hint's first cell, or above on the last row.
        let line = if anchor.line + 1 < self.size_info.screen_lines() {
            anchor.line + 1
        } else {
            anchor.line.saturating_sub(1)
        };

        // Damage every row the bubble touches, this frame and next (it can
        // appear/vanish). The bubble is taller than one cell row (0.85·cell
        // plus padding and border, centered on its row), so it bleeds into
        // both neighbours — an un-damaged neighbour ghosts the bubble's edges
        // on partial-present paths.
        let last_line = self.size_info.screen_lines().saturating_sub(1);
        for touched in line.saturating_sub(1)..=(line + 1).min(last_line) {
            let damage = LineDamageBounds::new(touched, 0, num_cols);
            self.damage_tracker.frame().damage_line(damage);
            self.damage_tracker.next_frame().damage_line(damage);
        }

        let scale_px = self.window.scale_factor as f32;
        let s = |v: f32| v * scale_px;
        let text_scale = 0.85 * self.ui_text_scale();
        let cell_w = self.size_info.cell_width();
        let cell_h = self.size_info.cell_height();
        // Measure with the renderer's REAL step for scaled doc text — the
        // unfloored design advance (`draw_doc_text_tracked` walks
        // `average_advance × scale`). `cell_w` is that advance floored; the
        // fraction lost per column made long labels poke out of the bubble.
        let advance = self.glyph_cache.font_metrics().average_advance as f32 * text_scale;
        let label_px = width(&label) as f32 * advance;
        let pad_x = s(8.0);
        let bubble_w = label_px + 2.0 * pad_x;
        let bubble_h = cell_h * text_scale + s(8.0);
        let max_x = (self.size_info.width() - self.size_info.padding_right() - bubble_w).max(0.0);
        let x = (self.size_info.padding_x() + anchor.column.0 as f32 * cell_w).min(max_x);
        let y = self.size_info.padding_y() + line as f32 * cell_h + (cell_h - bubble_h) * 0.5;

        let fg = config.colors.footer_bar_foreground();
        let bg = config.colors.footer_bar_background();
        let quads = [
            UiQuad::solid(
                x - s(1.0),
                y - s(1.0),
                bubble_w + s(2.0),
                bubble_h + s(2.0),
                s(7.0),
                Rgba::new(fg.r, fg.g, fg.b, 46),
            ),
            UiQuad::solid(x, y, bubble_w, bubble_h, s(6.0), Rgba::new(bg.r, bg.g, bg.b, 240)),
        ];
        self.renderer.draw_ui(&self.size_info, &quads);

        let glyph_cache = &mut self.glyph_cache;
        let size = self.size_info;
        self.renderer.draw_doc_text_tracked(
            &size,
            x + pad_x,
            y + (bubble_h - cell_h * text_scale) * 0.5,
            text_scale,
            0.0,
            fg,
            Flags::empty(),
            &label,
            glyph_cache,
        );
    }

    /// Draw current search regex.
    #[inline(never)]
    fn draw_search(&mut self, config: &UiConfig, text: &str) {
        // Assure text length is at least num_cols.
        let num_cols = self.size_info.columns();
        let text = format!("{text:<num_cols$}");

        let point = Point::new(self.size_info.screen_lines(), Column(0));

        let fg = config.colors.footer_bar_foreground();
        let bg = config.colors.footer_bar_background();

        self.renderer.draw_string(
            point,
            fg,
            bg,
            text.chars(),
            &self.size_info,
            &mut self.glyph_cache,
        );
    }

    /// Draw render timer.
    #[inline(never)]
    fn draw_render_timer(&mut self, config: &UiConfig) {
        if !config.debug.render_timer {
            return;
        }

        let timing = format!("{:.3} usec", self.meter.average());
        let point = Point::new(self.size_info.screen_lines().saturating_sub(2), Column(0));
        let fg = config.colors.primary.background;
        let bg = config.colors.normal.red;

        // Damage render timer for current and next frame.
        let damage = LineDamageBounds::new(point.line, point.column.0, timing.len());
        self.damage_tracker.frame().damage_line(damage);
        self.damage_tracker.next_frame().damage_line(damage);

        let glyph_cache = &mut self.glyph_cache;
        self.renderer.draw_string(point, fg, bg, timing.chars(), &self.size_info, glyph_cache);
    }

    /// Draw an indicator for the position of a line in history.
    #[inline(never)]
    fn draw_line_indicator(
        &mut self,
        config: &UiConfig,
        total_lines: usize,
        obstructed_column: Option<Column>,
        line: usize,
    ) {
        let columns = self.size_info.columns();
        let text = format!("[{}/{}]", line, total_lines - 1);
        let column = Column(self.size_info.columns().saturating_sub(text.len()));
        let point = Point::new(0, column);

        // Damage the line indicator for current and next frame.
        let damage = LineDamageBounds::new(point.line, point.column.0, columns - 1);
        self.damage_tracker.frame().damage_line(damage);
        self.damage_tracker.next_frame().damage_line(damage);

        let colors = &config.colors;
        let fg = colors.line_indicator.foreground.unwrap_or(colors.primary.background);
        let bg = colors.line_indicator.background.unwrap_or(colors.primary.foreground);

        // Do not render anything if it would obscure the vi mode cursor.
        if obstructed_column.is_none_or(|obstructed_column| obstructed_column < column) {
            let glyph_cache = &mut self.glyph_cache;
            self.renderer.draw_string(point, fg, bg, text.chars(), &self.size_info, glyph_cache);
        }
    }

    /// Highlight damaged rects.
    ///
    /// This function is for debug purposes only.
    fn highlight_damage(&self, render_rects: &mut Vec<RenderRect>) {
        for damage_rect in &self.damage_tracker.shape_frame_damage(self.size_info.into()) {
            let x = damage_rect.x as f32;
            let height = damage_rect.height as f32;
            let width = damage_rect.width as f32;
            let y = damage_y_to_viewport_y(&self.size_info, damage_rect) as f32;
            let render_rect = RenderRect::new(x, y, width, height, DAMAGE_RECT_COLOR, 0.5);

            render_rects.push(render_rect);
        }
    }

    /// Check whether a hint highlight needs to be cleared.
    ///
    /// 2026-07-26 闪烁根因：这里原本拿共享 damage tracker 的 `intersects`
    /// 判断"hint 底下的网格变没变"，可 Nebula 每帧把 frame/next_frame 都标
    /// 成全窗 damage（全窗重绘呈现模型），`intersects` 的 `full ||` 短路恒
    /// 真——悬停高亮活不过两帧就被掐灭，鼠标一动重新点亮又立刻熄灭，ls
    /// 里扫过文件时下划线和气泡狂闪。改判终端自己上报的本帧 damage
    /// （`draw_pane` 在污染 tracker 之前捕获），语义回到上游本意。
    fn validate_hint_highlights(
        &mut self,
        viewport_origin: Line,
        term_damage_full: bool,
        term_damage_lines: &[LineDamageBounds],
    ) {
        let hints = [
            (&mut self.highlighted_hint, &mut self.highlighted_hint_age, true),
            (&mut self.vi_highlighted_hint, &mut self.vi_highlighted_hint_age, false),
        ];

        let num_lines = self.size_info.screen_lines();
        for (hint, hint_age, reset_mouse) in hints {
            let (start, end) = match hint {
                Some(hint) => (*hint.bounds().start(), *hint.bounds().end()),
                None => continue,
            };

            // Ignore hints that were created this frame.
            *hint_age += 1;
            if *hint_age == 1 {
                continue;
            }

            // Convert hint bounds to viewport coordinates.
            let start = term::point_to_viewport_from(viewport_origin, start)
                .filter(|point| point.line < num_lines)
                .unwrap_or_default();
            let end = term::point_to_viewport_from(viewport_origin, end)
                .filter(|point| point.line < num_lines)
                .unwrap_or_else(|| Point::new(num_lines - 1, self.size_info.last_column()));

            // Clear hints whose underlying grid content actually changed.
            let grid_changed = term_damage_full
                || term_damage_lines.iter().any(|l| {
                    l.line >= start.line
                        && l.line <= end.line
                        // On the hint's first/last line only the hint's own
                        // column span counts; interior lines count wholly.
                        && (l.line != start.line || l.right >= start.column.0)
                        && (l.line != end.line || l.left <= end.column.0)
                });
            if grid_changed {
                if reset_mouse {
                    self.window.set_mouse_cursor(CursorIcon::Default);
                }
                self.damage_tracker.frame().mark_fully_damaged();
                *hint = None;
            }
        }
    }

    /// Request a new frame for a window on Wayland.
    fn request_frame(&mut self, scheduler: &mut Scheduler) {
        // Mark that we've used a frame.
        self.window.has_frame = false;

        // Get the display vblank interval.
        let monitor_vblank_interval = 1_000_000.
            / self
                .window
                .current_monitor()
                .and_then(|monitor| monitor.refresh_rate_millihertz())
                .unwrap_or(60_000) as f64;

        // Now convert it to micro seconds.
        let monitor_vblank_interval =
            Duration::from_micros((1000. * monitor_vblank_interval) as u64);

        let swap_timeout = self.frame_timer.compute_timeout(monitor_vblank_interval);

        let window_id = self.window.id();
        let timer_id = TimerId::new(Topic::Frame, window_id);
        let event = Event::new(EventType::Frame, window_id);

        scheduler.schedule(event, swap_timeout, false, timer_id);
    }
}

/// Map a pointer position in the currently visible tab rows back to the
/// storage index used by the pane list. The layout intentionally keeps hidden
/// rows as zero rectangles, so this function's input must already be filtered
/// to positive-size rows; keeping that invariant explicit prevents the two
/// coordinate spaces from being mixed again.
fn tab_drop_index_from_visible_rows(
    source: usize,
    y: f32,
    visible: &[(usize, (f32, f32, f32, f32))],
    tab_count: usize,
) -> usize {
    let Some((visible_start, _)) = visible.first() else { return source };
    let passed = visible
        .iter()
        .filter(|(index, rect)| *index != source && y > rect.1 + rect.3 * 0.5)
        .count();
    visible_start.saturating_add(passed).min(tab_count.saturating_sub(1))
}

impl Drop for Display {
    fn drop(&mut self) {
        // Switch OpenGL context before dropping, otherwise objects (like programs) from other
        // contexts might be deleted when dropping renderer.
        self.make_current();
        unsafe {
            ManuallyDrop::drop(&mut self.renderer);
            ManuallyDrop::drop(&mut self.context);
            ManuallyDrop::drop(&mut self.surface);
        }
    }
}

/// Input method state.
#[derive(Debug, Default)]
pub struct Ime {
    /// Whether the IME is enabled.
    enabled: bool,

    /// Current IME preedit.
    preedit: Option<Preedit>,
}

impl Ime {
    #[inline]
    pub fn set_enabled(&mut self, is_enabled: bool) {
        if is_enabled {
            self.enabled = is_enabled
        } else {
            // Clear state when disabling IME.
            *self = Default::default();
        }
    }

    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    #[inline]
    pub fn set_preedit(&mut self, preedit: Option<Preedit>) {
        self.preedit = preedit;
    }

    #[inline]
    pub fn preedit(&self) -> Option<&Preedit> {
        self.preedit.as_ref()
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Preedit {
    /// The preedit text.
    text: String,

    /// Byte offset for cursor start into the preedit text.
    ///
    /// `None` means that the cursor is invisible.
    cursor_byte_offset: Option<(usize, usize)>,

    /// The cursor offset from the end of the start of the preedit in char width.
    cursor_end_offset: Option<(usize, usize)>,
}

impl Preedit {
    pub fn new(text: String, cursor_byte_offset: Option<(usize, usize)>) -> Self {
        let cursor_end_offset = if let Some(byte_offset) = cursor_byte_offset {
            // Convert byte offset into char offset.
            let start_to_end_offset =
                text[byte_offset.0..].chars().fold(0, |acc, ch| acc + ch.width().unwrap_or(1));
            let end_to_end_offset =
                text[byte_offset.1..].chars().fold(0, |acc, ch| acc + ch.width().unwrap_or(1));

            Some((start_to_end_offset, end_to_end_offset))
        } else {
            None
        };

        Self { text, cursor_byte_offset, cursor_end_offset }
    }
}

/// Pending renderer updates.
///
/// All renderer updates are cached to be applied just before rendering, to avoid platform-specific
/// rendering issues.
#[derive(Debug, Default, Copy, Clone)]
pub struct RendererUpdate {
    /// Should resize the window.
    resize: bool,

    /// Clear font caches.
    clear_font_cache: bool,
}

/// The frame timer state.
pub struct FrameTimer {
    /// Base timestamp used to compute sync points.
    base: Instant,

    /// The last timestamp we synced to.
    last_synced_timestamp: Instant,

    /// The refresh rate we've used to compute sync timestamps.
    refresh_interval: Duration,
}

impl FrameTimer {
    pub fn new() -> Self {
        let now = Instant::now();
        Self { base: now, last_synced_timestamp: now, refresh_interval: Duration::ZERO }
    }

    /// Compute the delay that we should use to achieve the target frame
    /// rate.
    pub fn compute_timeout(&mut self, refresh_interval: Duration) -> Duration {
        let now = Instant::now();

        // Handle refresh rate change.
        if self.refresh_interval != refresh_interval {
            self.base = now;
            self.last_synced_timestamp = now;
            self.refresh_interval = refresh_interval;
            return refresh_interval;
        }

        let next_frame = self.last_synced_timestamp + self.refresh_interval;

        if next_frame < now {
            // Redraw immediately if we haven't drawn in over `refresh_interval` microseconds.
            let elapsed_micros = (now - self.base).as_micros() as u64;
            let refresh_micros = self.refresh_interval.as_micros() as u64;
            self.last_synced_timestamp =
                now - Duration::from_micros(elapsed_micros % refresh_micros);
            Duration::ZERO
        } else {
            // Redraw on the next `refresh_interval` clock tick.
            self.last_synced_timestamp = next_frame;
            next_frame - now
        }
    }
}

/// Calculate the cell dimensions based on font metrics.
///
/// This will return a tuple of the cell width and height.
#[inline]
fn compute_cell_size(
    config: &UiConfig,
    metrics: &crossfont::Metrics,
    cell_width_mode: settings::CellWidthMode,
) -> (f32, f32) {
    let offset_x = f64::from(config.font.offset.x);
    let offset_y = f64::from(config.font.offset.y);
    // 宽度取整方式由单元格宽度模式决定；高度始终向下取整，两种模式必须
    // 得到逐位相同的高度——该偏好只控制列宽。
    let raw_width = metrics.average_advance + offset_x;
    let width = match cell_width_mode {
        settings::CellWidthMode::Compact => raw_width.floor(),
        settings::CellWidthMode::Relaxed => raw_width.round(),
    };
    (width.max(1.) as f32, (metrics.line_height + offset_y).floor().max(1.) as f32)
}

/// Calculate the size of the window given padding, terminal dimensions and cell size.
fn window_size(
    config: &UiConfig,
    dimensions: Dimensions,
    cell_width: f32,
    cell_height: f32,
    scale_factor: f32,
    sidebar_w: f32,
) -> PhysicalSize<u32> {
    let padding = config.window.padding(scale_factor);
    let chrome = chrome_reserve(scale_factor);

    let grid_width = cell_width * dimensions.columns.max(MIN_COLUMNS) as f32;
    let grid_height = cell_height * dimensions.lines.max(MIN_SCREEN_LINES) as f32;

    // Left absorbs the sidebar (expanded by default), right is the plain
    // content margin, matching the asymmetric grid the sidebar produces.
    // 侧栏宽被拖宽过的话窗口相应更宽——启动公式仍是「字号 × 116 × 30」，
    // 列数不因侧栏变化而缩水。
    let pad_left =
        padding.0 + content_pad_x(scale_factor) + sidebar_width(scale_factor, false, sidebar_w);
    let pad_right = padding.0 + content_pad_x(scale_factor);
    let width = (grid_width + pad_left + pad_right).floor();
    let pad_top = padding.1 + chrome;
    let pad_bottom = padding.1 + bottom_content_reserve(scale_factor);
    let height = (pad_top + grid_height + pad_bottom).floor();

    PhysicalSize::new(width as u32, height as u32)
}

#[cfg(test)]
mod nebula_ux_tests {
    use pebrel_terminal::grid::Dimensions;
    use winit::window::Theme as WinitTheme;

    use super::{
        AiLogo, NebulaConfirm, SizeInfo, ai_logo, alt_screen_vertical_padding_bands,
        compute_cell_size, extract_program, nebula_pad_to_cells, percent_decode_lossy,
        prepare_ai_logo_texture, program_icon, remove_ssh_host_from_lists,
        replays_untrusted_terminal_output, restore_ssh_host_to_lists, strip_file_scheme,
        system_theme_snapshot,
    };
    use crate::config::UiConfig;
    use crate::display::settings::CellWidthMode;

    /// 受控字体度量：只有 advance 与 line_height 参与单元格尺寸计算，
    /// 其余字段取任意合法值。
    fn metrics(average_advance: f64, line_height: f64) -> crossfont::Metrics {
        crossfont::Metrics {
            average_advance,
            line_height,
            descent: -4.0,
            underline_position: -2.0,
            underline_thickness: 1.0,
            strikeout_position: 5.0,
            strikeout_thickness: 1.0,
        }
    }

    #[test]
    fn relaxed_cell_width_rounds_up_the_fraction_compact_floors_it() {
        let config = UiConfig::default();
        // Maple Mono NF CN 这类字体的平均 advance 常落在 .5 以上，紧凑向下
        // 取整因此会少一像素——宽松就是为补这一像素而设。
        let m = metrics(9.6, 20.0);
        assert_eq!(compute_cell_size(&config, &m, CellWidthMode::Compact).0, 9.0);
        assert_eq!(compute_cell_size(&config, &m, CellWidthMode::Relaxed).0, 10.0);
    }

    #[test]
    fn a_fraction_below_half_stays_on_the_same_column_width_in_both_modes() {
        let config = UiConfig::default();
        let m = metrics(9.4, 20.0);
        assert_eq!(compute_cell_size(&config, &m, CellWidthMode::Compact).0, 9.0);
        assert_eq!(compute_cell_size(&config, &m, CellWidthMode::Relaxed).0, 9.0);
    }

    #[test]
    fn the_exact_half_boundary_rounds_away_from_zero_in_relaxed_mode() {
        let config = UiConfig::default();
        let m = metrics(9.5, 20.0);
        assert_eq!(compute_cell_size(&config, &m, CellWidthMode::Compact).0, 9.0);
        assert_eq!(compute_cell_size(&config, &m, CellWidthMode::Relaxed).0, 10.0);
    }

    #[test]
    fn both_modes_compute_the_same_cell_height() {
        let config = UiConfig::default();
        // 该偏好只控制列宽；高度必须逐位相同，否则行距会随模式漂移。
        for (advance, line_height) in [(9.6, 20.7), (7.5, 16.5), (12.2, 25.9)] {
            let m = metrics(advance, line_height);
            let compact = compute_cell_size(&config, &m, CellWidthMode::Compact);
            let relaxed = compute_cell_size(&config, &m, CellWidthMode::Relaxed);
            assert_eq!(compact.1, relaxed.1, "line_height {line_height} 的高度在两模式间漂移");
        }
    }

    #[test]
    fn both_modes_share_the_same_minimum_cell_width() {
        let config = UiConfig::default();
        // 退化度量（字体加载异常）不能产出 0 宽单元格——那会让网格除零。
        let m = metrics(0.3, 0.4);
        let compact = compute_cell_size(&config, &m, CellWidthMode::Compact);
        let relaxed = compute_cell_size(&config, &m, CellWidthMode::Relaxed);
        assert_eq!(compact.0, 1.0);
        assert_eq!(relaxed.0, 1.0);
        assert_eq!(compact.1, relaxed.1, "退化度量下高度也不得随模式漂移");
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn file_uri_tooltip_shows_decoded_path() {
        // `ls --hyperlink` percent-encodes CJK names; the tooltip must not.
        assert_eq!(
            strip_file_scheme("file:///D:/%E6%98%9F%E9%9B%B2/read%20me.txt"),
            "D:/星雲/read me.txt"
        );
        // Non-file URIs keep their encoding — it is part of their identity.
        assert_eq!(strip_file_scheme("https://a.b/c%20d"), "https://a.b/c%20d");
        // Malformed escapes and non-UTF-8 decodes survive verbatim.
        assert_eq!(percent_decode_lossy("100%"), "100%");
        assert_eq!(percent_decode_lossy("%zz"), "%zz");
        assert_eq!(percent_decode_lossy("%ff%fe"), "%ff%fe");
    }

    #[test]
    fn log_replay_commands_do_not_receive_terminal_query_answers() {
        for command in [
            "docker logs app",
            "docker compose logs -f api",
            "podman logs app",
            "kubectl logs pod/api",
            "journalctl -f -u nebula",
        ] {
            assert!(replays_untrusted_terminal_output(command), "{command}");
        }
        for command in ["docker run app", "kubectl exec pod -- sh", "cargo test", "nvim"] {
            assert!(!replays_untrusted_terminal_output(command), "{command}");
        }
    }

    #[test]
    fn popup_pad_counts_display_cells_and_drops_straddling_wide_chars() {
        assert_eq!(nebula_pad_to_cells("ab", 4), "ab  ");
        assert_eq!(nebula_pad_to_cells("目录", 4), "目录");
        // 第二个全宽字符放不进 3 格：丢弃并用空格补齐。
        assert_eq!(nebula_pad_to_cells("目录", 3), "目 ");
        assert_eq!(nebula_pad_to_cells("abcd", 3), "abc");
    }

    #[test]
    fn popup_label_elides_from_the_left() {
        assert_eq!(super::suggest_engine::elide_left("short", 10), "short");
        assert_eq!(super::suggest_engine::elide_left("abcdefgh", 5), "…efgh");
    }

    #[test]
    fn system_theme_snapshot_beats_a_stale_window_override() {
        assert_eq!(
            system_theme_snapshot(Some(WinitTheme::Dark), Some(WinitTheme::Light)),
            Some(WinitTheme::Dark)
        );
        assert_eq!(system_theme_snapshot(None, Some(WinitTheme::Light)), Some(WinitTheme::Light));
    }

    #[test]
    fn ssh_delete_undo_restores_saved_and_pinned_order() {
        let mut saved = strings(&["alpha", "target", "omega"]);
        let mut pinned = strings(&["target", "alpha"]);
        let mut hidden = strings(&["already-hidden"]);

        let snapshot =
            remove_ssh_host_from_lists("target", false, &mut saved, &mut pinned, &mut hidden);
        assert_eq!(snapshot, (Some(1), Some(0), false));
        assert_eq!(saved, strings(&["alpha", "omega"]));
        assert_eq!(pinned, strings(&["alpha"]));
        // A Nebula-managed host is deleted, not renamed to "hidden": nothing
        // may linger in the hidden section for it.
        assert_eq!(hidden, strings(&["already-hidden"]));

        restore_ssh_host_to_lists(
            "target",
            snapshot.0,
            snapshot.1,
            snapshot.2,
            &mut saved,
            &mut pinned,
            &mut hidden,
        );
        assert_eq!(saved, strings(&["alpha", "target", "omega"]));
        assert_eq!(pinned, strings(&["target", "alpha"]));
        assert_eq!(hidden, strings(&["already-hidden"]));
    }

    #[test]
    fn ssh_config_only_hide_is_fully_reversible() {
        let mut saved = Vec::new();
        let mut pinned = Vec::new();
        let mut hidden = Vec::new();

        let snapshot =
            remove_ssh_host_from_lists("config-alias", true, &mut saved, &mut pinned, &mut hidden);
        assert_eq!(snapshot, (None, None, false));
        assert_eq!(hidden, strings(&["config-alias"]));

        restore_ssh_host_to_lists(
            "config-alias",
            snapshot.0,
            snapshot.1,
            snapshot.2,
            &mut saved,
            &mut pinned,
            &mut hidden,
        );
        assert!(saved.is_empty());
        assert!(pinned.is_empty());
        assert!(hidden.is_empty());
    }

    /// A host that exists both as a saved entry and as a `~/.ssh/config`
    /// alias must be hidden on top of the saved-list removal, otherwise the
    /// config merge resurrects it on the next restart.
    #[test]
    fn ssh_delete_of_a_config_backed_saved_host_also_hides_the_alias() {
        let mut saved = strings(&["dual"]);
        let mut pinned = Vec::new();
        let mut hidden = Vec::new();

        let snapshot =
            remove_ssh_host_from_lists("dual", true, &mut saved, &mut pinned, &mut hidden);
        assert_eq!(snapshot, (Some(0), None, false));
        assert!(saved.is_empty());
        assert_eq!(hidden, strings(&["dual"]));

        restore_ssh_host_to_lists(
            "dual",
            snapshot.0,
            snapshot.1,
            snapshot.2,
            &mut saved,
            &mut pinned,
            &mut hidden,
        );
        assert_eq!(saved, strings(&["dual"]));
        assert!(hidden.is_empty());
    }

    #[test]
    fn asymmetric_bottom_reserve_recovers_rows_hidden_by_top_chrome() {
        let size = SizeInfo::new_fully_asymmetric(1000.0, 1000.0, 10.0, 20.0, 0.0, 0.0, 64.0, 16.0);
        assert_eq!(size.screen_lines(), 46);
        assert_eq!(size.padding_y(), 64.0);
        assert_eq!(size.padding_bottom(), 16.0);

        let old_symmetric = SizeInfo::new_asymmetric(1000.0, 1000.0, 10.0, 20.0, 0.0, 0.0, 64.0);
        assert_eq!(old_symmetric.screen_lines(), 43);
    }

    #[test]
    fn alternate_screen_padding_stays_inside_stacked_panes() {
        let window =
            SizeInfo::new_fully_asymmetric(1000.0, 700.0, 10.0, 20.0, 100.0, 20.0, 80.0, 20.0);
        let top =
            SizeInfo::new_fully_asymmetric(1000.0, 700.0, 10.0, 20.0, 100.0, 20.0, 80.0, 324.0);
        let bottom =
            SizeInfo::new_fully_asymmetric(1000.0, 700.0, 10.0, 20.0, 100.0, 20.0, 384.0, 20.0);

        assert_eq!(
            alt_screen_vertical_padding_bands(&window, &top, 56.0, 636.0),
            [Some((56.0, 24.0)), Some((360.0, 16.0))]
        );
        assert_eq!(
            alt_screen_vertical_padding_bands(&window, &bottom, 56.0, 636.0),
            [None, Some((664.0, 28.0))]
        );
    }

    #[test]
    fn missing_font_notice_can_be_dismissed() {
        let confirm =
            NebulaConfirm::InstallRequiredFont { directory: std::path::PathBuf::from("fonts") };

        assert!(confirm.can_dismiss());
    }

    #[test]
    fn tab_drop_ignores_scrolled_out_zero_rows() {
        // Storage indices 0..=2 and 13.. are hidden; only 3..=12 have screen
        // coordinates. A pointer within that window must never be shifted by
        // the hidden rows that the layout keeps for index stability.
        let visible: Vec<_> = (3..=12)
            .map(|index| (index, (0.0, 100.0 + (index - 3) as f32 * 30.0, 200.0, 24.0)))
            .collect();

        assert_eq!(super::tab_drop_index_from_visible_rows(5, 90.0, &visible, 16), 3);
        assert_eq!(super::tab_drop_index_from_visible_rows(5, 130.0, &visible, 16), 4);
        assert_eq!(super::tab_drop_index_from_visible_rows(5, 500.0, &visible, 16), 12);
        assert_eq!(super::tab_drop_index_from_visible_rows(5, 130.0, &[], 16), 5);
    }
}
