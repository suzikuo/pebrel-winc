use pebrel_terminal::index::Point;
use pebrel_terminal::term::cell::{Flags, Hyperlink};
use pebrel_terminal::vte::ansi::{Color, CursorShape};

use crate::config::color::{InvertedCellColors, NEBULA_DEFAULT_CURSOR};
use crate::display::color::Rgb;
use crate::display::terminal_color::is_fixed_color;
use crate::display::ui::tokens::terminal_feedback;

/// Minimum contrast between a fixed cursor color and the cell's background.
pub const MIN_CURSOR_CONTRAST: f64 = 1.5;

fn cursor_follows_theme(color: InvertedCellColors) -> bool {
    color == NEBULA_DEFAULT_CURSOR
}

pub(crate) fn themed_cursor_style(
    shape: CursorShape,
    theme_is_light: bool,
    theme_anchor: Rgb,
    cell_foreground: Rgb,
) -> (Rgb, Rgb, f32) {
    let opacity = if shape == CursorShape::Block {
        if theme_is_light {
            terminal_feedback::BLOCK_CURSOR_ALPHA_LIGHT
        } else {
            terminal_feedback::BLOCK_CURSOR_ALPHA_DARK
        }
    } else if theme_is_light {
        terminal_feedback::STROKE_CURSOR_ALPHA_LIGHT
    } else {
        terminal_feedback::STROKE_CURSOR_ALPHA_DARK
    };
    // 保留原来的浅色半透明光标；默认主题光标的 OSC 12 已在调用前被忽略。
    (theme_anchor, cell_foreground, opacity)
}

/// Cell ready for rendering.
#[derive(Clone, Debug)]
pub struct RenderableCell {
    pub character: char,
    pub point: Point<usize>,
    pub fg: Rgb,
    pub bg: Rgb,
    pub bg_alpha: f32,
    pub underline: Rgb,
    pub flags: Flags,
    pub extra: Option<Box<RenderableCellExtra>>,
}

/// Extra storage with rarely present fields for [`RenderableCell`], to reduce the cell size we
/// pass around.
#[derive(Clone, Debug)]
pub struct RenderableCellExtra {
    pub zerowidth: Option<Vec<char>>,
    pub hyperlink: Option<Hyperlink>,
}

/// Terminal graphics carry semantic/brand color in their glyph pixels; treating
/// them as prose changes icons into a different image on light themes.
///
/// GPUI 壳的终端元素也走同一张表（`gpui_shell::terminal::element`），保证
/// 网格与元素对同一份输出落在同一侧。
pub(crate) fn is_terminal_graphic(character: char) -> bool {
    matches!(
        character,
        '\u{2500}'..='\u{27bf}'
            | '\u{2800}'..='\u{28ff}'
            | '\u{e000}'..='\u{f8ff}'
            | '\u{1f300}'..='\u{1faff}'
            | '\u{1fb00}'..='\u{1fbff}'
    )
}

pub(crate) fn is_application_cursor_glyph(
    character: char,
    flags: Flags,
    fixed_background: bool,
) -> bool {
    matches!(character, '\u{2580}'..='\u{259f}')
        || (character == ' ' && (flags.contains(Flags::INVERSE) || fixed_background))
}

pub(crate) fn is_application_cursor_cell(
    terminal_cursor_shape: CursorShape,
    terminal_cursor_point: Point,
    cell_point: Point,
    character: char,
    flags: Flags,
    fixed_background: bool,
) -> bool {
    terminal_cursor_shape == CursorShape::Hidden
        && terminal_cursor_point == cell_point
        && is_application_cursor_glyph(character, flags, fixed_background)
}

pub(crate) fn cell_background_is_fixed(
    color: Color,
    overrides: &pebrel_terminal::term::color::Colors,
) -> bool {
    is_fixed_color(color, overrides)
}

/// Alpha-compose a theme overlay over the cell's existing background. Keeping
/// this in the render model preserves explicit ANSI cell backgrounds while
/// still allowing the default transparent terminal surface/image to show.
pub(crate) fn composite_overlay(
    overlay: Rgb,
    overlay_alpha: f32,
    base: Rgb,
    base_alpha: f32,
) -> (Rgb, f32) {
    let oa = overlay_alpha.clamp(0.0, 1.0);
    let ba = base_alpha.clamp(0.0, 1.0);
    let out_a = oa + ba * (1.0 - oa);
    if out_a <= f32::EPSILON {
        return (base, 0.0);
    }
    let channel =
        |o: u8, b: u8| ((o as f32 * oa + b as f32 * ba * (1.0 - oa)) / out_a).round() as u8;
    (
        Rgb::new(
            channel(overlay.r, base.r),
            channel(overlay.g, base.g),
            channel(overlay.b, base.b),
        ),
        out_a,
    )
}

