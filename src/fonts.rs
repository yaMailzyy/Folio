//! System serif fonts for high-quality book typography.
//!
//! The reader uses four families (regular, bold, italic, bold italic) so that
//! inline emphasis keeps the same typeface. When no suitable serif font is
//! installed we gracefully fall back to egui's built-in font.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{FontData, FontDefinitions, FontFamily};

use crate::theme::FontChoice;

#[derive(Clone, Debug)]
pub struct Families {
    pub regular: FontFamily,
    pub bold: FontFamily,
    pub italic: FontFamily,
    pub bold_italic: FontFamily,
    pub mono: FontFamily,
    pub display_name: String,
    pub serif: bool,
}

impl Default for Families {
    fn default() -> Self {
        Self {
            regular: FontFamily::Proportional,
            bold: FontFamily::Proportional,
            italic: FontFamily::Proportional,
            bold_italic: FontFamily::Proportional,
            mono: FontFamily::Monospace,
            display_name: "Default".into(),
            serif: false,
        }
    }
}

impl Families {
    pub fn for_style(&self, bold: bool, italic: bool) -> FontFamily {
        match (bold, italic) {
            (true, true) => self.bold_italic.clone(),
            (true, false) => self.bold.clone(),
            (false, true) => self.italic.clone(),
            (false, false) => self.regular.clone(),
        }
    }
}

struct FontFace {
    path: PathBuf,
    index: u32,
}

pub fn install(ctx: &egui::Context, choice: FontChoice) -> Families {
    let Some(face) = resolve(choice) else {
        ctx.set_fonts(FontDefinitions::default());
        return Families::default();
    };

    let mut fonts = FontDefinitions::default();
    // Only chain fonts that egui actually ships; referencing a missing family
    // makes epaint panic when the family is first laid out.
    let fallbacks: Vec<String> = ["Ubuntu-Light", "egui-icons", "NotoEmoji-Regular", "Hack"]
        .into_iter()
        .filter(|name| fonts.font_data.contains_key(*name))
        .map(str::to_string)
        .collect();

    let add = |key: &str, face: &FontFace, fonts: &mut FontDefinitions| -> bool {
        let Ok(bytes) = std::fs::read(&face.path) else {
            return false;
        };
        fonts.font_data.insert(
            key.to_string(),
            Arc::new(FontData::from_blob(Arc::new(bytes), face.index)),
        );
        true
    };

    let mut families = Families {
        display_name: choice.label().to_string(),
        serif: true,
        ..Families::default()
    };

    let regular_key = "folio-regular";
    if !add(regular_key, &face.regular, &mut fonts) {
        ctx.set_fonts(FontDefinitions::default());
        return Families::default();
    }
    let register = |fonts: &mut FontDefinitions, key: &str| {
        let mut chain = vec![key.to_string()];
        chain.extend(fallbacks.iter().cloned());
        fonts.families.insert(FontFamily::Name(key.into()), chain);
    };
    register(&mut fonts, regular_key);
    families.regular = FontFamily::Name(regular_key.into());

    if let Some(bold) = &face.bold
        && add("folio-bold", bold, &mut fonts)
    {
        register(&mut fonts, "folio-bold");
        families.bold = FontFamily::Name("folio-bold".into());
    } else {
        families.bold = families.regular.clone();
    }

    if let Some(italic) = &face.italic
        && add("folio-italic", italic, &mut fonts)
    {
        register(&mut fonts, "folio-italic");
        families.italic = FontFamily::Name("folio-italic".into());
    } else {
        families.italic = families.regular.clone();
    }

    if let Some(bold_italic) = &face.bold_italic
        && add("folio-bold-italic", bold_italic, &mut fonts)
    {
        register(&mut fonts, "folio-bold-italic");
        families.bold_italic = FontFamily::Name("folio-bold-italic".into());
    } else {
        families.bold_italic = families.bold.clone();
    }

    ctx.set_fonts(fonts);
    families
}

struct FaceSet {
    regular: FontFace,
    bold: Option<FontFace>,
    italic: Option<FontFace>,
    bold_italic: Option<FontFace>,
}

fn resolve(choice: FontChoice) -> Option<FaceSet> {
    let families = candidate_files(choice);
    for family in families {
        if let Some(set) = try_family(family) {
            return Some(set);
        }
    }
    // Any serif is better than no serif.
    if choice != FontChoice::Georgia
        && let Some(set) = try_family(candidate_files(FontChoice::Georgia)[0])
    {
        return Some(set);
    }
    generic_serif()
}

