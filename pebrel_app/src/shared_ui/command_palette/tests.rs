use super::*;

#[test]
fn empty_query_lists_all_in_declaration_order() {
    let palette = CommandPalette::new();
    // 暂缓露出的命令（`CommandPalette::parked`）不进列表，但仍留在
    // `ITEMS` 里——它的动作、搜索词和本地化文案都还在，放行时只需删掉
    // 那条判定。工作目录组的两条也在此列：新面板没有 cwd。
    let parked = ITEMS.iter().filter(|item| palette.parked(&item.action)).count();
    assert_eq!(palette.filtered.len(), ITEMS.len() - parked);
    assert_eq!(
        palette.filtered[0],
        PaletteCandidate::Item(0),
        "first declared item leads by default"
    );
}

#[test]
fn recent_actions_surface_first_on_empty_query() {
    let mut palette = CommandPalette::new();
    palette.record_recent(3);
    palette.record_recent(7);
    palette.refilter();
    // Most-recent first, then the previous recent, then the declared rest.
    assert_eq!(palette.filtered[0], PaletteCandidate::Item(7));
    assert_eq!(palette.filtered[1], PaletteCandidate::Item(3));
    assert_eq!(palette.filtered[2], PaletteCandidate::Item(0));
}

#[test]
fn visible_returns_row_struct() {
    let mut palette = CommandPalette::new();
    palette.profiles = vec![ProfileRow::Shell {
        label: "PowerShell".into(),
        hint: "pwsh.exe".into(),
        search: "pwsh".into(),
        shell: DetectedShell {
            name: "PowerShell".into(),
            id: "pwsh".into(),
            program: "pwsh.exe".into(),
            args: vec![],
        },
    }];
    // Dynamic shell rows belong to the shell/profile picker. The full
    // command palette deliberately keeps static actions first.
    palette.open_profiles();
    let (rows, _) = palette.visible(10);
    assert!(!rows.is_empty());
    assert_eq!(rows.last().unwrap().label, "PowerShell");
}

#[test]
fn record_recent_dedups_and_caps() {
    let mut palette = CommandPalette::new();
    for i in 0..(RECENT_MAX + 3) {
        palette.record_recent(i);
    }
    assert_eq!(palette.recent.len(), RECENT_MAX);
    // Re-running an existing action moves it to the front without growing.
    palette.record_recent(2);
    assert_eq!(palette.recent.first(), Some(&2));
    assert_eq!(palette.recent.len(), RECENT_MAX);
}

#[test]
fn fuzzy_matches_subsequence_and_rejects_the_rest() {
    assert!(fuzzy_score("nt", "new tab").is_some());
    assert!(fuzzy_score("newtab", "new tab").is_some());
    assert!(fuzzy_score("xyz", "new tab").is_none());
    assert!(fuzzy_score("", "anything").is_some(), "empty query matches everything");
}

#[test]
fn fuzzy_rewards_consecutive_and_word_start() {
    // A consecutive run beats the same letters scattered across separators.
    let consecutive = fuzzy_score("tab", "xtab").unwrap();
    let scattered = fuzzy_score("tab", "t-a-b").unwrap();
    assert!(consecutive > scattered, "consecutive {consecutive} vs scattered {scattered}");
    // A word-start match beats a mid-word match of the same length.
    let word_start = fuzzy_score("t", "x t").unwrap();
    let mid_word = fuzzy_score("t", "xt").unwrap();
    assert!(word_start > mid_word, "word-start {word_start} vs mid-word {mid_word}");
}

#[test]
fn confirm_records_recent_and_closes() {
    let mut palette = CommandPalette::new();
    palette.open();
    palette.selected = Some(2);
    let picked = palette.filtered[2];
    let action = palette.confirm();
    assert!(action.is_some());
    assert!(!palette.is_open());
    let PaletteCandidate::Item(picked) = picked else { panic!("expected static item") };
    assert_eq!(palette.recent.first(), Some(&picked));
}

#[test]
fn typing_filters_then_backspace_restores() {
    let mut palette = CommandPalette::new();
    palette.open();
    let full = palette.filtered.len();
    for ch in "zqxjk".chars() {
        palette.input_char(ch);
    }
    assert!(palette.filtered.len() < full, "gibberish should filter most out");
    for _ in 0.."zqxjk".len() {
        palette.backspace();
    }
    assert_eq!(palette.filtered.len(), full, "clearing the query restores the full list");
}