pub(crate) fn mix_rgb(color: Rgb, neutral: Rgb, neutral_amount: f32) -> Rgb {
    let t = neutral_amount.clamp(0.0, 1.0);
    let channel = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
    Rgb::new(channel(color.r, neutral.r), channel(color.g, neutral.g), channel(color.b, neutral.b))
}

#[cfg(test)]
mod tests {
    use pebrel_terminal::vte::ansi::CursorShape;

    use super::{
        composite_overlay, cursor_follows_theme, is_application_cursor_cell,
        is_application_cursor_glyph, is_terminal_graphic, mix_rgb, themed_cursor_style,
    };
    use crate::config::color::NEBULA_DEFAULT_CURSOR;
    use crate::display::color::Rgb;
    use crate::display::ui::tokens::terminal_feedback;
    use pebrel_terminal::index::{Column, Line, Point};
    use pebrel_terminal::term::cell::Flags;

    #[test]
    fn translucent_overlay_preserves_transparent_surface() {
        let purple = Rgb::new(130, 80, 223);
        let (color, alpha) = composite_overlay(purple, 0.20, Rgb::new(255, 255, 255), 0.0);
        assert_eq!(color, purple);
        assert!((alpha - 0.20).abs() < f32::EPSILON);
    }

    #[test]
    fn translucent_overlay_composites_over_opaque_ansi_background() {
        let (color, alpha) =
            composite_overlay(Rgb::new(130, 80, 223), 0.20, Rgb::new(255, 255, 255), 1.0);
        assert_eq!(color, Rgb::new(230, 220, 249));
        assert!((alpha - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn theme_anchor_is_softened_toward_neutral_ink() {
        let softened = mix_rgb(Rgb::new(130, 80, 223), Rgb::new(107, 114, 128), 0.28);
        assert_eq!(softened, Rgb::new(124, 90, 196));
    }

    #[test]
    fn terminal_graphics_keep_their_application_colors() {
        assert!(is_terminal_graphic('█'));
        assert!(is_terminal_graphic('─'));
        assert!(is_terminal_graphic('\u{e0b0}'));
        assert!(is_terminal_graphic('🦀'));
        assert!(!is_terminal_graphic('A'));
        assert!(!is_terminal_graphic('数'));
        assert!(!is_terminal_graphic('$'));
    }

    #[test]
    fn light_block_cursor_keeps_the_original_translucent_theme_style() {
        let anchor = Rgb::new(124, 90, 196);
        let foreground = Rgb::new(36, 41, 47);
        let style = themed_cursor_style(CursorShape::Block, true, anchor, foreground);

        assert_eq!(style.0, anchor);
        assert_eq!(style.1, foreground);
        assert_eq!(style.2, terminal_feedback::BLOCK_CURSOR_ALPHA_LIGHT);
        assert!(cursor_follows_theme(NEBULA_DEFAULT_CURSOR));
    }

    #[test]
    fn hidden_terminal_cursor_only_recolors_its_own_fake_block() {
        let cursor = Point::new(Line(4), Column(7));
        assert!(is_application_cursor_cell(
            CursorShape::Hidden,
            cursor,
            cursor,
            '█',
            Flags::empty(),
            false,
        ));
        assert!(is_application_cursor_cell(
            CursorShape::Hidden,
            cursor,
            cursor,
            ' ',
            Flags::INVERSE,
            false,
        ));
        assert!(!is_application_cursor_cell(
            CursorShape::Block,
            cursor,
            cursor,
            '█',
            Flags::empty(),
            false,
        ));
        assert!(!is_application_cursor_cell(
            CursorShape::Hidden,
            cursor,
            Point::new(Line(4), Column(6)),
            '█',
            Flags::empty(),
            false,
        ));
        assert!(is_application_cursor_glyph('█', Flags::empty(), false));
        assert!(is_application_cursor_glyph(' ', Flags::INVERSE, false));
        assert!(!is_application_cursor_glyph(' ', Flags::empty(), false));

        let (light_cursor, _) = composite_overlay(
            Rgb::new(124, 90, 196),
            terminal_feedback::BLOCK_CURSOR_ALPHA_LIGHT,
            Rgb::new(255, 255, 255),
            1.0,
        );
        assert_eq!(light_cursor, Rgb::new(229, 222, 243));
    }
}
