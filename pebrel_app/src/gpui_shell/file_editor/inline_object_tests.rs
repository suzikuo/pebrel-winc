//! Hit actual inline object bounds and verify that only their source is edited.

use super::*;
use gpui::{EntityInputHandler, Modifiers, TestAppContext, VisualTestContext};

fn part_for(
    file: &Entity<TextFileView>,
    needle: &str,
    occurrence: usize,
    cx: &VisualTestContext,
) -> usize {
    file.read_with(cx, |view, cx| {
        let source = view.draft(cx);
        let structure = view.outline.structures[0].as_ref().unwrap();
        structure
            .parts
            .iter()
            .enumerate()
            .filter(|(_, part)| &source[part.range.clone()] == needle)
            .nth(occurrence)
            .unwrap_or_else(|| panic!("missing inline {needle}: {structure:?}"))
            .0
    })
}

fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        let _ = window.draw(cx);
        window.simulate_next_frame(cx);
    });
    cx.run_until_parked();
}

fn click_part(part: usize, cx: &mut VisualTestContext) {
    draw(cx);
    let bounds = cx.debug_bounds(format!("markdown-inline-part-0-{part}").leak()).unwrap();
    assert!(bounds.size.width > px(0.0) && bounds.size.height > px(0.0), "{bounds:?}");
    cx.simulate_mouse_move(bounds.center(), None, Modifiers::default());
    draw(cx);
    cx.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    draw(cx);
}

#[gpui::test]
fn image_source_is_local_and_editing_restores_the_source(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    image::RgbaImage::from_pixel(24, 18, image::Rgba([80, 120, 180, 255]))
        .save(dir.path().join("image.png"))
        .unwrap();
    let path = dir.path().join("image.md");
    let source = "Before ![alt](image.png) **After**";
    std::fs::write(&path, source).unwrap();
    let (file, mut cx) = tests::open_live(path, cx);
    let image_part = part_for(&file, "![alt](image.png)", 0, &cx);
    click_part(image_part, &mut cx);
    file.read_with(&cx, |view, cx| {
        let edit = view.live_edit.as_ref().unwrap();
        assert_eq!(edit.input.read(cx).value(), "![alt](image.png)");
        assert_eq!(edit.range, 7..24);
        assert!(!view.dirty);
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    draw(&mut cx);
    assert!(file.read_with(&cx, |view, _| view.live_edit.is_none()));
    assert_eq!(file.read_with(&cx, |view, cx| view.draft(cx)), source);
}

fn settle_object(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(150));
    cx.run_until_parked();
    draw(cx);
    draw(cx);
}

fn object_click(selector: &'static str, cx: &mut VisualTestContext) {
    draw(cx);
    let bounds = cx.debug_bounds(selector).expect(selector);
    cx.simulate_mouse_move(bounds.center(), None, Modifiers::default());
    draw(cx);
    let position = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} disappeared after moving into {bounds:?}"))
        .center();
    cx.simulate_click(position, Modifiers::default());
    cx.run_until_parked();
}

fn object_type(input: &Entity<InputState>, text: &str, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.set_selected_range(0..input.text().len(), cx);
            // set_value 是静默赋值；用户输入必须走会发送 Change 的原生路径。
            input.replace_text_in_range(None, text, window, cx);
        })
    });
    cx.run_until_parked();
}

#[gpui::test]
fn image_fields_keep_reference_neighbors_and_ignore_a_picker_after_cancel(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    for name in ["image.png", "chosen image.png"] {
        image::RgbaImage::from_pixel(24, 18, image::Rgba([80, 120, 180, 255]))
            .save(dir.path().join(name))
            .unwrap();
    }
    let path = dir.path().join("images.md");
    let source = "Before ![alt][plot] between ![other][plot] after\n\n[plot]: image.png \"Title\"";
    std::fs::write(&path, source).unwrap();
    let (file, mut cx) = tests::open(path, cx);
    cx.simulate_resize(gpui::size(px(1100.0), px(1000.0)));
    let part = part_for(&file, "![alt][plot]", 0, &cx);
    click_part(part, &mut cx);
    settle_object(&mut cx);
    let alt = file.read_with(&cx, |view, cx| {
        let edit = view.object_edit.as_ref().unwrap();
        assert_eq!(edit.input.read(cx).value(), "image.png");
        edit.alt.clone().unwrap()
    });
    object_type(&alt, "*中文* _图_ `code` ~~bar~~ [图] & description", &mut cx);
    settle_object(&mut cx);
    object_click("markdown-object-choose-image", &mut cx);
    assert!(cx.did_prompt_for_paths());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let picked = dir.path().join("chosen image.png");
    cx.simulate_path_prompt_response(move |_| Some(vec![picked]));
    cx.run_until_parked();
    assert!(file.read_with(&cx, |view, cx| view.object_edit.is_none()
        && view.draft(cx).as_ref() == source));
    click_part(part, &mut cx);
    let alt =
        file.read_with(&cx, |view, _| view.object_edit.as_ref().unwrap().alt.clone().unwrap());
    object_type(&alt, "*中文* _图_ `code` ~~bar~~ [图] & description", &mut cx);
    let address = file.read_with(&cx, |view, _| view.object_edit.as_ref().unwrap().input.clone());
    object_type(&address, "missing.png", &mut cx);
    settle_object(&mut cx);
    object_click("markdown-object-apply", &mut cx);
    assert_eq!(file.read_with(&cx, |view, cx| view.draft(cx)), source);
    assert!(cx.debug_bounds("markdown-object-error").is_some());
    object_type(&address, "image.png", &mut cx);
    settle_object(&mut cx);
    object_click("markdown-object-choose-image", &mut cx);
    let chosen = dir.path().join("chosen image.png");
    let expected_address = chosen.to_string_lossy().replace('\\', "/");
    cx.simulate_path_prompt_response(move |_| Some(vec![chosen]));
    settle_object(&mut cx);
    object_click("markdown-object-apply", &mut cx);
    let result = file.read_with(&cx, |view, cx| view.draft(cx).to_string());
    assert!(result.contains("![other][plot] after"));
    assert!(result.ends_with("[plot]: image.png \"Title\""));
    let markdown::mdast::Node::Root(root) =
        markdown::to_mdast(&result, &markdown::ParseOptions::gfm()).unwrap()
    else {
        panic!()
    };
    let markdown::mdast::Node::Paragraph(paragraph) = &root.children[0] else { panic!() };
    let image = paragraph
        .children
        .iter()
        .find_map(
            |node| if let markdown::mdast::Node::Image(image) = node { Some(image) } else { None },
        )
        .unwrap();
    assert_eq!(image.url, expected_address);
    assert_eq!(image.alt, "*中文* _图_ `code` ~~bar~~ [图] & description");
    assert_eq!(image.title.as_deref(), Some("Title"));
}