#[test]
fn catppuccin_flavor_search_confirms_the_matching_theme() {
    for (query, theme) in [
        ("frappe", NebulaTheme::CatppuccinFrappe),
        ("frappé", NebulaTheme::CatppuccinFrappe),
        ("macchiato", NebulaTheme::CatppuccinMacchiato),
    ] {
        let mut palette = CommandPalette::new();
        palette.open();
        for ch in query.chars() {
            palette.input_char(ch);
        }
        assert_eq!(palette.confirm(), Some(PaletteAction::SelectTheme(theme)), "{query}");
    }
}

#[test]
fn move_selection_wraps_both_ends() {
    let mut palette = CommandPalette::new();
    palette.open();
    assert_eq!(palette.selected, None);
    palette.move_selection(-1, 5);
    assert_eq!(palette.selected, Some(palette.filtered.len() - 1), "up from top wraps to bottom");
    palette.move_selection(1, 5);
    assert_eq!(palette.selected, Some(0), "down from bottom wraps to top");
}

#[test]
fn visible_window_scrolls_to_keep_selection_in_view() {
    let mut palette = CommandPalette::new();
    palette.open();
    let max = 5;
    // Selection at the top: window starts at 0, selection on row 0.
    let (rows, sel) = palette.visible(max);
    assert_eq!(rows.len(), max);
    assert_eq!(sel, Some(0));
    // Move past the window; the selection pins to the bottom visible row.
    for _ in 0..7 {
        palette.move_selection(1, max);
    }
    assert_eq!(palette.selected, Some(7));
    let (rows, sel) = palette.visible(max);
    assert_eq!(rows.len(), max);
    assert_eq!(sel, Some(max - 1), "selection pinned to bottom row when scrolled");
    // The bottom visible row is the actually-selected item (field .label).
    let PaletteCandidate::Item(index) = palette.filtered[7] else { panic!("expected static item") };
    assert_eq!(rows[max - 1].label, ITEMS[index].label);
}

#[test]
fn profile_modes_keep_their_dismissible_picker_identity() {
    let mut palette = CommandPalette::new();
    assert!(!palette.is_picker());

    palette.open();
    assert!(!palette.is_picker(), "full palette keeps its search focus");

    palette.open_profiles();
    assert!(palette.is_picker(), "new-tab shell selector dismisses on focus loss");

    palette.close();
    assert!(!palette.is_picker());

    palette.open_default_picker();
    assert!(palette.is_picker(), "default-shell selector shares dismissal semantics");

    palette.set_directories(vec![PathBuf::from("D:/workspace")]);
    palette.open_directories();
    assert!(palette.is_picker(), "directory selector shares dismissal semantics");
}

#[test]
fn default_shell_confirmation_preserves_picker_mode_until_action_is_built() {
    let shell = DetectedShell {
        name: "PowerShell".into(),
        id: "pwsh".into(),
        program: "pwsh.exe".into(),
        args: vec![],
    };
    let mut palette = CommandPalette::new();
    palette.set_default_shell_menu(std::slice::from_ref(&shell), &[], "pwsh");
    palette.open_default_picker();

    assert_eq!(palette.confirm(), Some(PaletteAction::SetDefaultShell(shell)));
}

#[test]
fn directory_picker_returns_path_without_inventing_a_shell_command() {
    let path = PathBuf::from("D:/项目 空间");
    let mut palette = CommandPalette::new();
    palette.set_directories(vec![path.clone()]);
    palette.open_directories();
    let (rows, selected) = palette.visible(8);

    assert_eq!(selected, None);
    assert_eq!(rows[0].hint, path.display().to_string());
    assert_eq!(palette.confirm(), Some(PaletteAction::NewAtDirectory(path)));
}

fn local_profile(name: &str, command: &str, shell_id: Option<&str>, id: Option<&str>) -> Profile {
    Profile {
        name: name.into(),
        command: command.into(),
        args: vec![],
        cwd: None,
        shell_id: shell_id.map(String::from),
        terminal_profile_id: id.map(String::from),
        env: Default::default(),
    }
}

#[test]
fn profile_picker_query_filters_rows() {
    let mut palette = CommandPalette::new();
    palette.set_shell_menu(
        &[],
        &[
            local_profile("Windows PowerShell", "powershell.exe", None, None),
            local_profile("Git Bash", "bash.exe", None, None),
        ],
        "powershell",
    );
    palette.open_profiles();

    palette.input_text("git");
    let (rows, _) = palette.visible(8);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].label, "Git Bash");
}

