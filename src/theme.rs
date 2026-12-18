//! Themes, palette and persisted user preferences.

use std::path::PathBuf;

use egui::{Color32, FontFamily, FontId, Stroke, TextStyle};
use serde::{Deserialize, Serialize};

use crate::fonts::Families;
use crate::util::{contrast_text, hex_to_color, is_dark, mix};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemePreset {
    #[default]
    Paper,
    Daylight,
    Sepia,
    Mist,
    Sand,
    Graphite,
    Slate,
    Midnight,
    Solarized,
    Forest,
    Cocoa,
    Amoled,
    Custom,
}

impl ThemePreset {
    pub const ALL: [Self; 13] = [
        Self::Paper,
        Self::Daylight,
        Self::Sepia,
        Self::Mist,
        Self::Sand,
        Self::Graphite,
        Self::Slate,
        Self::Midnight,
        Self::Solarized,
        Self::Forest,
        Self::Cocoa,
        Self::Amoled,
        Self::Custom,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Paper => "Paper",
            Self::Daylight => "Daylight",
            Self::Sepia => "Sepia",
            Self::Mist => "Mist",
            Self::Sand => "Sand",
            Self::Graphite => "Graphite",
            Self::Slate => "Slate",
            Self::Midnight => "Midnight",
            Self::Solarized => "Solarized",
            Self::Forest => "Forest",
            Self::Cocoa => "Cocoa",
            Self::Amoled => "AMOLED",
            Self::Custom => "Custom",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub bg: Color32,
    pub surface: Color32,
    pub surface_alt: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub faint: Color32,
    pub accent: Color32,
    pub accent_text: Color32,
    pub border: Color32,
    pub highlight: Color32,
    pub shadow: Color32,
}

impl Default for Palette {
    fn default() -> Self {
        Self::preset(ThemePreset::Paper)
    }
}

impl Palette {
    pub fn preset(preset: ThemePreset) -> Self {
        let (bg, surface, surface_alt, text, muted, accent, border, highlight) = match preset {
            ThemePreset::Paper => (
                "#F2EEE5", "#FBF8F1", "#E7E0D2", "#2A2621", "#776E62", "#8A5A3B", "#DCD3C2",
                "#EFD9A2",
            ),
            ThemePreset::Daylight => (
                "#F7F7F5", "#FFFFFF", "#ECEDEB", "#1D1F21", "#676C72", "#2563EB", "#E1E3E1",
                "#FBE38A",
            ),
            ThemePreset::Sepia => (
                "#F3E6CD", "#FAF0DB", "#E9DABE", "#433422", "#7B6A52", "#996A2E", "#DECDAE",
                "#F1CF85",
            ),
            ThemePreset::Mist => (
                "#EDF1F4", "#F8FAFC", "#E2E8EE", "#232A31", "#6A7480", "#3D6F9E", "#D3DCE5",
                "#CDE2F2",
            ),
            ThemePreset::Sand => (
                "#EFE6D7", "#F8F1E4", "#E4D8C4", "#3A3228", "#7F7364", "#A06A3C", "#D8CCB7",
                "#EFD8A4",
            ),
            ThemePreset::Graphite => (
                "#232529", "#2B2E33", "#34383E", "#E8E6E1", "#A1A5AB", "#C2A878", "#3D4148",
                "#5A4E2E",
            ),
            ThemePreset::Slate => (
                "#191D22", "#21262D", "#2A3038", "#E7E4DE", "#9BA1A8", "#8FB6D9", "#333A43",
                "#3B4B5D",
            ),
            ThemePreset::Midnight => (
                "#121722", "#19202D", "#202838", "#DCE3EF", "#94A0B5", "#7EA6E0", "#283349",
                "#34496B",
            ),
            ThemePreset::Solarized => (
                "#002B36", "#073642", "#0B4351", "#CFD6CF", "#93A1A1", "#6FB3C8", "#0F4C5C",
                "#2F4F45",
            ),
            ThemePreset::Forest => (
                "#101A14", "#16231B", "#1E2D23", "#DFE7DD", "#95A596", "#8DBE8A", "#26382C",
                "#334A31",
            ),
            ThemePreset::Cocoa => (
                "#1E1916", "#27211D", "#322A25", "#EEE5D9", "#B1A191", "#D9A566", "#3A3029",
                "#4C3B29",
            ),
            ThemePreset::Amoled => (
                "#000000", "#0B0B0C", "#161617", "#EDEDED", "#9A9A9A", "#A3E06B", "#232325",
                "#31411F",
            ),
            ThemePreset::Custom => return Self::default(),
        };
        let bg = color(bg);
        Self {
            bg,
            surface: color(surface),
            surface_alt: color(surface_alt),
            text: color(text),
            muted: color(muted),
            faint: mix(color(text), bg, 0.55),
            accent: color(accent),
            accent_text: contrast_text(color(accent)),
            border: color(border),
            highlight: color(highlight),
            shadow: Color32::from_black_alpha(if is_dark(bg) { 60 } else { 28 }),
        }
    }

