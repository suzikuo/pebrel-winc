//! GPUI 产品需要的图片布局数据合同与 straight-alpha 颜色类型。
//!
//! 旧 OpenGL `Renderer`、GL shader 与 crossfont 栅格器不属于此 facade。

#[path = "shared_ui/image_layout.rs"]
pub mod image;

pub mod ui {
    /// Straight-alpha color shared by configuration and GPUI adapters.
    #[derive(Debug, Copy, Clone, PartialEq, Eq)]
    pub struct Rgba {
        pub r: u8,
        pub g: u8,
        pub b: u8,
        pub a: u8,
    }

    impl Rgba {
        pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
            Self { r, g, b, a }
        }

        pub fn with_alpha(self, alpha: f32) -> Self {
            Self { a: (alpha.clamp(0.0, 1.0) * 255.0) as u8, ..self }
        }
    }
}