#[test]
fn launcher_filters_cycle_all_ssh_shell_and_reset_selection() {
    let mut palette = CommandPalette::new();
    palette.set_shell_menu(
        &[shell("PowerShell", "powershell", "powershell.exe")],
        &[],
        "powershell",
    );
    palette.set_ssh_hosts(&[("生产机".into(), "root@example.com".into())]);
    palette.open_profiles();

    assert_eq!(palette.launcher_filter(), LauncherFilter::All);
    assert_eq!(palette.visible(10).0.len(), 2);
    palette.move_selection(1, 10);
    assert!(palette.cycle_launcher_filter(1));
    assert_eq!(palette.launcher_filter(), LauncherFilter::Ssh);
    assert_eq!(palette.visible(10).0[0].label, "生产机");
    assert_eq!(palette.selected, None, "切组后不能保留旧分组的行索引");
    assert!(palette.cycle_launcher_filter(1));
    assert_eq!(palette.launcher_filter(), LauncherFilter::Shell);
    assert_eq!(palette.visible(10).0[0].label, "PowerShell");
    assert!(palette.cycle_launcher_filter(1));
    assert_eq!(palette.launcher_filter(), LauncherFilter::All);
    assert!(palette.cycle_launcher_filter(-1));
    assert_eq!(palette.launcher_filter(), LauncherFilter::Shell);
}

#[test]
fn launcher_ssh_confirmation_keeps_the_exact_destination() {
    let mut palette = CommandPalette::new();
    palette.set_shell_menu(&[], &[], "powershell");
    palette.set_ssh_hosts(&[("生产机".into(), "ssh://root@example.com:2222".into())]);
    palette.open_profiles();
    assert!(palette.set_launcher_filter(LauncherFilter::Ssh));

    let (rows, _) = palette.visible(10);
    assert_eq!(rows[0].label, "生产机");
    assert_eq!(rows[0].hint, "ssh://root@example.com:2222");
    assert_eq!(
        palette.confirm(),
        Some(PaletteAction::LaunchSsh("ssh://root@example.com:2222".into()))
    );
}

#[test]
fn launcher_panel_height_stays_fixed_across_filtering() {
    let mut palette = CommandPalette::new();
    palette.set_shell_menu(
        &[shell("CMD", "cmd", "cmd.exe"), shell("PowerShell", "powershell", "powershell.exe")],
        &[],
        "powershell",
    );
    palette.set_ssh_hosts(&[("生产机".into(), "root@example.com".into())]);
    palette.open_profiles();
    let full = palette_layout(
        &palette,
        1600.0,
        900.0,
        1.0,
        8.0,
        crate::display::ui::tokens::Density::Standard,
    )
    .panel
    .3;
    palette.input_text("cmd");
    let filtered = palette_layout(
        &palette,
        1600.0,
        900.0,
        1.0,
        8.0,
        crate::display::ui::tokens::Density::Standard,
    )
    .panel
    .3;
    assert_eq!(full, filtered, "搜索结果变化不能让 launcher 上下跳动");
    palette.set_launcher_filter(LauncherFilter::Ssh);
    let ssh = palette_layout(
        &palette,
        1600.0,
        900.0,
        1.0,
        8.0,
        crate::display::ui::tokens::Density::Standard,
    )
    .panel
    .3;
    assert_eq!(full, ssh, "切换分组不能改变 launcher 高度");
}

#[test]
fn launcher_content_stays_inside_the_panel_at_high_dpi() {
    let shells: Vec<_> = (0..7)
        .map(|index| shell(&format!("Shell {index}"), &format!("shell-{index}"), "shell.exe"))
        .collect();
    let mut palette = CommandPalette::new();
    palette.set_shell_menu(&shells, &[], "shell-0");
    palette.set_ssh_hosts(&[("production".into(), "root@example.com".into())]);
    palette.open_profiles();

    let layout = palette_layout(
        &palette,
        1913.0,
        1110.0,
        1.5,
        12.0,
        crate::display::ui::tokens::Density::Standard,
    );
    let panel_bottom = layout.panel.1 + layout.panel.3;
    let content_bottom = layout.footer.map_or(panel_bottom, |(_, footer_y, _, _)| footer_y);
    assert_eq!(layout.max_rows, 5, "启动器保持紧凑的五行视口");
    assert!(layout.rows.iter().all(|(y, h)| y + h <= content_bottom));
    assert!(layout.groups.iter().all(|(y, _, _)| *y < content_bottom));
    assert!(layout.footer.is_none_or(|(_, y, _, h)| y + h <= panel_bottom));
    let scrollbar = layout.scrollbar.expect("超出五行时必须出现滚动条");
    let left_gap = layout.list.0 - layout.panel.0;
    let row_right = layout.list.0 + layout.list.2;
    let scrollbar_gap = scrollbar.track.0 - row_right;
    assert!((scrollbar_gap - left_gap).abs() < 0.01, "选中行到滚动条的间距必须与左侧面板留白一致");
}

