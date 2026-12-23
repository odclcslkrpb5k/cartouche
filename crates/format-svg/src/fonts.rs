//! The system's fonts, for paranoid-svg, which only names what it wants: found by fontdb, read here.

use fontdb::Family as Wanted;
use paranoid_font::Face;
use paranoid_svg::{Family, Font, Fonts, Query};
use std::cell::Cell;
use std::sync::{LazyLock, Mutex, PoisonError};

/// The system's fonts, scanned once per process (memory-mapped: only their headers are read).
/// Measured on the owner's desktop (659 fonts, 2026-12-13): 43-170 ms warm to cold, against
/// 350-780 ms reading every file whole; so the scan starts on a thread as soon as the probe sees
/// text, and runs while the window manager maps the window.
#[expect(
    clippy::disallowed_methods,
    reason = "SVG text is drawn with the system's fonts (owner, 2026-12-13; plan §2)"
)]
pub(crate) static FONTS: LazyLock<fontdb::Database> = LazyLock::new(|| {
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    installed_generics(&mut db);
    db
});

/// The fonts drawings have used, whole, for as long as the process lives. A font is kept once,
/// however many drawings use it, so what this holds is bounded by the fonts installed.
static READ: Mutex<Vec<(fontdb::ID, Font<'static>)>> = Mutex::new(Vec::new());

/// The font `id`, copied out of its mapping the first time: fontdb lends a mapping only for the
/// length of a call, and holding one longer would take `unsafe`.
fn read(id: fontdb::ID) -> Option<Font<'static>> {
    // A panic while it was held left at worst a font not yet kept.
    let mut read = READ.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(&(_, font)) = read.iter().find(|(of, _)| *of == id) {
        return Some(font);
    }
    let font = FONTS.with_face_data(id, |data, index| {
        let mut own = Vec::new();
        own.try_reserve_exact(data.len()).ok()?;
        own.extend_from_slice(data);
        Some(Font { data: own.leak(), index })
    })??;
    read.push((id, font));
    Some(font)
}

/// How many fonts one drawing may open to look for characters its own fonts lack. Opening one
/// takes about 30 us (2026-12-23), so this is about half a second. Nothing else bounds it: a small
/// file naming 3000 characters no font has searched all 659 for each, and took a minute.
const MAX_OPENED: u32 = 16_384;

/// [`FONTS`] as paranoid-svg asks for them, for one drawing; waits for the scan if it is still
/// running.
#[derive(Default)]
pub(crate) struct SystemFonts {
    /// Fonts opened so far in looking for characters.
    opened: Cell<u32>,
    /// The fonts that had one, tried first for the next: a script's characters are mostly
    /// together, and then look alike.
    helped: Cell<Vec<fontdb::ID>>,
}

impl SystemFonts {
    /// Whether the font has `c`; `None` when the drawing has opened all it may.
    fn has(&self, id: fontdb::ID, c: char) -> Option<bool> {
        let opened = self.opened.get().checked_add(1).filter(|&n| n <= MAX_OPENED)?;
        self.opened.set(opened);
        FONTS
            .with_face_data(id, |data, index| {
                Face::parse(data, index).is_ok_and(|font| font.glyph(c).is_some())
            })
            .or(Some(false))
    }
}

/// CSS's nine widths; anything past an end is that end.
fn stretch(width: u16) -> fontdb::Stretch {
    match width {
        0 | 1 => fontdb::Stretch::UltraCondensed,
        2 => fontdb::Stretch::ExtraCondensed,
        3 => fontdb::Stretch::Condensed,
        4 => fontdb::Stretch::SemiCondensed,
        5 => fontdb::Stretch::Normal,
        6 => fontdb::Stretch::SemiExpanded,
        7 => fontdb::Stretch::Expanded,
        8 => fontdb::Stretch::ExtraExpanded,
        _ => fontdb::Stretch::UltraExpanded,
    }
}

/// How far a font is from the one asked for, nearest least: its slant, then its weight, then
/// whether it has not `helped` this drawing yet.
fn far(
    (style, weight): (fontdb::Style, u16),
    helped: bool,
    asked: &Query<'_>,
) -> (bool, u16, bool) {
    let italic = style != fontdb::Style::Normal;
    (italic != asked.italic, weight.abs_diff(asked.weight), !helped)
}

fn query<'q>(families: &'q [Wanted<'q>], query: &Query<'_>) -> fontdb::Query<'q> {
    fontdb::Query {
        families,
        weight: fontdb::Weight(query.weight),
        stretch: stretch(query.width),
        style: if query.italic { fontdb::Style::Italic } else { fontdb::Style::Normal },
    }
}

