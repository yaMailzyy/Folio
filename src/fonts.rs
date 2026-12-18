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
    /// Why the requested font could not be used, if it failed to load.
    pub error: Option<String>,
    /// Extra information shown next to the typeface picker (for custom fonts).
    pub note: Option<String>,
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
            error: None,
            note: None,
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

#[derive(Clone)]
enum FaceSource {
    /// A font bundled into the executable instead of read from disk.
    Builtin(&'static [u8]),
    File(PathBuf),
}

#[derive(Clone)]
struct FontFace {
    source: FaceSource,
    index: u32,
}

impl FontFace {
    fn file(path: PathBuf) -> Self {
        Self {
            source: FaceSource::File(path),
            index: 0,
        }
    }

    fn builtin(bytes: &'static [u8]) -> Self {
        Self {
            source: FaceSource::Builtin(bytes),
            index: 0,
        }
    }
}

/// The bundled Literata family, licensed under the SIL Open Font License 1.1.
/// The faces are static instances (weights 400 and 700, optical size 12) cut
/// from the official variable fonts so every style works with egui.
fn builtin_literata() -> FaceSet {
    FaceSet {
        regular: FontFace::builtin(include_bytes!("../assets/fonts/Literata-Regular.ttf")),
        bold: Some(FontFace::builtin(include_bytes!(
            "../assets/fonts/Literata-Bold.ttf"
        ))),
        italic: Some(FontFace::builtin(include_bytes!(
            "../assets/fonts/Literata-Italic.ttf"
        ))),
        bold_italic: Some(FontFace::builtin(include_bytes!(
            "../assets/fonts/Literata-BoldItalic.ttf"
        ))),
    }
}

pub fn install(ctx: &egui::Context, choice: FontChoice, custom: Option<&Path>) -> Families {
    let mut error = None;
    let resolved = if choice == FontChoice::Custom {
        match custom.and_then(custom_faces) {
            Some((face, name)) => Some((face, name)),
            None => {
                error = Some(if custom.is_some() {
                    "The selected font file could not be loaded".to_string()
                } else {
                    "Choose a TrueType or OpenType file for this typeface".to_string()
                });
                // A broken custom font should not drop the reader to the
                // built-in sans face; a system serif is the closest fallback.
                resolve(FontChoice::Georgia)
                    .map(|face| (face, FontChoice::Georgia.label().to_string()))
            }
        }
    } else {
        resolve(choice).map(|face| (face, choice.label().to_string()))
    };

    let Some((face, display_name)) = resolved else {
        ctx.set_fonts(FontDefinitions::default());
        return Families {
            error,
            ..Families::default()
        };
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
        let data = match &face.source {
            FaceSource::Builtin(bytes) => FontData::from_static(bytes),
            FaceSource::File(path) => {
                let Ok(bytes) = std::fs::read(path) else {
                    return false;
                };
                FontData::from_blob(Arc::new(bytes), face.index)
            }
        };
        fonts.font_data.insert(key.to_string(), Arc::new(data));
        true
    };

    let mut families = Families {
        display_name,
        serif: true,
        error,
        note: None,
        ..Families::default()
    };

    let regular_key = "folio-regular";
    if !add(regular_key, &face.regular, &mut fonts) {
        ctx.set_fonts(FontDefinitions::default());
        return Families {
            error: Some("The selected font file could not be read".to_string()),
            ..Families::default()
        };
    }
    let register = |fonts: &mut FontDefinitions, key: &str| {
        let mut chain = vec![key.to_string()];
        chain.extend(fallbacks.iter().cloned());
        fonts.families.insert(FontFamily::Name(key.into()), chain);
    };
    register(&mut fonts, regular_key);
    families.regular = FontFamily::Name(regular_key.into());

    let mut missing = Vec::new();
    if let Some(bold) = &face.bold
        && add("folio-bold", bold, &mut fonts)
    {
        register(&mut fonts, "folio-bold");
        families.bold = FontFamily::Name("folio-bold".into());
    } else {
        families.bold = families.regular.clone();
        missing.push("bold");
    }

    if let Some(italic) = &face.italic
        && add("folio-italic", italic, &mut fonts)
    {
        register(&mut fonts, "folio-italic");
        families.italic = FontFamily::Name("folio-italic".into());
    } else {
        families.italic = families.regular.clone();
        missing.push("italic");
    }

    if let Some(bold_italic) = &face.bold_italic
        && add("folio-bold-italic", bold_italic, &mut fonts)
    {
        register(&mut fonts, "folio-bold-italic");
        families.bold_italic = FontFamily::Name("folio-bold-italic".into());
    } else {
        families.bold_italic = families.bold.clone();
        missing.push("bold italic");
    }

    if choice == FontChoice::Custom && !missing.is_empty() {
        families.note = Some(format!(
            "No {} variant found next to this font file; that style uses another loaded face",
            missing.join("/")
        ));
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
    if choice == FontChoice::Literata {
        return Some(builtin_literata());
    }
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

/// Load a font file chosen by the user and look for its bold and italic
/// companions in the same directory. A downloaded family usually ships as
/// `Family-Regular.ttf`, `Family-Bold.ttf`, `Family-Italic.ttf` and so on.
fn custom_faces(path: &Path) -> Option<(FaceSet, String)> {
    if !is_font_file(path) {
        return None;
    }
    let data = std::fs::read(path).ok()?;
    let parsed = ttf_parser::Face::parse(&data, 0).ok()?;
    let family = parsed
        .names()
        .into_iter()
        .filter(|name| {
            name.name_id == ttf_parser::name_id::TYPOGRAPHIC_FAMILY
                || name.name_id == ttf_parser::name_id::FAMILY
        })
        .filter_map(|name| name.to_string())
        .map(|name| name.trim().to_string())
        .find(|name| !name.is_empty())
        .or_else(|| {
            path.file_stem()
                .and_then(|stem| stem.to_str())
                .map(str::to_string)
        })?;

    let key = family_key(path);
    let mut regular = None;
    let mut bold = None;
    let mut italic = None;
    let mut bold_italic = None;
    if let Some(dir) = path.parent()
        && let Ok(entries) = std::fs::read_dir(dir)
    {
        for entry in entries.flatten() {
            let candidate = entry.path();
            if !is_font_file(&candidate) || family_key(&candidate) != key {
                continue;
            }
            let face = FontFace::file(candidate.clone());
            match style_of(&candidate) {
                Style::Regular if regular.is_none() => regular = Some(face),
                Style::Bold if bold.is_none() => bold = Some(face),
                Style::Italic if italic.is_none() => italic = Some(face),
                Style::BoldItalic if bold_italic.is_none() => bold_italic = Some(face),
                _ => {}
            }
        }
    }

    // If the picked file is itself a bold or italic face, it still becomes the
    // regular family so the text keeps the chosen look.
    let regular = regular.unwrap_or(FontFace::file(path.to_path_buf()));
    Some((
        FaceSet {
            regular,
            bold,
            italic,
            bold_italic,
        },
        family,
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Style {
    Regular,
    Bold,
    Italic,
    BoldItalic,
}

fn style_of(path: &Path) -> Style {
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default()
        .to_lowercase();
    let bold = stem.contains("bold")
        || stem.contains("black")
        || stem.contains("heavy")
        || stem.contains("extrabold");
    let italic = stem.contains("italic") || stem.contains("oblique");
    match (bold, italic) {
        (true, true) => Style::BoldItalic,
        (true, false) => Style::Bold,
        (false, true) => Style::Italic,
        (false, false) => Style::Regular,
    }
}

/// Normalized family name used to group sibling files. Style words such as
/// `Regular` or `BoldItalic` are dropped so that every file in a family maps to
/// the same key.
fn family_key(path: &Path) -> String {
    let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
        return String::new();
    };
    stem.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .filter(|word| !is_style_word(word))
        .collect()
}

fn is_style_word(word: &str) -> bool {
    matches!(
        word,
        "regular" | "normal" | "roman" | "book" | "medium" | "light" | "thin"
    ) || word.contains("bold")
        || word.contains("italic")
        || word.contains("oblique")
        || word.contains("black")
        || word.contains("heavy")
}

fn is_font_file(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                matches!(
                    extension.to_lowercase().as_str(),
                    "ttf" | "otf" | "ttc" | "otc"
                )
            })
}

fn candidate_files(choice: FontChoice) -> [[&'static str; 4]; 3] {
    match choice {
        FontChoice::Custom => candidate_files(FontChoice::Georgia),
        FontChoice::Literata => candidate_files(FontChoice::Georgia),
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
            return Some(FontFace::file(path));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sibling_font_files_share_a_family_key() {
        assert_eq!(
            family_key(Path::new("Literata-Regular.ttf")),
            family_key(Path::new("Literata-BoldItalic.ttf"))
        );
        assert_eq!(
            family_key(Path::new("Literata Bold Italic.otf")),
            "literata"
        );
        assert_eq!(
            family_key(Path::new("Bitter_36pt-Regular.ttf")),
            family_key(Path::new("Bitter_36pt-Bold.otf"))
        );
        assert_ne!(
            family_key(Path::new("Literata-Regular.ttf")),
            family_key(Path::new("Lora-Regular.ttf"))
        );
    }

    #[test]
    fn styles_are_read_from_file_names() {
        assert_eq!(style_of(Path::new("Literata-Regular.ttf")), Style::Regular);
        assert_eq!(style_of(Path::new("Literata-Bold.ttf")), Style::Bold);
        assert_eq!(style_of(Path::new("Literata-Italic.ttf")), Style::Italic);
        assert_eq!(
            style_of(Path::new("Literata-BoldItalic.ttf")),
            Style::BoldItalic
        );
        assert_eq!(style_of(Path::new("Literata-Oblique.otf")), Style::Italic);
    }

    #[test]
    fn missing_or_broken_custom_fonts_fall_back() {
        let ctx = egui::Context::default();
        let missing = std::env::temp_dir().join("folio-no-such-font.ttf");
        let families = install(&ctx, FontChoice::Custom, Some(&missing));
        assert!(families.error.is_some());
        assert!(families.serif);

        let broken = std::env::temp_dir().join("folio-broken-font.ttf");
        std::fs::write(&broken, b"not a font").unwrap();
        let families = install(&ctx, FontChoice::Custom, Some(&broken));
        assert!(families.error.is_some());
        let _ = std::fs::remove_file(&broken);
    }

    #[test]
    fn sibling_styles_are_found_next_to_a_custom_font() {
        let sets: [[&str; 4]; 3] = [
            [
                "georgia.ttf",
                "georgiab.ttf",
                "georgiai.ttf",
                "georgiaz.ttf",
            ],
            [
                "LiberationSerif-Regular.ttf",
                "LiberationSerif-Bold.ttf",
                "LiberationSerif-Italic.ttf",
                "LiberationSerif-BoldItalic.ttf",
            ],
            [
                "DejaVuSerif.ttf",
                "DejaVuSerif-Bold.ttf",
                "DejaVuSerif-Italic.ttf",
                "DejaVuSerif-BoldItalic.ttf",
            ],
        ];
        let Some(faces) = sets.iter().find_map(|files| {
            files
                .iter()
                .map(|file| find_font(file))
                .collect::<Option<Vec<_>>>()
        }) else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("folio-font-family-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let names = [
            "Demo-Regular.ttf",
            "Demo-Bold.ttf",
            "Demo-Italic.ttf",
            "Demo-BoldItalic.ttf",
        ];
        for (face, name) in faces.iter().zip(names) {
            let FaceSource::File(path) = &face.source else {
                continue;
            };
            std::fs::copy(path, dir.join(name)).unwrap();
        }
        let picked = dir.join("Demo-Regular.ttf");
        let (loaded, family) = custom_faces(&picked).expect("the copied font should load");
        assert!(!family.is_empty());
        assert!(matches!(&loaded.regular.source, FaceSource::File(path) if path == &picked));
        assert!(loaded.bold.is_some());
        assert!(loaded.italic.is_some());
        assert!(loaded.bold_italic.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bundled_literata_loads_all_four_faces() {
        let ctx = egui::Context::default();
        let families = install(&ctx, FontChoice::Literata, None);
        assert!(families.error.is_none());
        assert!(families.serif);
        assert_eq!(families.display_name, "Literata");
        assert_ne!(families.regular, families.bold);
        assert_ne!(families.regular, families.italic);
        assert_ne!(families.regular, families.bold_italic);
        assert!(families.note.is_none());
    }

    #[test]
    fn a_real_system_font_can_be_installed() {
        let Some(face) = find_font("georgia.ttf")
            .or_else(|| find_font("LiberationSerif-Regular.ttf"))
            .or_else(|| find_font("DejaVuSerif.ttf"))
        else {
            return;
        };
        let FaceSource::File(path) = &face.source else {
            return;
        };
        let ctx = egui::Context::default();
        let families = install(&ctx, FontChoice::Custom, Some(path));
        assert!(families.error.is_none());
        assert!(families.serif);
        assert!(!families.display_name.is_empty());
    }
}