#[test]
fn imported_profile_keeps_shell_icon_and_click_snapshot() {
    let mut profile =
        local_profile("PowerShell 7", r"D:\\tools\\pwsh.exe", Some("pwsh"), Some("pwsh-test"));
    profile.args = vec!["-NoLogo".into()];
    let mut palette = CommandPalette::new();
    palette.set_shell_menu(&[], std::slice::from_ref(&profile), "powershell");
    palette.open_profiles();

    let (rows, _) = palette.visible(8);
    assert_eq!(rows[0].label, "PowerShell 7");
    assert_eq!(rows[0].icon, crate::shell_detect::icon_for_id("pwsh"));
    assert_eq!(palette.click(0, 8), Some(PaletteAction::LaunchProfile(profile)));
}

#[test]
fn imported_profile_can_be_selected_as_default_shell() {
    let shell = shell("CMD", "cmd", r"C:\\Windows\\System32\\cmd.exe");
    let mut profile =
        local_profile("PowerShell 7", r"D:\\tools\\pwsh.exe", Some("pwsh"), Some("pwsh-test"));
    profile.args = vec![];
    let default_id = profile.settings_id().unwrap();
    let mut palette = CommandPalette::new();
    palette.set_default_shell_menu(&[shell], std::slice::from_ref(&profile), &default_id);
    palette.open_default_picker();
    palette.move_selection(1, 8);

    assert_eq!(palette.confirm(), Some(PaletteAction::SetDefaultProfile(profile)));
}

#[test]
fn search_input_and_result_rows_share_compact_height() {
    let palette = CommandPalette::new();
    let layout = palette_layout(
        &palette,
        1600.0,
        900.0,
        1.5,
        12.0,
        crate::display::ui::tokens::Density::Standard,
    );
    assert_eq!(layout.input.3, layout.row_h);
}

fn shell(name: &str, id: &str, program: &str) -> DetectedShell {
    DetectedShell { name: name.into(), id: id.into(), program: program.into(), args: vec![] }
}

#[test]
fn shell_menu_keeps_default_first_without_a_hero_row() {
    let mut palette = CommandPalette::new();
    palette.set_shell_menu(
        &[
            shell("CMD", "cmd", r"C:\Windows\System32\cmd.exe"),
            shell("PowerShell", "powershell", r"C:\Windows\...\powershell.exe"),
        ],
        &[],
        "powershell",
    );
    palette.open_profiles();
    // 检测顺序把 CMD 排前，但默认 shell 仍排在第一；身份只靠 badge，
    // 不再用额外高度破坏列表节奏。
    assert!(!palette.hero_row());
    let (rows, _) = palette.visible(10);
    assert_eq!(rows[0].label, "PowerShell");
    assert!(rows[0].is_default);
    palette.input_char('c');
    assert!(!palette.hero_row());
}

/// 命令列表按分类分组：组的顺序固定（工作目录→标签页→跳转→视图→
/// 工作区→外观→设置→shell），组内保持「最近优先」。表头只在每组第一
/// 行起一次。
#[test]
fn commands_group_by_category_and_headers_start_each_group() {
    let palette = CommandPalette::new();
    let visible = palette.filtered.len().min(24);
    let groups: Vec<_> =
        palette.filtered.iter().take(visible).map(|c| palette.command_group(*c)).collect();
    let mut sorted = groups.clone();
    sorted.sort();
    assert_eq!(groups, sorted, "同一分类的命令必须连续，否则表头会切进组中间");

    let labels = palette.group_labels(visible).unwrap();
    assert_eq!(labels[0].as_ref().map(|(l, _)| l.as_str()), Some("标签页"));
    assert_eq!(labels[1], None, "组内第二行不再起表头");
    // 起表头的次数 == 分类数
    let distinct = {
        let mut seen = groups.clone();
        seen.dedup();
        seen.len()
    };
    assert_eq!(labels.iter().flatten().count(), distinct);
}