fn try_family(files: [&'static str; 4]) -> Option<FaceSet> {
    let regular = find_font(files[0])?;
    Some(FaceSet {
        bold: find_font(files[1]),
        italic: find_font(files[2]),
        bold_italic: find_font(files[3]),
        regular,
    })
}

fn generic_serif() -> Option<FaceSet> {
    for files in [
        [
            "DejaVuSerif.ttf",
            "DejaVuSerif-Bold.ttf",
            "DejaVuSerif-Italic.ttf",
            "DejaVuSerif-BoldItalic.ttf",
        ],
        [
            "LiberationSerif-Regular.ttf",
            "LiberationSerif-Bold.ttf",
            "LiberationSerif-Italic.ttf",
            "LiberationSerif-BoldItalic.ttf",
        ],
        [
            "NotoSerif-Regular.ttf",
            "NotoSerif-Bold.ttf",
            "NotoSerif-Italic.ttf",
            "NotoSerif-BoldItalic.ttf",
        ],
    ] {
        if let Some(set) = try_family(files) {
            return Some(set);
        }
    }
    None
}

fn candidate_files(choice: FontChoice) -> [[&'static str; 4]; 3] {
    match choice {
        FontChoice::Georgia => [
            [
                "georgia.ttf",
                "georgiab.ttf",
                "georgiai.ttf",
                "georgiaz.ttf",
            ],
            [
                "Georgia.ttf",
                "Georgia Bold.ttf",
                "Georgia Italic.ttf",
                "Georgia Bold Italic.ttf",
            ],
            [
                "DejaVuSerif.ttf",
                "DejaVuSerif-Bold.ttf",
                "DejaVuSerif-Italic.ttf",
                "DejaVuSerif-BoldItalic.ttf",
            ],
        ],
        FontChoice::Times => [
            ["times.ttf", "timesbd.ttf", "timesi.ttf", "timesbi.ttf"],
            [
                "Times New Roman.ttf",
                "Times New Roman Bold.ttf",
                "Times New Roman Italic.ttf",
                "Times New Roman Bold Italic.ttf",
            ],
            [
                "LiberationSerif-Regular.ttf",
                "LiberationSerif-Bold.ttf",
                "LiberationSerif-Italic.ttf",
                "LiberationSerif-BoldItalic.ttf",
            ],
        ],
        FontChoice::Cambria => [
            [
                "cambria.ttc",
                "cambriab.ttf",
                "cambriai.ttf",
                "cambriaz.ttf",
            ],
            [
                "Cambria.ttc",
                "Cambria Bold.ttf",
                "Cambria Italic.ttf",
                "Cambria Bold Italic.ttf",
            ],
            [
                "DejaVuSerif.ttf",
                "DejaVuSerif-Bold.ttf",
                "DejaVuSerif-Italic.ttf",
                "DejaVuSerif-BoldItalic.ttf",
            ],
        ],
        FontChoice::Constantia => [
            [
                "constan.ttf",
                "constanb.ttf",
                "constani.ttf",
                "constanz.ttf",
            ],
            [
                "Constantia.ttf",
                "Constantia Bold.ttf",
                "Constantia Italic.ttf",
                "Constantia Bold Italic.ttf",
            ],
            [
                "DejaVuSerif.ttf",
                "DejaVuSerif-Bold.ttf",
                "DejaVuSerif-Italic.ttf",
                "DejaVuSerif-BoldItalic.ttf",
            ],
        ],
        FontChoice::Palatino => [
            ["pala.ttf", "palab.ttf", "palai.ttf", "palabi.ttf"],
            [
                "Palatino.ttc",
                "Palatino Bold.ttf",
                "Palatino Italic.ttf",
                "Palatino Bold Italic.ttf",
            ],
            [
                "DejaVuSerif.ttf",
                "DejaVuSerif-Bold.ttf",
                "DejaVuSerif-Italic.ttf",
                "DejaVuSerif-BoldItalic.ttf",
            ],
        ],
        FontChoice::BookAntiqua => [
            ["BOOKOS.TTF", "BOOKOSB.TTF", "BOOKOSI.TTF", "BOOKOSBI.TTF"],
            [
                "Book Antiqua.ttf",
                "Book Antiqua Bold.ttf",
                "Book Antiqua Italic.ttf",
                "Book Antiqua Bold Italic.ttf",
            ],
            [
                "DejaVuSerif.ttf",
                "DejaVuSerif-Bold.ttf",
                "DejaVuSerif-Italic.ttf",
                "DejaVuSerif-BoldItalic.ttf",
            ],
        ],
        FontChoice::Sans => [
            [
                "segoeui.ttf",
                "segoeuib.ttf",
                "segoeuii.ttf",
                "segoeuiz.ttf",
            ],
            [
                "Helvetica.ttc",
                "Helvetica Bold.ttf",
                "Helvetica Oblique.ttf",
                "Helvetica Bold Oblique.ttf",
            ],
            [
                "DejaVuSans.ttf",
                "DejaVuSans-Bold.ttf",
                "DejaVuSans-Oblique.ttf",
                "DejaVuSans-BoldOblique.ttf",
            ],
        ],
    }
}

fn find_font(file_name: &str) -> Option<FontFace> {
    for dir in font_dirs() {
        let path = dir.join(file_name);
        if path.is_file() {
            // `.ttc` collections are supported by selecting the first face.
            return Some(FontFace { path, index: 0 });
        }
    }
    None
}

fn font_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if cfg!(windows) {
        let windir = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("C:\\Windows"));
        dirs.push(windir.join("Fonts"));
    } else if cfg!(target_os = "macos") {
        dirs.push(PathBuf::from("/System/Library/Fonts/Supplemental"));
        dirs.push(PathBuf::from("/Library/Fonts"));
        dirs.push(PathBuf::from("/System/Library/Fonts"));
        if let Some(home) = std::env::var_os("HOME") {
            dirs.push(Path::new(&home).join("Library/Fonts"));
        }
    } else {
        dirs.push(PathBuf::from("/usr/share/fonts/truetype/dejavu"));
        dirs.push(PathBuf::from("/usr/share/fonts/truetype/liberation"));
        dirs.push(PathBuf::from("/usr/share/fonts/truetype/liberation2"));
        dirs.push(PathBuf::from("/usr/share/fonts/TTF"));
        dirs.push(PathBuf::from("/usr/share/fonts"));
        if let Some(home) = std::env::var_os("HOME") {
            dirs.push(Path::new(&home).join(".local/share/fonts"));
            dirs.push(Path::new(&home).join(".fonts"));
        }
    }
    dirs
}
