use super::*;
use gpui::{Modifiers, TestAppContext, VisualTestContext, point};

fn open(
    _path: std::path::PathBuf,
    cx: &mut TestAppContext,
) -> (Entity<NebulaWorkspace>, VisualTestContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        super::super::init(cx);
        cx.set_reduce_motion(true);
        windowing::initialize(cx, crate::runtime_api::RuntimeHub::new());
    });
    let mut workspace = None;
    let (_, mut window) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            NebulaWorkspace::new(
                window,
                None,
                None,
                1,
                crate::runtime_api::RuntimeHub::new(),
                windowing::WorkspaceStartup::Empty,
                windowing::WindowRole::Regular,
                cx,
            )
        });
        view.update(cx, |view, cx| {
            view.side_panel.open = true;
            cx.notify();
        });
        workspace = Some(view.clone());
        Root::new(view, window, cx)
    });
    window.update(|window, _| window.activate_window());
    window.run_until_parked();
    (workspace.unwrap(), window.clone())
}

#[test]
fn width_limits_keep_room_for_the_sidebar_without_losing_preference() {
    assert_eq!(panel_width(320.0, 1400.0), 320.0);
    assert_eq!(panel_width(1000.0, 1400.0), MAX_WIDTH);
    assert_eq!(panel_width(-1.0, 1400.0), MIN_WIDTH);
    assert_eq!(panel_width(500.0, 400.0), 184.0);
    assert_eq!(panel_width(500.0, 1400.0), 500.0);
}