/// cwd 未知时整个「工作目录」组不出现——留一组作用在空路径上的死命令
/// 比少一组糟得多。cwd 一到，这组排在最前，路径挂在表头右缘（写一次，
/// 而不是每行重复），「新建标签页」也从标签页组挪进来：它确实继承那个
/// 目录，组名已经把「在此」说清楚了。
#[test]
fn cwd_group_appears_only_with_a_working_directory() {
    let mut palette = CommandPalette::new();
    let without: Vec<_> = palette
        .group_labels(palette.filtered.len())
        .unwrap()
        .into_iter()
        .flatten()
        .map(|(label, _)| label)
        .collect();
    assert!(!without.iter().any(|l| l == "工作目录"), "没有 cwd 就没有这一组");
    assert!(!palette.filtered.iter().any(|&c| matches!(
        c,
        PaletteCandidate::Item(i) if ITEMS[i].action == PaletteAction::CopyCwd
    )));

    palette.set_context(PaletteContext {
        cwd: Some(PathBuf::from("D:\\temp_build\\nebula")),
        sidebar: true,
        panel_resize: false,
        new_tab_inherits_cwd: true,
    });
    let labels = palette.group_labels(palette.filtered.len()).unwrap();
    let (label, context) = labels[0].as_ref().expect("第一行起一条表头");
    assert_eq!(label, "工作目录", "有 cwd 时它排最前");
    assert_eq!(context, "D:\\temp_build\\nebula", "路径挂在表头右缘");
    assert_eq!(
        palette.command_group(palette.filtered[0]),
        CommandGroup::Cwd,
        "「新建标签页」跟着进工作目录组"
    );

    // 配了启动目录：新标签页开在别处，于是它退回标签页组，而复制 / 定位
    // 两条仍然作用在 cwd 上——组还在，只是少一行。
    palette.set_context(PaletteContext {
        cwd: Some(PathBuf::from("D:\\temp_build\\nebula")),
        sidebar: true,
        panel_resize: false,
        new_tab_inherits_cwd: false,
    });
    let new_tab = ITEMS.iter().position(|item| item.action == PaletteAction::NewTab).unwrap();
    assert_eq!(
        palette.command_group(PaletteCandidate::Item(new_tab)),
        CommandGroup::Tabs,
        "开不在那里就不能挂在工作目录标题下"
    );
    assert!(
        palette
            .group_labels(palette.filtered.len())
            .unwrap()
            .into_iter()
            .flatten()
            .any(|(label, _)| label == "工作目录")
    );
}

/// 开关类命令带勾选态，一次性动作不带。列表里同时有两类时，✓ 是唯一
/// 能把它们分开的信号；`None` 与 `Some(false)` 的区别不能丢——后者是
/// 「开关，当前关着」，前者是「这行根本不是开关」。
#[test]
fn toggle_rows_carry_their_current_state() {
    let mut palette = CommandPalette::new();
    palette.set_context(PaletteContext {
        cwd: None,
        sidebar: true,
        panel_resize: false,
        new_tab_inherits_cwd: true,
    });
    let row_of = |palette: &CommandPalette, action: PaletteAction| {
        let index = ITEMS.iter().position(|item| item.action == action).unwrap();
        palette.row_for(PaletteCandidate::Item(index)).checked
    };
    assert_eq!(row_of(&palette, PaletteAction::ToggleSidebar), Some(true));
    assert_eq!(row_of(&palette, PaletteAction::TogglePanelResize), Some(false));
    assert_eq!(row_of(&palette, PaletteAction::NewTab), None, "一次性动作不是开关");
}

/// 表头跟着滚动窗口走。此前 `group_labels` 取的是 `filtered` 的**前 N
/// 条**、行取的是滚动后的窗口，两边基准不同：往下翻一页，行换了、表头
/// 还写着列表开头那几组，标题于是指着一批已经滚走的行。
#[test]
fn headers_follow_the_scrolled_window() {
    const MAX_ROWS: usize = 4;
    let mut palette = CommandPalette::new();
    palette.open();
    palette.set_context(PaletteContext {
        cwd: Some(PathBuf::from("D:\\temp_build\\nebula")),
        sidebar: false,
        panel_resize: false,
        new_tab_inherits_cwd: true,
    });
    assert!(palette.filtered.len() > MAX_ROWS * 2, "要够长才能翻页");

    let group_at =
        |palette: &CommandPalette, index: usize| palette.command_group(palette.filtered[index]);
    let top_label = |palette: &CommandPalette| {
        palette.group_labels(MAX_ROWS).unwrap()[0].as_ref().map(|(l, _)| l.clone())
    };
    assert_eq!(top_label(&palette), Some(group_at(&palette, 0).label(palette.language)));

    // 一路下翻到第 9 行：窗口变成 6..10，表头必须跟着换成第 6 行那一组。
    palette.move_selection(9, MAX_ROWS);
    let start = palette.scroll_start(MAX_ROWS);
    assert_eq!(start, 6, "选中行停在底行");
    let labels = palette.group_labels(MAX_ROWS).unwrap();
    let (rows, selected) = palette.visible(MAX_ROWS);
    assert_eq!(labels.len(), rows.len(), "表头与行必须逐条对齐");
    assert_eq!(selected, Some(MAX_ROWS - 1));
    assert_eq!(
        top_label(&palette),
        Some(group_at(&palette, start).label(palette.language)),
        "窗口首行永远起一条表头，写的是**它自己**那一组"
    );
    // 窗口内其余各行只在换组时起表头。
    for (offset, label) in labels.iter().enumerate().skip(1) {
        let changed = group_at(&palette, start + offset) != group_at(&palette, start + offset - 1);
        assert_eq!(label.is_some(), changed, "第 {offset} 行的表头判定与实际换组不符");
    }
}