impl Fonts for SystemFonts {
    fn find(&self, asked: &Query<'_>) -> Option<Font<'_>> {
        let families: Vec<Wanted<'_>> = asked
            .families
            .iter()
            .map(|&family| match family {
                Family::Name(name) => Wanted::Name(name),
                Family::Serif => Wanted::Serif,
                Family::SansSerif => Wanted::SansSerif,
                Family::Cursive => Wanted::Cursive,
                Family::Fantasy => Wanted::Fantasy,
                Family::Monospace => Wanted::Monospace,
            })
            // What a drawing gets that names no font there is, as most viewers give it.
            .chain([Wanted::Serif])
            .collect();
        read(FONTS.query(&query(&families, asked))?)
    }

    /// Of the fonts with the character, one as slanted and as near in weight as can be; one that
    /// had another of the drawing's characters before any that did not.
    fn with(&self, c: char, asked: &Query<'_>) -> Option<Font<'_>> {
        let mut helped = self.helped.take();
        let mut faces: Vec<&fontdb::FaceInfo> = FONTS.faces().collect();
        faces.sort_by_key(|f| far((f.style, f.weight.0), helped.contains(&f.id), asked));
        // The first that has it, or the first the drawing may not open any more.
        let found = faces
            .into_iter()
            .find_map(|face| match self.has(face.id, c) {
                Some(false) => None,
                Some(true) => Some(Some(face.id)),
                None => Some(None),
            })
            .flatten();
        helped.extend(found.filter(|id| !helped.contains(id)));
        self.helped.set(helped);
        read(found?)
    }
}

/// Generic families (`sans-serif`, `serif`, `monospace`) mapped to installed fonts. fontdb takes
/// the first name in fontconfig's preference list even when that font is not installed, which
/// left generic text undrawn (M3: zero glyphs with `DejaVu` installed). Its choice stays if
/// installed; otherwise the first installed of the usual Linux preferences; otherwise any.
fn installed_generics(db: &mut fontdb::Database) {
    type Set = fn(&mut fontdb::Database, String);
    let installed = |db: &fontdb::Database, name: &str| {
        db.faces().any(|f| f.families.iter().any(|(family, _)| family.eq_ignore_ascii_case(name)))
    };
    let any = db.faces().find_map(|f| f.families.first().map(|(name, _)| name.clone()));
    let generics: [(Wanted<'_>, &[&str], Set); 3] = [
        (
            Wanted::SansSerif,
            &["DejaVu Sans", "Noto Sans", "Liberation Sans", "Cantarell", "Arial", "FreeSans"],
            fontdb::Database::set_sans_serif_family::<String>,
        ),
        (
            Wanted::Serif,
            &["DejaVu Serif", "Noto Serif", "Liberation Serif", "Times New Roman", "FreeSerif"],
            fontdb::Database::set_serif_family::<String>,
        ),
        (
            Wanted::Monospace,
            &["DejaVu Sans Mono", "Noto Sans Mono", "Liberation Mono", "Courier New", "FreeMono"],
            fontdb::Database::set_monospace_family::<String>,
        ),
    ];
    for (generic, preferred, set) in generics {
        let current = db.family_name(&generic).to_owned();
        if installed(db, &current) {
            continue;
        }
        let choice = preferred
            .iter()
            .find(|name| installed(db, name))
            .map(|name| (*name).to_owned())
            .or_else(|| any.clone());
        if let Some(name) = choice {
            set(db, name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FONTS, Family, Fonts as _, MAX_OPENED, Query, SystemFonts, far, stretch};
    use fontdb::Style::{Italic, Normal, Oblique};

    fn asked<'a>(weight: u16, italic: bool) -> Query<'a> {
        Query { families: &[Family::SansSerif], weight, italic, width: 5 }
    }

    #[test]
    fn looking_for_characters_no_font_has_ends() {
        let fonts = SystemFonts::default();
        let faces = u32::try_from(FONTS.faces().count()).unwrap();
        let enough = MAX_OPENED / faces + 2;
        for c in (0x10_0000..).filter_map(char::from_u32).take(enough.try_into().unwrap()) {
            assert!(fonts.with(c, &asked(400, false)).is_none());
        }
        assert_eq!(fonts.opened.get(), MAX_OPENED);
        assert!(fonts.with('a', &asked(400, false)).is_none(), "not one more is opened");
    }

    #[test]
    fn the_font_found_has_the_weight_asked_for() {
        let fonts = SystemFonts::default();
        let weight_of = |weight| {
            let font = fonts.find(&asked(weight, false)).unwrap();
            FONTS
                .faces()
                .find(|f| {
                    FONTS.with_face_data(f.id, |d, i| d == font.data && i == font.index)
                        == Some(true)
                })
                .unwrap()
                .weight
                .0
        };
        assert_eq!((weight_of(400), weight_of(700)), (400, 700));
    }

    #[test]
    fn widths_are_css_s_nine() {
        // CSS Fonts 4: from ultra-condensed, 1, to ultra-expanded, 9.
        assert_eq!(
            (1..=9).map(|w| stretch(w).to_number()).collect::<Vec<_>>(),
            (1..=9).collect::<Vec<_>>()
        );
        assert_eq!((stretch(0).to_number(), stretch(10).to_number()), (1, 9));
    }

    #[test]
    fn the_nearest_font_is_as_slanted_then_as_heavy_then_one_that_helped() {
        let upright = asked(400, false);
        assert_eq!(far((Normal, 400), true, &upright), (false, 0, false));
        assert_eq!(far((Italic, 300), true, &upright), (true, 100, false));
        assert_eq!(far((Oblique, 700), false, &asked(400, true)), (false, 300, true));
        assert_eq!(far((Normal, 400), false, &asked(400, true)), (true, 0, true));
    }

    #[test]
    fn a_font_that_helped_is_kept_once() {
        let fonts = SystemFonts::default();
        for c in ['\u{639}', '\u{628}', '\u{62c}'] {
            assert!(fonts.with(c, &asked(400, false)).is_some());
        }
        assert_eq!(fonts.helped.take().len(), 1);
    }
}