    pub fn from_custom(custom: &CustomPalette) -> Self {
        let bg = hex_to_color(&custom.background).unwrap_or(Color32::from_rgb(242, 238, 229));
        let surface = hex_to_color(&custom.surface).unwrap_or(mix(bg, Color32::WHITE, 0.35));
        let accent = hex_to_color(&custom.accent).unwrap_or(Color32::from_rgb(138, 90, 59));
        let text = hex_to_color(&custom.text).unwrap_or(contrast_text(bg));
        Self {
            bg,
            surface,
            surface_alt: hex_to_color(&custom.surface_alt).unwrap_or(mix(bg, text, 0.08)),
            text,
            muted: mix(text, bg, 0.38),
            faint: mix(text, bg, 0.55),
            accent,
            accent_text: contrast_text(accent),
            border: mix(bg, text, 0.16),
            highlight: hex_to_color(&custom.highlight).unwrap_or(mix(bg, accent, 0.35)),
            shadow: Color32::from_black_alpha(if is_dark(bg) { 60 } else { 28 }),
        }
    }

    pub fn panel(&self) -> egui::Frame {
        egui::Frame::new().fill(self.surface)
    }

    pub fn card(&self) -> egui::Frame {
        egui::Frame::new()
            .fill(self.surface)
            .corner_radius(14)
            .inner_margin(18)
            .shadow(egui::epaint::Shadow {
                offset: [0, 3],
                blur: 14,
                spread: 0,
                color: self.shadow,
            })
    }
}

fn color(hex: &str) -> Color32 {
    hex_to_color(hex).unwrap_or(Color32::GRAY)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomPalette {
    pub background: String,
    pub surface: String,
    pub surface_alt: String,
    pub text: String,
    pub accent: String,
    pub highlight: String,
}

impl Default for CustomPalette {
    fn default() -> Self {
        Self {
            background: "#F2EEE5".into(),
            surface: "#FBF8F1".into(),
            surface_alt: "#E7E0D2".into(),
            text: "#2A2621".into(),
            accent: "#8A5A3B".into(),
            highlight: "#EFD9A2".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FontChoice {
    #[default]
    Georgia,
    /// Bundled with the app so it is available on every machine.
    Literata,
    Times,
    Cambria,
    Constantia,
    Palatino,
    BookAntiqua,
    Sans,
    /// A font file picked by the user, stored in `Settings::custom_font`.
    Custom,
}

impl FontChoice {
    pub const ALL: [Self; 9] = [
        Self::Georgia,
        Self::Literata,
        Self::Times,
        Self::Cambria,
        Self::Constantia,
        Self::Palatino,
        Self::BookAntiqua,
        Self::Sans,
        Self::Custom,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Georgia => "Georgia",
            Self::Literata => "Literata",
            Self::Times => "Times New Roman",
            Self::Cambria => "Cambria",
            Self::Constantia => "Constantia",
            Self::Palatino => "Palatino Linotype",
            Self::BookAntiqua => "Book Antiqua",
            Self::Sans => "Segoe UI",
            Self::Custom => "Custom font…",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Georgia => "georgia",
            Self::Literata => "literata",
            Self::Times => "times",
            Self::Cambria => "cambria",
            Self::Constantia => "constantia",
            Self::Palatino => "palatino",
            Self::BookAntiqua => "book-antiqua",
            Self::Sans => "sans",
            Self::Custom => "custom",
        }
    }

    pub fn from_key(key: &str) -> Self {
        match key {
            "literata" => Self::Literata,
            "times" => Self::Times,
            "cambria" => Self::Cambria,
            "constantia" => Self::Constantia,
            "palatino" => Self::Palatino,
            "book-antiqua" => Self::BookAntiqua,
            "sans" => Self::Sans,
            "custom" => Self::Custom,
            _ => Self::Georgia,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SortMode {
    #[default]
    RecentlyRead,
    RecentlyAdded,
    Title,
    Author,
}

impl SortMode {
    pub const ALL: [Self; 4] = [
        Self::RecentlyRead,
        Self::RecentlyAdded,
        Self::Title,
        Self::Author,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::RecentlyRead => "Recently read",
            Self::RecentlyAdded => "Recently added",
            Self::Title => "Title",
            Self::Author => "Author",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReadingMode {
    /// Text is split into fixed pages; no scrolling.
    #[default]
    Paged,
    /// One chapter at a time in a smooth vertical scroll.
    Scroll,
}

impl ReadingMode {
    pub const ALL: [Self; 2] = [Self::Paged, Self::Scroll];

    pub fn label(self) -> &'static str {
        match self {
            Self::Paged => "Paged",
            Self::Scroll => "Scroll",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::Paged => "Pages turn without scrolling, like a paper book",
            Self::Scroll => "Scroll down the chapter, then continue to the next",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Columns {
    Single,
    #[default]
    Double,
}

impl Columns {
    pub const ALL: [Self; 2] = [Self::Single, Self::Double];

    pub fn label(self) -> &'static str {
        match self {
            Self::Single => "One page",
            Self::Double => "Two pages",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemePreset,
    pub custom: CustomPalette,
    pub font_size: f32,
    pub line_spacing: f32,
    pub font: FontChoice,
    /// Font file used when `font` is [`FontChoice::Custom`].
    pub custom_font: Option<PathBuf>,
    /// Paged spreads or a continuous chapter scroll.
    pub reading_mode: ReadingMode,
    /// One or two text columns in the paged view.
    pub columns: Columns,
    pub page_width: f32,
    pub page_padding: f32,
    /// In Paged mode, let the top of the next line peek below the last full
    /// line. Off by default so pages look like clean paper.
    pub page_preview: bool,
    pub sort: SortMode,
    pub sidebar_open: bool,
    pub last_book: Option<PathBuf>,
    /// How many custom highlight colours to keep in the persisted history.
    pub color_history_limit: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemePreset::Paper,
            custom: CustomPalette::default(),
            font_size: 19.0,
            line_spacing: 1.6,
            font: FontChoice::Georgia,
            custom_font: None,
            reading_mode: ReadingMode::Paged,
            columns: Columns::Double,
            page_width: 760.0,
            page_padding: 44.0,
            page_preview: false,
            sort: SortMode::RecentlyRead,
            sidebar_open: false,
            last_book: None,
            color_history_limit: 20,
        }
    }
}

pub fn default_colors() -> Vec<String> {
    vec![
        "#F6D365".into(),
        "#F7A072".into(),
        "#B5EAD7".into(),
        "#A9D6F5".into(),
        "#D7BDE2".into(),
        "#F5B7B1".into(),
    ]
}

impl Settings {
    fn path() -> PathBuf {
        crate::util::data_dir().join("settings.json")
    }

    pub fn load() -> Self {
        let Ok(text) = std::fs::read_to_string(Self::path()) else {
            return Self::default();
        };
        let mut settings: Self = serde_json::from_str(&text).unwrap_or_default();
        settings.color_history_limit = settings.color_history_limit();
        settings
    }

    pub fn save(&self) {
        let _ = std::fs::create_dir_all(crate::util::data_dir());
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(Self::path(), text);
        }
    }

    pub fn palette(&self) -> Palette {
        match self.theme {
            ThemePreset::Custom => Palette::from_custom(&self.custom),
            preset => Palette::preset(preset),
        }
    }

    pub fn body_size(&self) -> f32 {
        self.font_size.clamp(12.0, 40.0)
    }

    pub fn color_history_limit(&self) -> usize {
        self.color_history_limit.clamp(5, 100)
    }

    /// Number of text columns for the paged view at the given usable width.
    /// Two pages need enough room to stay readable, so narrow windows fall
    /// back to one column even when the user prefers a spread.
    pub fn reader_columns(&self, width: f32) -> usize {
        match self.columns {
            Columns::Double if width >= 900.0 => 2,
            _ => 1,
        }
    }

    pub fn apply(&self, ctx: &egui::Context, _families: &Families) {
        let palette = self.palette();
        let theme = if is_dark(palette.bg) {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        };
        ctx.set_theme(theme);
        let mut style = (*ctx.style_of(theme)).clone();
        style.visuals = visuals(&palette);
        style.spacing.item_spacing = egui::vec2(10.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 7.0);
        style.spacing.menu_margin = egui::Margin::same(8);
        style.spacing.interact_size.y = 26.0;
        style.text_styles = [
            (
                TextStyle::Heading,
                FontId::new(24.0, FontFamily::Proportional),
            ),
            (TextStyle::Body, FontId::new(14.5, FontFamily::Proportional)),
            (
                TextStyle::Monospace,
                FontId::new(13.0, FontFamily::Monospace),
            ),
            (
                TextStyle::Button,
                FontId::new(14.0, FontFamily::Proportional),
            ),
            (
                TextStyle::Small,
                FontId::new(12.0, FontFamily::Proportional),
            ),
        ]
        .into();
        ctx.set_style_of(theme, style);
    }
}

pub fn visuals(palette: &Palette) -> egui::Visuals {
    let mut visuals = if is_dark(palette.bg) {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    visuals.override_text_color = Some(palette.text);
    visuals.panel_fill = palette.bg;
    visuals.window_fill = palette.surface;
    visuals.extreme_bg_color = palette.surface_alt;
    visuals.faint_bg_color = palette.surface_alt;
    visuals.window_stroke = Stroke::new(1.0, palette.border);
    visuals.window_corner_radius = 14.into();
    visuals.menu_corner_radius = 10.into();
    visuals.selection.bg_fill = palette.highlight;
    visuals.selection.stroke = Stroke::new(1.0, palette.accent);
    visuals.hyperlink_color = palette.accent;

    visuals.widgets.noninteractive.bg_fill = palette.surface;
    visuals.widgets.noninteractive.weak_bg_fill = palette.surface;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, palette.border);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, palette.text);

    visuals.widgets.inactive.bg_fill = palette.surface_alt;
    visuals.widgets.inactive.weak_bg_fill = palette.surface_alt;
    visuals.widgets.inactive.bg_stroke = Stroke::NONE;
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, palette.text);

    visuals.widgets.hovered.bg_fill = mix(palette.surface_alt, palette.accent, 0.16);
    visuals.widgets.hovered.weak_bg_fill = mix(palette.surface_alt, palette.accent, 0.16);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, mix(palette.border, palette.accent, 0.4));
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, palette.text);

    visuals.widgets.active.bg_fill = mix(palette.surface_alt, palette.accent, 0.28);
    visuals.widgets.active.weak_bg_fill = mix(palette.surface_alt, palette.accent, 0.28);
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, palette.accent);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, palette.text);

    visuals.widgets.open.bg_fill = palette.surface_alt;
    visuals.widgets.open.fg_stroke = Stroke::new(1.0, palette.text);
    visuals
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_a_double_page_spread() {
        let settings = Settings::default();
        assert_eq!(settings.reading_mode, ReadingMode::Paged);
        assert_eq!(settings.columns, Columns::Double);
        assert_eq!(settings.reader_columns(1_400.0), 2);
        assert_eq!(settings.reader_columns(900.0), 2);
        assert_eq!(settings.reader_columns(899.0), 1);
        assert_eq!(settings.reader_columns(720.0), 1);

        let mut single = settings.clone();
        single.columns = Columns::Single;
        assert_eq!(single.reader_columns(1_400.0), 1);
    }

    #[test]
    fn older_settings_files_get_reading_defaults() {
        let settings: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.reading_mode, ReadingMode::Paged);
        assert_eq!(settings.columns, Columns::Double);
        assert!(!settings.page_preview);
        assert!(!settings.sidebar_open);
    }

    #[test]
    fn every_theme_has_a_readable_contrast_ratio() {
        fn luminance(color: Color32) -> f32 {
            fn channel(value: u8) -> f32 {
                let value = value as f32 / 255.0;
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            }
            let [r, g, b, _] = color.to_array();
            0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
        }

        for preset in ThemePreset::ALL {
            if preset == ThemePreset::Custom {
                continue;
            }
            let palette = Palette::preset(preset);
            let light = luminance(palette.bg).max(luminance(palette.text));
            let dark = luminance(palette.bg).min(luminance(palette.text));
            let ratio = (light + 0.05) / (dark + 0.05);
            assert!(
                ratio >= 4.5,
                "{} has too little contrast ({ratio:.2})",
                preset.label()
            );
        }
    }
}