#[test]
fn wheel_scroll_uses_an_independent_clamped_window() {
    const MAX_ROWS: usize = 5;
    let mut palette = CommandPalette::new();
    palette.open();
    assert!(palette.filtered.len() > MAX_ROWS);

    assert!(palette.scroll_by(3, MAX_ROWS));
    assert_eq!(palette.scroll_start(MAX_ROWS), 3);
    let expected = palette.row_for(palette.filtered[3]).label;
    let (rows, selected) = palette.visible(MAX_ROWS);
    assert_eq!(rows[0].label, expected);
    assert_eq!(selected, Some(0), "命令面板默认执行当前窗口首行");

    assert!(palette.scroll_by(i32::MAX, MAX_ROWS));
    assert_eq!(palette.scroll_start(MAX_ROWS), palette.filtered.len() - MAX_ROWS);
    assert!(!palette.scroll_by(1, MAX_ROWS), "列表底部继续下滚应保持不变");
}

#[test]
fn overflowing_palette_exposes_a_draggable_scrollbar() {
    const MAX_ROWS: usize = 8;
    let mut palette = CommandPalette::new();
    palette.open();
    let layout = palette_layout(
        &palette,
        1200.0,
        900.0,
        1.0,
        8.0,
        crate::display::ui::tokens::Density::Standard,
    );
    assert_eq!(layout.max_rows, MAX_ROWS);
    let scrollbar = layout.scrollbar.expect("长命令列表必须显示滚动条");

    let (tx, ty, tw, th) = scrollbar.track;
    assert!(scrollbar.hit_test(tx + tw * 0.5, ty + th - 1.0));
    assert!(palette.scrollbar_press(tx + tw * 0.5, ty + th - 1.0, layout.max_rows, scrollbar,));
    assert_eq!(palette.scroll_start(MAX_ROWS), palette.filtered.len() - MAX_ROWS);
    assert!(palette.scrollbar_dragging());
    assert!(palette.end_scrollbar_drag());
}

/// 分组表头的前提是同来源的行**连续**。模糊搜索按得分排序会把两家的
/// 会话打散，所以 refilter 末尾必须再做一次稳定划分；打头的那一组是
/// 拥有最新一条会话的来源，「我刚才在做的那件事」不会被压到第二组。
#[test]
fn ai_sessions_stay_grouped_by_source_even_while_searching() {
    use crate::ai_agents::AgentKind::{Claude, Codex};
    let row = |source, label: &str| AiSessionRow {
        label: label.to_owned(),
        hint: String::new(),
        search: label.to_owned(),
        command: String::new(),
        source,
    };
    let mut palette = CommandPalette::new();
    // 交错到达，最新的一条（首行）是 claude。
    palette.open_ai_sessions(vec![
        row(Claude, "aa 修复"),
        row(Codex, "ab 修复"),
        row(Claude, "ac 修复"),
        row(Codex, "ad 修复"),
    ]);
    let sources = |p: &CommandPalette| -> Vec<_> {
        p.filtered
            .iter()
            .map(|c| match c {
                PaletteCandidate::AiSession(i) => p.ai_sessions[*i].source,
                _ => unreachable!(),
            })
            .collect()
    };
    assert_eq!(sources(&palette), vec![Claude, Claude, Codex, Codex], "空查询就该分好组");
    let labels = palette.group_labels(4).unwrap();
    assert_eq!(labels[0].as_ref().map(|(l, _)| l.as_str()), Some("CLAUDE CODE 会话"));
    assert_eq!(labels[1], None, "组内第二行不再起表头");
    assert_eq!(labels[2].as_ref().map(|(l, _)| l.as_str()), Some("CODEX 会话"));
    assert_eq!(labels[3], None);
}

#[test]
fn ai_session_panel_height_stays_fixed_while_filtering() {
    use crate::ai_agents::AgentKind::{Claude, Codex};
    let rows = (0..12)
        .map(|index| AiSessionRow {
            label: format!("session {index}"),
            hint: String::new(),
            search: if index == 0 {
                "unique needle".to_owned()
            } else {
                format!("session {index}")
            },
            command: String::new(),
            source: if index % 2 == 0 { Claude } else { Codex },
        })
        .collect();
    let mut palette = CommandPalette::new();
    palette.open_ai_sessions(rows);
    let full = palette_layout(
        &palette,
        1600.0,
        1000.0,
        1.0,
        8.0,
        crate::display::ui::tokens::Density::Standard,
    )
    .panel
    .3;

    palette.input_text("unique needle");
    assert_eq!(palette.filtered.len(), 1);
    let filtered = palette_layout(
        &palette,
        1600.0,
        1000.0,
        1.0,
        8.0,
        crate::display::ui::tokens::Density::Standard,
    )
    .panel
    .3;

    assert_eq!(filtered, full, "过滤结果不能改变 AI 会话面板高度");
}

