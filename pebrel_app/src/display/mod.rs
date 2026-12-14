impl Display {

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