#[gpui::test]
fn switching_to_instant_removes_closed_panel_geometry(cx: &mut TestAppContext) {
    use crate::gpui_shell::config::Settings;
    use pebrel_settings::TabRevealName;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("instant.md");
    std::fs::write(&path, "# Heading\n\nBody").unwrap();
    let (workspace, mut cx) = open(path, cx);
    cx.update(|_, cx| {
        cx.set_global(Settings::load(pebrel_settings::ThemeName::Nord));
        // 必须保留真实动画路径，否则系统减弱动态效果会掩盖偏好切换的问题。
        cx.set_reduce_motion(false);
    });
    for close_before_switch in [false, true] {
        workspace.update(&mut cx, |view, cx| {
            cx.global_mut::<Settings>().tab_reveal = TabRevealName::Slide;
            view.toggle_side_panel(view.side_panel.view, cx);
            view.toggle_side_panel(view.side_panel.view, cx);
            if close_before_switch {
                view.toggle_side_panel(view.side_panel.view, cx);
            }
            assert!(view.side_panel_anim_armed);
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|window, cx| {
            cx.global_mut::<Settings>().tab_reveal = TabRevealName::Instant;
            window.refresh();
            window.draw(cx).clear(cx);
        });
        if !close_before_switch {
            assert!(cx.debug_bounds("workspace-details-slot").unwrap().size.width > px(0.0));
            let close = cx.debug_bounds("toggle-right-sidebar").unwrap();
            cx.simulate_click(close.center(), Modifiers::default());
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        assert!(cx.debug_bounds("workspace-details-slot").is_none());
        workspace.read_with(&cx, |view, _| {
            assert!(!view.side_panel.open);
            assert!(!view.side_panel_anim_armed);
        });
        workspace.update(&mut cx, |view, cx| view.toggle_side_panel(view.side_panel.view, cx));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("workspace-details-slot").unwrap().size.width > px(0.0));
    }
    cx.update(|window, cx| {
        workspace.update(cx, |view, cx| view.open_settings(window, cx));
        window.draw(cx).clear(cx);
    });
    assert!(cx.debug_bounds("workspace-details-slot").is_none());
    cx.update(|window, cx| {
        workspace.update(cx, |view, cx| view.leave_settings(window, cx));
        window.draw(cx).clear(cx);
    });
    assert!(cx.debug_bounds("workspace-details-slot").unwrap().size.width > px(0.0));
}

#[gpui::test]
fn file_path_edit_navigates_and_keeps_the_last_directory_on_error_or_escape(
    cx: &mut TestAppContext,
) {
    let select_all = match crate::platform::Platform::current() {
        crate::platform::Platform::MacOS => "cmd-a",
        _ => "ctrl-a",
    };
    let fixture_root = tempfile::tempdir().unwrap();
    let fixture_parent = tempfile::tempdir_in(fixture_root.path()).unwrap();
    // 系统临时目录的深度因平台而异；主动嵌套才能稳定覆盖三级面包屑的祖先菜单。
    let directory = tempfile::tempdir_in(fixture_parent.path()).unwrap();
    let path = directory.path().join("sidebar.md");
    let target = directory.path().join("中文 folder");
    std::fs::write(&path, "# Heading").unwrap();
    std::fs::create_dir(&target).unwrap();
    let process_cwd = std::env::current_dir().unwrap();
    let (workspace, mut cx) = open(path, cx);
    workspace.update(&mut cx, |view, cx| {
        view.side_panel.view = PanelView::Files;
        view.side_panel.set_custom_root(directory.path().to_path_buf());
        cx.notify();
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let path_button = cx.debug_bounds("file-tree-path").unwrap();
    let breadcrumbs = cx.debug_bounds("file-tree-breadcrumbs").unwrap();
    assert!(
        path_button.right() <= breadcrumbs.right() + px(0.5),
        "current directory must stay inside the clickable breadcrumb bar"
    );
    cx.simulate_click(path_button.center(), Modifiers::default());
    cx.simulate_keystrokes(select_all);
    cx.simulate_input("中文 folder");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    workspace.read_with(&cx, |view, _| {
        assert!(view.file_tree_path.is_none());
        assert_eq!(
            view.side_panel.root().unwrap().canonicalize().unwrap(),
            target.canonicalize().unwrap()
        );
    });
    assert_eq!(std::env::current_dir().unwrap(), process_cwd);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let empty = cx.debug_bounds("file-tree-empty").unwrap();
    let message = cx.debug_bounds("file-tree-empty-message").unwrap();
    assert!((f32::from(empty.center().x - message.center().x)).abs() <= 1.0);
    assert!((f32::from(empty.center().y - message.center().y)).abs() <= 1.0);
    let path_button = cx.debug_bounds("file-tree-path").unwrap();
    cx.simulate_click(path_button.center(), Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(cx.debug_bounds("file-tree-path-editor").is_some());
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    workspace.read_with(&cx, |view, _| {
        assert!(
            view.file_tree_path.is_none(),
            "submitting the current directory must succeed: {:?}",
            view.file_tree_path_error()
        );
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let path_button = cx.debug_bounds("file-tree-path").unwrap();
    cx.simulate_click(path_button.center(), Modifiers::default());
    cx.simulate_keystrokes(select_all);
    cx.simulate_input("missing-directory");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    workspace.read_with(&cx, |view, _| {
        assert!(view.file_tree_path_error().is_some());
        assert_eq!(
            view.side_panel.root().unwrap().canonicalize().unwrap(),
            target.canonicalize().unwrap()
        );
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    workspace.read_with(&cx, |view, _| assert!(view.file_tree_path.is_none()));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let parent = cx.debug_bounds("file-tree-crumb-parent").unwrap();
    cx.simulate_click(parent.center(), Modifiers::default());
    cx.run_until_parked();
    workspace.read_with(&cx, |view, _| {
        assert_eq!(
            view.side_panel.root().unwrap().canonicalize().unwrap(),
            directory.path().canonicalize().unwrap()
        );
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let overflow = cx.debug_bounds("file-tree-crumb-overflow").unwrap();
    assert!(
        cx.debug_bounds("file-tree-crumb-0").is_none(),
        "earlier levels belong in the ancestor menu"
    );
    cx.simulate_click(overflow.center(), Modifiers::default());
    cx.run_until_parked();
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    workspace.read_with(&cx, |view, _| {
        let root = view.side_panel.root().unwrap().canonicalize().unwrap();
        let directory = directory.path().canonicalize().unwrap();
        assert_ne!(root, directory, "selecting an ancestor must navigate");
        assert!(directory.starts_with(root));
    });
}

#[gpui::test]
fn shared_sidebar_drag_changes_actual_geometry_and_escape_cancels(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sidebar.md");
    std::fs::write(&path, "# Heading\n\nBody").unwrap();
    let (workspace, mut cx) = open(path, cx);
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    let before = cx.debug_bounds("workspace-details-slot").unwrap();
    let handle = cx.debug_bounds("workspace-details-resize").unwrap();
    assert!(handle.size.width >= px(8.0));
    assert_eq!(handle.top(), px(0.0), "resize must include the titlebar");
    let start = handle.center();
    let target = point(start.x - px(40.0), start.y);
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(target, Some(MouseButton::Left), Modifiers::default());
    cx.run_until_parked();
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    let after = cx.debug_bounds("workspace-details-slot").unwrap();
    assert!(after.size.width > before.size.width, "{before:?} -> {after:?}");
    cx.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    assert!(workspace.read_with(&cx, |view, _| view.details_panel.resize.is_none()));
    cx.update(|window, cx| {
        assert!(window.selected_text(cx).is_empty());
        let _ = window.draw(cx);
    });
    let start = cx.debug_bounds("workspace-details-resize").unwrap().center();
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(workspace.read_with(&cx, |view, _| view.details_panel.resize.is_none()));
}

#[gpui::test]
fn both_sidebar_drags_commit_outside_the_window_after_non_client_moves(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("outside-release.md");
    std::fs::write(&path, "# Heading\n\nBody").unwrap();
    let (workspace, mut cx) = open(path, cx);
    for left in [true, false] {
        workspace.update(&mut cx, |view, cx| {
            view.sidebar_collapsed = false;
            view.tabs_position = pebrel_settings::TabsPositionName::Sidebar;
            view.side_panel.open = true;
            cx.notify();
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let handle = if left { "sidebar-resize-handle" } else { "workspace-details-resize" };
        let start = cx.debug_bounds(handle).unwrap().center();
        let outside = cx.update(|window, _| {
            point(if left { px(-100.0) } else { window.viewport_size().width + px(100.0) }, start.y)
        });
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_mouse_move(outside, Some(MouseButton::Left), Modifiers::default());
        cx.run_until_parked();
        workspace.read_with(&cx, |view, _| {
            let drag = if left { view.sidebar_resizing } else { view.details_panel.resize };
            assert!(drag.is_some_and(|drag| drag.close));
        });
        // Windows can send this while crossing its non-client border, before the release.
        cx.simulate_mouse_move(outside, None, Modifiers::default());
        cx.run_until_parked();
        assert!(workspace.read_with(&cx, |view, _| view.pointer_drag_active()));
        cx.simulate_mouse_up(outside, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        workspace.read_with(&cx, |view, _| {
            assert!(!view.pointer_drag_active());
            assert!(if left { view.sidebar_collapsed } else { !view.side_panel.open });
        });
        // A duplicate bubbled release must not reopen the panel or leave a new gesture.
        cx.simulate_mouse_up(start, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        assert!(!workspace.read_with(&cx, |view, _| view.pointer_drag_active()));
    }
}

#[gpui::test]
fn sidebar_tabs_keep_square_hit_targets_and_files_precedes_git(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("controls.md");
    std::fs::write(&path, "# Heading").unwrap();
    let (workspace, mut cx) = open(path, cx);
    workspace.update(&mut cx, |view, cx| {
        view.side_panel.view = PanelView::Git;
        cx.notify();
    });
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    let files = cx.debug_bounds("side-panel-files").unwrap();
    assert_eq!(files.size, size(px(32.0), px(32.0)));
    let git_selected = cx.debug_bounds("side-panel-git").unwrap();
    assert_eq!(git_selected.size.height, px(32.0), "side-panel-git: {git_selected:?}");
    assert!(git_selected.size.width > px(32.0), "side-panel-git: {git_selected:?}");
    assert!(cx.debug_bounds("workspace-details-close").is_none());
    assert!(files.right() <= git_selected.left());
    let corner = point(files.left() + px(3.0), files.top() + px(3.0));
    cx.simulate_mouse_down(corner, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(corner, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    workspace.read_with(&cx, |view, _| assert_eq!(view.side_panel.view, PanelView::Files));
    assert!(cx.debug_bounds("side-panel-files").unwrap().size.width > px(32.0));
    let git_unselected = cx.debug_bounds("side-panel-git").unwrap();
    assert_eq!(git_unselected.size.width, px(32.0), "side-panel-git: {git_unselected:?}");
    assert_eq!(git_unselected.size.height, px(32.0), "side-panel-git: {git_unselected:?}");
    // 真实打开、悬停和反复切换过滤按钮，覆盖组件内外重复注册 hover 的崩溃路径。
    for id in ["file-search-match-case", "file-search-whole-word", "file-search-regex"] {
        let enabled = |view: &NebulaWorkspace| {
            let options = view.side_panel.file_search_options();
            match id {
                "file-search-match-case" => options.match_case,
                "file-search-whole-word" => options.whole_word,
                _ => options.regex,
            }
        };
        let initial = workspace.read_with(&cx, |view, _| enabled(view));
        let button = cx.debug_bounds(id).unwrap();
        cx.simulate_mouse_move(button.center(), None, Modifiers::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_click(button.center(), Modifiers::default());
        cx.run_until_parked();
        assert_ne!(workspace.read_with(&cx, |view, _| enabled(view)), initial);
        cx.simulate_click(button.center(), Modifiers::default());
        cx.run_until_parked();
        assert_eq!(workspace.read_with(&cx, |view, _| enabled(view)), initial);
    }
    let selected = cx.debug_bounds("side-panel-files").unwrap().center();
    cx.simulate_mouse_down(selected, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(selected, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    assert!(!workspace.read_with(&cx, |view, _| view.side_panel.open));
}

#[gpui::test]
fn right_sidebar_stops_at_minimum_then_closes_on_release_and_reopens_at_previous_width(
    cx: &mut TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("detent.md");
    std::fs::write(&path, "# Heading").unwrap();
    let (workspace, mut cx) = open(path, cx);
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    let original = workspace.read_with(&cx, |view, _| view.details_panel.width);
    let start = cx.debug_bounds("workspace-details-resize").unwrap().center();
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    let minimum = point(start.x + px(original - MIN_WIDTH + 18.0), start.y);
    cx.simulate_mouse_move(minimum, Some(MouseButton::Left), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(workspace.read_with(&cx, |view, _| view.details_panel.width), MIN_WIDTH);
    assert!(workspace.read_with(&cx, |view, _| view.side_panel.open));
    let close = point(start.x + px(original - MIN_WIDTH + 100.0), start.y);
    cx.simulate_mouse_move(close, Some(MouseButton::Left), Modifiers::default());
    cx.run_until_parked();
    assert!(workspace.read_with(&cx, |view, _| view.side_panel.open));
    cx.simulate_mouse_up(close, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    assert!(!workspace.read_with(&cx, |view, _| view.side_panel.open));
    workspace.update(&mut cx, |view, cx| view.toggle_side_panel(view.side_panel.view, cx));
    assert_eq!(workspace.read_with(&cx, |view, _| view.details_panel.width), original);
}

#[gpui::test]
fn left_sidebar_close_and_escape_share_the_right_sidebar_detent(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("left.md");
    std::fs::write(&path, "# Heading").unwrap();
    let (workspace, mut cx) = open(path, cx);
    let original = workspace.read_with(&cx, |view, _| view.sidebar_width);
    cx.update(|window, cx| {
        workspace.update(cx, |view, cx| {
            view.sidebar_collapsed = false;
            view.sidebar_resizing =
                Some(super::super::sidebar_resize::ResizeDrag::new(original, original));
            cx.notify();
        });
        let _ = window.draw(cx);
    });
    let close = point(px(pebrel_settings::MIN_SIDEBAR_WIDTH - 100.0), px(200.0));
    cx.simulate_mouse_move(close, Some(MouseButton::Left), Modifiers::default());
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(workspace.read_with(&cx, |view, _| view.sidebar_width), original);
    assert!(!workspace.read_with(&cx, |view, _| view.sidebar_collapsed));
    cx.update(|window, cx| {
        workspace.update(cx, |view, cx| {
            view.sidebar_resizing =
                Some(super::super::sidebar_resize::ResizeDrag::new(original, original));
            cx.notify();
        });
        let _ = window.draw(cx);
    });
    cx.simulate_mouse_move(close, Some(MouseButton::Left), Modifiers::default());
    cx.run_until_parked();
    cx.simulate_mouse_up(close, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    assert!(workspace.read_with(&cx, |view, _| view.sidebar_collapsed));
    assert_eq!(workspace.read_with(&cx, |view, _| view.sidebar_width), original);
}

#[gpui::test]
fn teams_toolbar_opens_one_tab_and_restores_the_terminal_drawer(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let (workspace, mut cx, _) = super::super::pane_header::native_tests::open_split_fixture(
        cx, pebrel_settings::TabsPositionName::Top, directory.path(),
    );
    cx.simulate_resize(gpui::size(px(1200.), px(900.)));
    cx.update(|window, cx| {
        workspace.update(cx, |view, cx| {
            view.select_side_panel_view(PanelView::Git, cx);
            view.details_panel.width = 385.;
        });
        window.draw(cx).clear(cx);
    });
    let terminal = workspace.read_with(&cx, |view, _| view.active);
    assert!(cx.debug_bounds("side-panel-teams").is_none());
    let teams = cx.debug_bounds("workspace-teams").unwrap();
    for _ in 0..2 {
        cx.simulate_click(teams.center(), Modifiers::default());
        draw_frame(&mut cx);
        workspace.read_with(&cx, |view, _| {
            assert!(view.chat_in_main());
            assert_eq!(view.tabs.iter().filter(|t| matches!(t, WorkspaceTab::Chat { .. })).count(), 1);
            assert!(view.side_panel.open && view.side_panel.view == PanelView::Git);
        });
        assert!(cx.debug_bounds("workspace-details-slot").is_none());
    }
    assert!(cx.debug_bounds("teams-empty").is_some());
    cx.update(|window, cx| workspace.update(cx, |view, cx| view.activate_tab(terminal, window, cx)));
    draw_frame(&mut cx);
    assert!(cx.debug_bounds("side-panel-git").is_some());
    assert_eq!(workspace.read_with(&cx, |view, _| view.details_panel.width), 385.);
}

#[gpui::test]
fn terminal_returns_apply_real_side_panel_state_without_replaying_animation(
    cx: &mut TestAppContext,
) {
    use crate::gpui_shell::config::Settings;
    use pebrel_settings::TabRevealName;

    let directory = tempfile::tempdir().unwrap();
    let (workspace, mut cx, _) = super::super::pane_header::native_tests::open_split_fixture(
        cx,
        pebrel_settings::TabsPositionName::Top,
        directory.path(),
    );
    cx.simulate_resize(gpui::size(px(1200.), px(900.)));
    cx.update(|_, cx| {
        cx.set_global(Settings::load(pebrel_settings::ThemeName::Nord));
        cx.global_mut::<Settings>().tab_reveal = TabRevealName::Slide;
        cx.set_reduce_motion(false);
    });
    let terminal = workspace.read_with(&cx, |view, _| view.active);
    workspace.update(&mut cx, |view, cx| {
        view.side_panel.open = true;
        view.details_panel.width = 320.0;
        cx.notify();
    });
    draw_single_frame(&mut cx);
    let open_width = cx.debug_bounds("workspace-details-slot").unwrap().size.width;
    assert_eq!(open_width, px(320.0));

    // Explicit close arms the 240 ms close slide; Teams unmounts the slot.
    // Returning to the terminal must keep the full width on frame one.
    workspace.update(&mut cx, |view, cx| {
        view.toggle_side_panel(view.side_panel.view, cx);
        assert!(!view.side_panel.open);
        assert!(view.side_panel_anim_armed);
    });
    cx.update(|window, cx| workspace.update(cx, |view, cx| view.open_chat_tab(window, cx)));
    draw_single_frame(&mut cx);
    assert!(workspace.read_with(&cx, |view, _| view.chat_in_main()));
    assert!(cx.debug_bounds("workspace-details-slot").is_none());
    for _ in 0..2 {
        cx.update(|window, cx| {
            workspace.update(cx, |view, cx| view.activate_tab(terminal, window, cx))
        });
        draw_single_frame(&mut cx);
        assert!(
            cx.debug_bounds("workspace-details-slot").is_none(),
            "closed panel must not replay the close animation after Teams"
        );
        assert!(!workspace.read_with(&cx, |view, _| view.side_panel_anim_armed));
        cx.update(|window, cx| workspace.update(cx, |view, cx| view.open_chat_tab(window, cx)));
        draw_single_frame(&mut cx);
        assert!(cx.debug_bounds("workspace-details-slot").is_none());
    }
    cx.update(|window, cx| workspace.update(cx, |view, cx| view.activate_tab(terminal, window, cx)));
    draw_single_frame(&mut cx);

    // Explicit open arms the slide; returning from Teams shows the target
    // width immediately instead of restarting from zero width.
    workspace.update(&mut cx, |view, cx| {
        view.toggle_side_panel(view.side_panel.view, cx);
        assert!(view.side_panel.open);
        assert!(view.side_panel_anim_armed);
    });
    for _ in 0..2 {
        cx.update(|window, cx| workspace.update(cx, |view, cx| view.open_chat_tab(window, cx)));
        draw_single_frame(&mut cx);
        assert!(cx.debug_bounds("workspace-details-slot").is_none());
        cx.update(|window, cx| {
            workspace.update(cx, |view, cx| view.activate_tab(terminal, window, cx))
        });
        draw_single_frame(&mut cx);
        assert_eq!(
            cx.debug_bounds("workspace-details-slot").unwrap().size.width,
            open_width,
            "open panel must return at its target width on frame one"
        );
    }

    // Settings round trips: a closed panel stays full width, an open panel is
    // restored at its target width on the first frame back.
    workspace.update(&mut cx, |view, cx| {
        view.toggle_side_panel(view.side_panel.view, cx);
        assert!(!view.side_panel.open && view.side_panel_anim_armed);
    });
    cx.update(|window, cx| workspace.update(cx, |view, cx| view.open_settings(window, cx)));
    draw_single_frame(&mut cx);
    assert!(workspace.read_with(&cx, |view, _| view.settings_open));
    assert!(cx.debug_bounds("workspace-details-slot").is_none());
    cx.update(|window, cx| workspace.update(cx, |view, cx| view.leave_settings(window, cx)));
    draw_single_frame(&mut cx);
    assert!(cx.debug_bounds("workspace-details-slot").is_none());
    assert!(!workspace.read_with(&cx, |view, _| view.side_panel_anim_armed));

    workspace.update(&mut cx, |view, cx| {
        view.toggle_side_panel(view.side_panel.view, cx);
        assert!(view.side_panel.open);
    });
    cx.update(|window, cx| workspace.update(cx, |view, cx| view.open_settings(window, cx)));
    draw_single_frame(&mut cx);
    assert!(cx.debug_bounds("workspace-details-slot").is_none());
    cx.update(|window, cx| workspace.update(cx, |view, cx| view.leave_settings(window, cx)));
    draw_single_frame(&mut cx);
    assert_eq!(
        cx.debug_bounds("workspace-details-slot").unwrap().size.width,
        open_width,
        "settings return restores the open panel in place"
    );

    // Manual toggles still animate from the explicit edge.
    workspace.update(&mut cx, |view, cx| {
        view.toggle_side_panel(view.side_panel.view, cx);
        assert!(!view.side_panel.open && view.side_panel_anim_armed);
    });
    draw_single_frame(&mut cx);
    let closing = cx.debug_bounds("workspace-details-slot").unwrap().size.width;
    assert!(
        closing > px(0.0) && closing < open_width,
        "explicit close must still animate: {closing:?}"
    );
    workspace.update(&mut cx, |view, cx| view.toggle_side_panel(view.side_panel.view, cx));
    draw_single_frame(&mut cx);
    let opening = cx.debug_bounds("workspace-details-slot").unwrap().size.width;
    assert!(
        opening < open_width,
        "explicit open must still animate from zero: {opening:?}"
    );
}

fn draw_single_frame(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
}

#[gpui::test]
fn teams_toolbar_approval_jumps_to_the_owning_team(cx: &mut TestAppContext) {
    use super::super::teams_panel::{TeamsFetchResult, TeamsSnapshot};
    use crate::teams::{Approval, ProjectSummary};
    let (workspace, mut cx) = open(Default::default(), cx);
    cx.simulate_resize(gpui::size(px(1200.), px(900.)));
    cx.update(|window, cx| workspace.update(cx, |view, cx| {
        let panel = view.ensure_teams_panel(window, cx);
        panel.update(cx, |panel, cx| {
            panel.fetch = Arc::new(|query| {
                let projects = ["alpha", "beta"].map(|id| ProjectSummary {
                    id: id.into(), name: id.into(), ..Default::default()
                });
                let project = projects.iter().find(|p| Some(&p.id) == query.project_id.as_ref()).cloned();
                let approval = Approval {
                    id: "review".into(), project_id: "beta".into(), status: "pending".into(),
                    ..Default::default()
                };
                let approvals = project.as_ref().filter(|p| p.id == "beta")
                    .map(|_| vec![approval.clone()]).unwrap_or_default();
                TeamsFetchResult { online: true, snapshot: Ok(TeamsSnapshot {
                    all_projects: projects.to_vec(), project, approvals,
                    workspace_approvals: vec![approval], ..Default::default()
                }), ..Default::default() }
            });
            panel.refresh(cx);
        });
    }));
    draw_frame(&mut cx);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let badge = cx.debug_bounds("workspace-teams-approvals").unwrap();
    cx.simulate_click(badge.center(), Modifiers::default());
    cx.run_until_parked();
    draw_frame(&mut cx);
    workspace.read_with(&cx, |view, cx| {
        assert!(view.chat_in_main());
        let panel = view.teams_panel().unwrap().read(cx);
        assert_eq!(panel.data.project.as_ref().map(|p| p.id.as_str()), Some("beta"));
        assert!(panel.approvals_expanded);
    });
}

#[gpui::test]
fn terminal_teams_action_resolves_once_and_chat_ignores_later_pane_focus(cx: &mut TestAppContext) {
    use super::super::teams_panel::{TeamsFetchResult, TeamsSnapshot};
    use crate::teams::ProjectSummary;
    use std::sync::Mutex;
    let directory = tempfile::tempdir().unwrap();
    let (workspace, mut cx, panes) = super::super::pane_header::native_tests::open_split_fixture(
        cx, pebrel_settings::TabsPositionName::Top, directory.path(),
    );
    let requests = Arc::new(Mutex::new(Vec::new()));
    let captured = requests.clone();
    cx.update(|window, cx| workspace.update(cx, |view, cx| {
        let origin = view.tabs[0].focused_view().unwrap().entity_id();
        let panel = view.ensure_teams_panel(window, cx);
        panel.update(cx, |panel, _| panel.fetch = Arc::new(move |query| {
            let alpha = ProjectSummary { id: "alpha".into(), name: "alpha".into(), ..Default::default() };
            let target = query.resolve || query.project_id.as_deref() == Some("alpha");
            captured.lock().unwrap().push(query);
            TeamsFetchResult { online: true, snapshot: Ok(TeamsSnapshot {
                all_projects: vec![alpha.clone()], project: target.then_some(alpha), ..Default::default()
            }), ..Default::default() }
        }));
        view.open_terminal_team(origin, window, cx);
    }));
    draw_frame(&mut cx);
    cx.update(|window, cx| workspace.update(cx, |view, cx| {
        assert!(view.chat_in_main());
        view.focus_team_member(panes[0] as i64, None, window, cx);
        assert!(!view.chat_in_main());
        view.open_chat_tab(window, cx);
        view.teams_panel().unwrap().update(cx, |panel, cx| panel.refresh(cx));
    }));
    cx.run_until_parked();
    workspace.read_with(&cx, |view, cx| {
        let panel = view.teams_panel().unwrap().read(cx);
        assert_eq!(panel.data.project.as_ref().map(|p| p.id.as_str()), Some("alpha"));
    });
    let requests = requests.lock().unwrap();
    let resolved: Vec<_> = requests.iter().filter(|query| query.resolve).collect();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].pane_id, Some(panes[1] as i64));
    assert!(requests.iter().any(|query| {
        query.project_id.as_deref() == Some("alpha") && query.pane_id.is_none() && !query.resolve
    }));
}

#[gpui::test]
fn hub_tab_opens_in_the_background_with_the_foreground_command(cx: &mut TestAppContext) {
    use crate::session::LaunchSession;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("hub.md");
    std::fs::write(&path, "# Heading").unwrap();
    let (workspace, mut cx) = open(path, cx);
    let initial_tab = LaunchSession::Command {
        name: "work".to_owned(),
        program: "pebrel-test-missing-node".to_owned(),
        args: Vec::new(),
    };
    cx.update(|window, cx| {
        workspace.update(cx, |view, cx| {
            view.open_board_terminal_tab(initial_tab, "work".to_owned(), window, cx)
        });
        let _ = window.draw(cx);
    });

    let before = workspace.read_with(&cx, |view, _| (view.tabs.len(), view.active));
    assert_eq!(before.0, 1, "one foreground tab must exist before inserting a background tab");
    // A missing program exercises the tab identity without launching a real hub.
    let launch = LaunchSession::Command {
        name: "orch".to_owned(),
        program: "pebrel-test-missing-node".to_owned(),
        args: ["--disable-warning=ExperimentalWarning", "orch.mjs", "hub", "start", "--foreground"]
            .map(str::to_owned)
            .to_vec(),
    };
    cx.update(|window, cx| {
        workspace.update(cx, |view, cx| view.insert_hub_tab(launch, window, cx));
    });

    workspace.read_with(&cx, |view, _| {
        assert_eq!(view.tabs.len(), before.0 + 1, "exactly one background tab is added");
        assert_eq!(view.active, before.1, "the hub tab must not steal focus");
        let ix = (0..view.tabs.len())
            .find(|ix| view.meta(*ix).custom_name.as_deref() == Some("orch-hub"))
            .expect("a tab named orch-hub");
        assert_ne!(ix, view.active, "the hub tab opens in the background");
        let Some(LaunchSession::Command { program, args, .. }) = view.meta(ix).launch else {
            panic!("the hub tab must freeze a command launch");
        };
        assert!(
            !program.to_ascii_lowercase().contains("cmd"),
            "no console launcher wraps the hub: {program}"
        );
        assert!(args.windows(2).any(|pair| pair == ["hub", "start"]), "{args:?}");
        assert!(args.contains(&"--foreground".to_owned()), "{args:?}");
        assert!(args.iter().any(|arg| arg.ends_with("orch.mjs")), "{args:?}");
    });
}

#[gpui::test]
fn board_tab_opens_in_the_foreground_with_the_board_command(cx: &mut TestAppContext) {
    use crate::session::LaunchSession;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("board.md");
    std::fs::write(&path, "# Heading").unwrap();
    let (workspace, mut cx) = open(path, cx);
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });

    let before = workspace.read_with(&cx, |view, _| view.tabs.len());
    // A missing program exercises the tab identity without launching a board.
    let launch = LaunchSession::Command {
        name: "board".to_owned(),
        program: "pebrel-test-missing-node".to_owned(),
        args: [
            "--disable-warning=ExperimentalWarning",
            "board.mjs",
            "--bus",
            "/work/orch/.agent-bus",
        ]
        .map(str::to_owned)
        .to_vec(),
    };
    cx.update(|window, cx| {
        workspace.update(cx, |view, cx| {
            view.open_board_terminal_tab(launch, "board/proj".to_owned(), window, cx)
        });
    });

    workspace.read_with(&cx, |view, _| {
        assert_eq!(view.tabs.len(), before + 1, "exactly one board tab is added");
        let ix = (0..view.tabs.len())
            .find(|ix| view.meta(*ix).custom_name.as_deref() == Some("board/proj"))
            .expect("a tab named board/proj");
        assert_eq!(ix, view.active, "the board tab opens in the foreground");
        let Some(LaunchSession::Command { program, args, .. }) = view.meta(ix).launch else {
            panic!("the board tab must freeze a command launch");
        };
        assert!(!program.to_ascii_lowercase().contains("cmd"), "{program}");
        assert!(args.iter().any(|arg| arg.ends_with("board.mjs")), "{args:?}");
        assert!(args.windows(2).any(|pair| pair == ["--bus", "/work/orch/.agent-bus"]), "{args:?}");
    });
}

#[gpui::test]
fn files_and_git_share_one_slot_and_one_width(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("tabs.md");
    std::fs::write(
        &path,
        "# Heading

Body",
    )
    .unwrap();
    let (workspace, mut cx) = open(path, cx);
    cx.update(|window, cx| {
        workspace.update(cx, |view, cx| {
            view.details_panel.width = 380.0;
            view.select_side_panel_view(PanelView::Files, cx);
        });
        let _ = window.draw(cx);
    });
    let slot = cx.debug_bounds("workspace-details-slot").unwrap();
    let width = slot.size.width;
    cx.update(|window, cx| {
        workspace.update(cx, |view, cx| view.select_side_panel_view(PanelView::Git, cx));
        let _ = window.draw(cx);
    });
    assert_eq!(cx.debug_bounds("workspace-details-slot").unwrap().size.width, width);
}

fn open_fixture_team(
    workspace: &Entity<NebulaWorkspace>,
    cx: &mut VisualTestContext,
) -> Entity<super::super::teams_panel::TeamsPanel> {
    use super::super::teams_panel::{TeamsFetchResult, TeamsSnapshot};
    cx.simulate_resize(gpui::size(px(1200.), px(900.)));
    cx.update(|window, cx| {
        workspace.update(cx, |view, cx| {
            let panel = view.ensure_teams_panel(window, cx);
            panel.update(cx, |panel, _| {
                panel.fetch = std::sync::Arc::new(|_| TeamsFetchResult {
                    endpoint: None,
                    online: true,
                    snapshot: Ok(TeamsSnapshot {
                        project: Some(crate::teams::ProjectSummary {
                            id: "fixture".into(),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    matches: vec![],
                });
            });
            view.open_chat_tab(window, cx);
            panel.update(cx, |panel, cx| panel.refresh(cx));
            panel
        })
    })
}

#[gpui::test]
fn teams_panel_dialogs_render_pane_choices_inside_workspace(cx: &mut TestAppContext) {
    use gpui_component::WindowExt;
    let directory = tempfile::tempdir().unwrap();
    let (workspace, mut cx, _) = super::super::pane_header::native_tests::open_split_fixture(
        cx,
        pebrel_settings::TabsPositionName::Top,
        directory.path(),
    );
    let panel = open_fixture_team(&workspace, &mut cx);
    panel.update(&mut cx, |panel, _| {
        // Exercise the real workspace read. A live PTY would wake GPUI's
        // deterministic test scheduler from its reader thread.
        let choices = panel.pane_choices.take().unwrap();
        panel.pane_choices = Some(Box::new(move |cx| {
            let mut panes = choices(cx);
            panes.push(("1".into(), "fixture".into()));
            panes
        }));
    });
    let click = |cx: &mut VisualTestContext, id: &'static str| {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let bounds = cx.debug_bounds(id).expect(id);
        cx.simulate_click(bounds.center(), Modifiers::default());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    };
    click(&mut cx, "teams-ephemeral");
    click(&mut cx, "teams-ephemeral-pane-1");
    cx.update(|window, cx| window.close_dialog(cx));
    panel.update(&mut cx, |_, cx| cx.notify());
    click(&mut cx, "teams-chat-details");
    for action in ["teams-add-member", "teams-adopt-pane"] {
        click(&mut cx, action);
        assert!(cx.debug_bounds("teams-member-dialog").is_some(), "{action}");
        click(&mut cx, "teams-member-pane-picker");
        click(&mut cx, "teams-member-pane-picker-option-1");
        cx.update(|window, cx| window.close_dialog(cx));
    }
}

#[gpui::test]
fn teams_chat_tab_keeps_its_draft_after_switching_tabs(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let (workspace, mut cx, _) = super::super::pane_header::native_tests::open_split_fixture(
        cx, pebrel_settings::TabsPositionName::Top, directory.path(),
    );
    let terminal = workspace.read_with(&cx, |view, _| view.active);
    let panel = open_fixture_team(&workspace, &mut cx);
    draw_frame(&mut cx);
    draw_frame(&mut cx);
    let input = cx.debug_bounds("teams-chat-input").unwrap();
    cx.simulate_click(input.center(), Modifiers::default());
    cx.simulate_input("draft");
    cx.update(|window, cx| workspace.update(cx, |view, cx| view.activate_tab(terminal, window, cx)));
    draw_frame(&mut cx);
    assert!(!workspace.read_with(&cx, |view, _| view.chat_in_main()));
    cx.update(|window, cx| workspace.update(cx, |view, cx| view.open_chat_tab(window, cx)));
    draw_frame(&mut cx);
    workspace.read_with(&cx, |view, cx| {
        assert!(view.chat_in_main());
        assert_eq!(view.teams_panel().unwrap().entity_id(), panel.entity_id());
        assert_eq!(panel.read(cx).chat_input.as_ref().unwrap().read(cx).value().as_ref(), "draft");
    });
    cx.update(|window, cx| workspace.update(cx, |view, cx| {
        view.close_tab(view.active, window, cx);
        assert!(!view.chat_in_main());
        view.open_chat_tab(window, cx);
    }));
    draw_frame(&mut cx);
    workspace.read_with(&cx, |view, cx| {
        assert!(view.chat_in_main());
        assert_eq!(view.teams_panel().unwrap().entity_id(), panel.entity_id());
        assert_eq!(panel.read(cx).chat_input.as_ref().unwrap().read(cx).value().as_ref(), "draft");
    });
}

fn draw_frame(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    cx.run_until_parked();
}

#[gpui::test]
fn cached_chat_tab_keeps_focus_draft_and_updates_on_notify_theme_and_resize(
    cx: &mut TestAppContext,
) {
    use gpui_component::{Theme, ThemeMode};
    use std::sync::{Arc, Mutex};

    let (workspace, mut cx) = open(Default::default(), cx);
    let panel = open_fixture_team(&workspace, &mut cx);
    panel.update(&mut cx, |panel, _| {
        panel.fetch = Arc::new(move |_| super::super::teams_panel::TeamsFetchResult {
            endpoint: None,
            online: true,
            snapshot: Ok(super::super::teams_panel::TeamsSnapshot {
                project: Some(crate::teams::ProjectSummary {
                    id: "fixture".into(),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            matches: vec![],
        });
    });
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sink = sent.clone();
    panel.update(&mut cx, |panel, _| {
        panel.send_thread_message_fn = Arc::new(move |_, _, body, _, _, _| {
            sink.lock().unwrap().push(body.to_owned());
            Ok(None)
        });
    });
    draw_frame(&mut cx);
    cx.update(|window, cx| workspace.update(cx, |view, cx| view.open_chat_tab(window, cx)));
    draw_frame(&mut cx);
    draw_frame(&mut cx);
    let input = cx.debug_bounds("teams-chat-input").expect("wide chat composer");

    // Let focus/scrollbar/IME effects settle before measuring cache reuse; the
    // transcript must then stay untouched across subsequent paints.
    let mut feed_baseline = None;
    for _ in 0..6 {
        let before = panel.read_with(&cx, |panel, cx| panel.feed_render_count(cx));
        draw_frame(&mut cx);
        let after = panel.read_with(&cx, |panel, cx| panel.feed_render_count(cx));
        if after == before {
            feed_baseline = Some(after);
            break;
        }
    }
    let feed_baseline = feed_baseline.expect("transcript rendering must settle");
    let baseline = panel.read_with(&cx, |panel, _| panel.test_render_count);
    draw_frame(&mut cx);
    assert_eq!(
        panel.read_with(&cx, |panel, cx| panel.feed_render_count(cx)),
        feed_baseline,
        "plain draw without notify must reuse the cached transcript"
    );

    workspace.update(&mut cx, |_, cx| cx.notify());
    draw_frame(&mut cx);
    assert_eq!(
        panel.read_with(&cx, |panel, cx| panel.feed_render_count(cx)),
        feed_baseline,
        "workspace-only notify must reuse the cached transcript"
    );

    panel.update(&mut cx, |_, cx| cx.notify());
    draw_frame(&mut cx);
    let after_panel_notify = panel.read_with(&cx, |panel, _| panel.test_render_count);
    assert!(after_panel_notify > baseline, "panel notify must repaint the chat panel");
    assert_eq!(
        panel.read_with(&cx, |panel, cx| panel.feed_render_count(cx)),
        feed_baseline,
        "composer repaints must not rebuild the transcript"
    );

    cx.simulate_click(input.center(), Modifiers::default());
    cx.simulate_input("你好，世界");
    cx.simulate_input(" hello");
    draw_frame(&mut cx);
    assert_eq!(
        panel.read_with(&cx, |panel, cx| panel
            .chat_input
            .as_ref()
            .unwrap()
            .read(cx)
            .value()
            .to_string()),
        "你好，世界 hello"
    );
    assert!(cx.update(|window, cx| {
        panel.read(cx).chat_input.as_ref().unwrap().read(cx).focus_handle(cx).is_focused(window)
    }));

    let before_reuse = panel.read_with(&cx, |panel, cx| panel.feed_render_count(cx));
    workspace.update(&mut cx, |_, cx| cx.notify());
    draw_frame(&mut cx);
    assert_eq!(
        panel.read_with(&cx, |panel, cx| panel.feed_render_count(cx)),
        before_reuse,
        "workspace repaint must reuse the cached transcript"
    );
    assert_eq!(
        panel.read_with(&cx, |panel, cx| panel
            .chat_input
            .as_ref()
            .unwrap()
            .read(cx)
            .value()
            .to_string()),
        "你好，世界 hello"
    );
    assert!(cx.update(|window, cx| {
        panel.read(cx).chat_input.as_ref().unwrap().read(cx).focus_handle(cx).is_focused(window)
    }));

    let before_theme = panel.read_with(&cx, |panel, _| panel.test_render_count);
    let before_theme_feed = panel.read_with(&cx, |panel, cx| panel.feed_render_count(cx));
    cx.update(|window, cx| Theme::change(ThemeMode::Light, Some(window), cx));
    draw_frame(&mut cx);
    let after_theme = panel.read_with(&cx, |panel, _| panel.test_render_count);
    assert!(after_theme > before_theme, "theme refresh must invalidate the cached chat panel");
    assert!(
        panel.read_with(&cx, |panel, cx| panel.feed_render_count(cx)) > before_theme_feed,
        "theme refresh must rebuild the cached transcript"
    );
    assert_eq!(
        panel.read_with(&cx, |panel, cx| panel
            .chat_input
            .as_ref()
            .unwrap()
            .read(cx)
            .value()
            .to_string()),
        "你好，世界 hello"
    );

    let old_bounds = cx.debug_bounds("teams-chat-input").expect("composer before resize");
    let before_resize_feed = panel.read_with(&cx, |panel, cx| panel.feed_render_count(cx));
    cx.simulate_resize(gpui::size(px(980.), px(900.)));
    draw_frame(&mut cx);
    let after_resize = panel.read_with(&cx, |panel, _| panel.test_render_count);
    assert!(after_resize > after_theme, "resize must relayout the cached chat panel");
    assert!(
        panel.read_with(&cx, |panel, cx| panel.feed_render_count(cx)) > before_resize_feed,
        "resize must relayout the cached transcript"
    );
    let new_bounds = cx.debug_bounds("teams-chat-input").expect("composer after resize");
    assert!(new_bounds.size.width < old_bounds.size.width);
    assert!(cx.update(|window, cx| {
        panel.read(cx).chat_input.as_ref().unwrap().read(cx).focus_handle(cx).is_focused(window)
    }));

    cx.simulate_keystrokes("enter");
    draw_frame(&mut cx);
    assert_eq!(*sent.lock().unwrap(), ["你好，世界 hello"]);
    assert_eq!(
        panel.read_with(&cx, |panel, cx| panel
            .chat_input
            .as_ref()
            .unwrap()
            .read(cx)
            .value()
            .to_string()),
        ""
    );
}

#[gpui::test]
fn cached_chat_tab_preserves_scroll_across_workspace_frames_and_new_messages(
    cx: &mut TestAppContext,
) {
    use crate::gpui_shell::workspace::teams_panel::{TeamsFetchResult, TeamsSnapshot};
    use crate::teams::{Member, Message as TeamMessage, ProjectSummary, ThreadInfo};
    use std::sync::{Arc, Mutex};

    let (workspace, mut cx) = open(Default::default(), cx);
    let panel = open_fixture_team(&workspace, &mut cx);
    let message = |index: usize| TeamMessage {
        id: format!("history-{index}"),
        from_id: "pm".into(),
        thread_id: "general".into(),
        body: format!("第 {index} 条消息 {}", "连续的长段落，英文 mixed text。".repeat(8)),
        ..Default::default()
    };
    let mut data = TeamsSnapshot {
        project: Some(ProjectSummary {
            id: "fixture".into(),
            name: "fixture".into(),
            ..Default::default()
        }),
        members: vec![Member {
            id: "pm".into(),
            role: "产研主管".into(),
            state: "running".into(),
            is_coordinator: true,
            ..Member::default()
        }],
        threads: vec![ThreadInfo {
            id: "general".into(),
            title: "general".into(),
            kind: "team".into(),
            ..ThreadInfo::default()
        }],
        recent_messages: (20..40).map(message).collect(),
        active_thread_id: Some("general".into()),
        ..Default::default()
    };
    let state = Arc::new(Mutex::new(data.clone()));
    let source = state.clone();
    panel.update(&mut cx, |panel, _| {
        panel.fetch = Arc::new(move |_| TeamsFetchResult {
            endpoint: None,
            online: true,
            snapshot: Ok(source.lock().unwrap().clone()),
            matches: Vec::new(),
        });
    });
    cx.update(|window, cx| workspace.update(cx, |view, cx| view.open_chat_tab(window, cx)));
    panel.update(&mut cx, |panel, cx| panel.refresh(cx));
    draw_frame(&mut cx);
    // A cached panel does not re-register debug bounds or re-layout its
    // transcript, so force one explicit repaint before measuring the viewport.
    panel.update(&mut cx, |_, cx| cx.notify());
    draw_frame(&mut cx);
    panel.update(&mut cx, |_, cx| cx.notify());
    draw_frame(&mut cx);
    let scroll = panel.read_with(&cx, |panel, _| panel.chat_scroll.clone());
    let initial = scroll.max_offset().y;
    assert!(initial > px(120.));
    assert_eq!(scroll.offset().y, -initial);

    let history = point(px(0.), -scroll.max_offset().y + px(120.));
    scroll.set_offset(history);
    let count = panel.read_with(&cx, |panel, cx| panel.feed_render_count(cx));
    workspace.update(&mut cx, |_, cx| cx.notify());
    draw_frame(&mut cx);
    assert_eq!(
        panel.read_with(&cx, |panel, cx| panel.feed_render_count(cx)),
        count,
        "workspace repaint must reuse the cached transcript"
    );
    assert_eq!(scroll.offset(), history, "workspace repaint keeps chat scroll");

    data.thread_messages = (0..40).map(message).collect();
    state.lock().unwrap().thread_messages = data.thread_messages.clone();
    panel.update(&mut cx, |panel, cx| panel.refresh(cx));
    draw_frame(&mut cx);
    assert_eq!(
        scroll.offset(),
        history,
        "equivalent history growth while scrolled up keeps offset"
    );

    data.thread_messages.push(message(40));
    state.lock().unwrap().thread_messages = data.thread_messages.clone();
    panel.update(&mut cx, |panel, cx| panel.refresh(cx));
    draw_frame(&mut cx);
    assert_eq!(scroll.offset(), history, "new message while scrolled up must not yank to bottom");
    assert!(cx.debug_bounds("teams-message-history-40").is_some());

    scroll.set_offset(point(px(0.), -scroll.max_offset().y));
    data.thread_messages.push(message(41));
    state.lock().unwrap().thread_messages = data.thread_messages.clone();
    panel.update(&mut cx, |panel, cx| panel.refresh(cx));
    draw_frame(&mut cx);
    assert_eq!(scroll.offset().y, -scroll.max_offset().y, "following the tail stays at bottom");
    assert!(cx.debug_bounds("teams-message-history-41").is_some());
}