#[test]
fn launcher_rows_are_equal_and_chip_hit_test_matches() {
    let mut palette = CommandPalette::new();
    palette.set_shell_menu(
        &[
            shell("CMD", "cmd", r"C:\Windows\System32\cmd.exe"),
            shell("PowerShell", "powershell", r"C:\Windows\...\powershell.exe"),
        ],
        &[],
        "powershell",
    );
    palette.set_ssh_hosts(&[("生产机".into(), "root@192.0.2.10".into())]);
    palette.open_profiles();
    let layout = palette_layout(
        &palette,
        1600.0,
        900.0,
        1.0,
        8.0,
        crate::display::ui::tokens::Density::Standard,
    );
    assert_eq!(layout.rows.len(), 3);
    assert_eq!(layout.chips.len(), 3);
    assert_eq!(
        layout.chips.iter().map(|chip| chip.label).collect::<Vec<_>>(),
        ["全部", "SSH", "Shell"]
    );
    assert_eq!(layout.chips.iter().map(|chip| chip.count).collect::<Vec<_>>(), [3, 1, 2]);
    let (first_y, first_h) = layout.rows[0];
    let (row_y, row_h) = layout.rows[1];
    assert_eq!(first_h, row_h, "默认项与普通项必须等高");
    assert!(row_y - first_y > first_h, "类别切换必须留出标题的分隔空间");
    assert_eq!(
        layout.groups.iter().map(|(_, label, _)| label.as_str()).collect::<Vec<_>>(),
        ["推荐", "所有 Shell", "SSH 主机"]
    );
    let (px, ..) = layout.panel;
    let icon_tile_x = layout.list.0 + (LAUNCHER_CONTENT_INSET - 8.0);
    let icon_ink_x = launcher_icon_ink_span(icon_tile_x, 1.0).0;
    assert_eq!(layout.chips[0].rect.0, icon_ink_x, "chip 左缘必须与 SSH glyph 的目标墨迹线对齐");
    assert_eq!(layout.row_at(px + 10.0, first_y + first_h / 2.0), Some(0));
    assert_eq!(layout.row_at(px + 10.0, row_y + row_h / 2.0), Some(1));
    assert_eq!(layout.row_at(px + 10.0, first_y - 2.0), None, "chip 分组区不是行");
    assert_eq!(layout.row_at(px - 20.0, first_y + 2.0), None, "面板外不命中");
    let ssh = &layout.chips[1];
    assert_eq!(layout.chip_at(ssh.rect.0 + 2.0, ssh.rect.1 + 2.0), Some(LauncherFilter::Ssh));
    let (_, band_y, _, band_h) = layout.chip_band.expect("launcher 必须有 chip 背景带");
    for chip in &layout.chips {
        let chip_center = chip.rect.1 + chip.rect.3 * 0.5;
        let band_center = band_y + band_h * 0.5;
        assert!((chip_center - band_center).abs() < 0.01, "chip 必须与背景带垂直居中");
    }
}

#[test]
fn launcher_pane_respects_reserved_workspace_bounds() {
    let mut palette = CommandPalette::new();
    palette.set_shell_menu(&[shell("PowerShell", "powershell", "pwsh.exe")], &[], "powershell");
    palette.open_profiles();

    let left = 230.0;
    let right = 1300.0;
    let layout = palette_layout_with_workspace_bounds(
        &palette,
        1600.0,
        900.0,
        1.0,
        8.0,
        crate::display::ui::tokens::Density::Standard,
        Some((left, right)),
    );
    let (panel_x, _, panel_w, _) = layout.panel;
    assert!(panel_x >= left);
    assert!(panel_x + panel_w <= right);
    assert!(layout.input.0 >= left);
    assert!(layout.input.0 + layout.input.2 <= right);
}

