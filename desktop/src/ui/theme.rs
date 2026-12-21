//! Litze's editorial palette, taken from the site: warm paper, charcoal ink and the three
//! strand colours. Contrast-checked pairs only; accents mark meaning, never decoration alone.

use rune::{Color, TextStyle};

#[derive(Clone, Copy)]
pub struct Theme {
    pub paper: Color,
    pub paper_2: Color,
    pub card: Color,
    pub rule: Color,
    pub ink: Color,
    pub ink_2: Color,
    pub muted: Color,
    pub red: Color,
    pub red_ink: Color,
    pub gold: Color,
    pub gold_ink: Color,
    pub gold_bg: Color,
    pub blue: Color,
    pub blue_bg: Color,
    pub pass: Color,
    pub pass_bg: Color,
    pub fail: Color,
    pub fail_bg: Color,
    pub add_bg: Color,
    pub del_bg: Color,
    /// Behind the changed characters inside an added or removed line.
    pub add_mark: Color,
    pub del_mark: Color,
    pub hunk_bg: Color,
}

fn c(hex: &str) -> Color {
    rune::color::hex(hex).unwrap_or(Color::BLACK)
}

pub fn theme() -> Theme {
    Theme {
        paper: c("#fcf9ef"),
        paper_2: c("#f4efe0"),
        card: c("#fffdf6"),
        rule: c("#d9d4c3"),
        ink: c("#181915"),
        ink_2: c("#4a4a40"),
        muted: c("#6b6a5e"),
        red: c("#e74627"),
        red_ink: c("#b8321a"),
        gold: c("#f5b711"),
        gold_ink: c("#7a5800"),
        gold_bg: c("#fbf0cf"),
        blue: c("#164bda"),
        blue_bg: c("#e5ecfb"),
        pass: c("#2f7a3e"),
        pass_bg: c("#e6f1e2"),
        fail: c("#c03218"),
        fail_bg: c("#fbe6df"),
        add_bg: c("#e9f3e4"),
        del_bg: c("#fbe9e3"),
        add_mark: c("#b5dcaa"),
        del_mark: c("#f5bfae"),
        hunk_bg: c("#eef1fa"),
    }
}

pub const DISPLAY: TextStyle = TextStyle::new(20.0, 680.0);
pub const HEADING: TextStyle = TextStyle::new(15.0, 640.0);
pub const EYEBROW: TextStyle = TextStyle::new(11.0, 650.0);
pub const BODY: TextStyle = TextStyle::new(13.0, 420.0);
pub const SMALL: TextStyle = TextStyle::new(12.0, 450.0);
pub const LABEL: TextStyle = TextStyle::new(12.5, 600.0);

pub fn mono(size: f32) -> TextStyle {
    TextStyle::new(size, 450.0).mono()
}