#[test]
fn command_and_jump_panels_match_launcher_workspace_width() {
    use crate::ai_sessions::AiSessionSource;

    let bounds = (230.0, 1300.0);
    let layout = |palette: &CommandPalette| {
        palette_layout_with_workspace_bounds(
            palette,
            1600.0,
            1000.0,
            1.0,
            8.0,
            crate::display::ui::tokens::Density::Standard,
            Some(bounds),
        )
    };

    let mut launcher = CommandPalette::new();
    launcher.set_shell_menu(
        &[shell("PowerShell", "powershell", "powershell.exe")],
        &[],
        "powershell",
    );
    launcher.open_profiles();

    let mut commands = CommandPalette::new();
    commands.open();

    let mut jump = CommandPalette::new();
    jump.open_ai_sessions(vec![AiSessionRow {
        label: "继续修复".into(),
        hint: "nebula · 刚刚".into(),
        search: "继续修复 nebula".into(),
        command: "codex resume test".into(),
        source: AiSessionSource::Codex,
    }]);

    let launcher_panel = layout(&launcher).panel;
    for panel in [layout(&commands).panel, layout(&jump).panel] {
        assert_eq!(panel.0, launcher_panel.0, "快捷面板必须共享工作区左缘");
        assert_eq!(panel.2, launcher_panel.2, "快捷面板必须与 Shell 选择器同宽");
    }
}

#[test]
fn launcher_chip_count_stays_inside_pill_at_double_digits() {
    let shells: Vec<_> = (0..10)
        .map(|index| DetectedShell {
            name: format!("Shell {index}"),
            id: format!("shell-{index}"),
            program: format!(r"C:\Shells\{index}\shell.exe"),
            args: Vec::new(),
        })
        .collect();
    let mut palette = CommandPalette::new();
    palette.set_shell_menu(&shells, &[], "shell-0");
    palette.set_ssh_hosts(&[("生产机".into(), "root@192.0.2.10".into())]);
    palette.open_profiles();

    let scale = 1.25;
    let cell_w = 10.5;
    let layout = palette_layout(
        &palette,
        1600.0,
        900.0,
        scale,
        cell_w,
        crate::display::ui::tokens::Density::Standard,
    );
    assert_eq!(layout.chips.iter().map(|chip| chip.count).collect::<Vec<_>>(), [11, 1, 10]);

    for chip in &layout.chips {
        let count = chip.count.to_string();
        let (label_x, count_x) = launcher_chip_text_x(chip, &count, cell_w, scale);
        let label_right = label_x + text_width_cols(chip.label) as f32 * cell_w;
        let count_right = count_x + text_width_cols(&count) as f32 * cell_w;
        assert!((count_x - label_right - LAUNCHER_CHIP_TEXT_GAP * scale).abs() < 0.01);
        assert!(
            count_right <= chip.rect.0 + chip.rect.2 - LAUNCHER_CHIP_PAD_X * scale + 0.01,
            "计数必须完整落在 chip 右内边距之前"
        );
    }
}

#[test]
fn command_layout_rows_stay_uniform() {
    let mut palette = CommandPalette::new();
    palette.open();
    let layout = palette_layout(
        &palette,
        1600.0,
        900.0,
        1.0,
        8.0,
        crate::display::ui::tokens::Density::Standard,
    );
    assert_eq!(layout.rows.len(), layout.max_rows.min(palette.filtered.len()));
    for pair in layout.rows.windows(2) {
        assert_eq!(pair[0].1, pair[1].1, "命令列表保持等高行");
        assert_eq!(pair[1].0 - pair[0].0, pair[0].1, "无缝隙");
    }
}

#[test]
fn detail_paths_share_a_right_edge_after_ellipsis() {
    let right = 900.0;
    let cell_w = 10.0;
    for value in ["cmd.exe", r"C:\Program Files\PowerShell\7\pwsh.exe"] {
        let (shown, x) = fit_right_detail(value, 18, right, cell_w);
        assert_eq!(x + text_width_cols(&shown) as f32 * cell_w, right);
        assert!(text_width_cols(&shown) <= 18);
    }
}

#[test]
fn long_paths_keep_their_root_and_ellipsize_at_the_tail() {
    // 2026-07-29 裁定：溢出保头部（盘符/根上下文），尾部省略号——
    // 叶名辨识交给标签和推荐卡的完整路径。
    let shown = fit_head(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe", 20);
    assert!(shown.starts_with("C:\\Windows") && shown.ends_with('…'), "got {shown}");
}

#[test]
fn tail_ellipsis_counts_display_columns_not_chars() {
    // 目录 picker 的路径可含 CJK；按 char 数裁会溢出面板。
    let shown = fit_head("D:/项目/一个很长的子目录名字", 10);
    let cols: usize = shown.chars().map(|c| c.width().unwrap_or(0)).sum();
    assert!(cols <= 10, "按显示列宽裁剪，实测 {cols} 列");
}

#[test]
fn select_all_copy_and_paste_replace_the_query() {
    let mut palette = CommandPalette::new();
    palette.open();
    palette.input_text("old query");
    palette.select_all();
    assert_eq!(palette.selected_text().as_deref(), Some("old query"));
    palette.input_text("new\r\nquery");
    assert_eq!(palette.query(), "newquery");
    assert!(!palette.query_all_selected());
}
