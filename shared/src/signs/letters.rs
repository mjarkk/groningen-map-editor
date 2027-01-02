//! The letters of signs. The program brings its own, so that no sign depends on what a computer has: Overpass, made after the letters of American road signs
//! as those of Dutch ones were. `font/` has it, without what signs do not need, with its licence.

use std::sync::OnceLock;

use ttf_parser::gpos::{PairAdjustment, PositioningSubtable};
use ttf_parser::{Face, GlyphId, OutlineBuilder};

use super::Font;
use super::outline::{self, Contour, Point};
use super::path::quadratic;

fn face(font: Font) -> &'static Face<'static> {
    static FACES: OnceLock<[Face<'static>; 2]> = OnceLock::new();
    let files: [&[u8]; 2] = [include_bytes!("font/Overpass-Regular.ttf"), include_bytes!("font/Overpass-Bold.ttf")];
    let faces = FACES.get_or_init(|| files.map(|f| Face::parse(f, 0).expect("the font of the program")));
    match font {
        Font::Regular => &faces[0],
        Font::Bold => &faces[1],
    }
}

/// Letters on a line from x = 0, where the ink of the first begins.
pub struct Line {
    face: &'static Face<'static>,
    /// Millimetres in a unit of the font.
    unit: f64,
    /// Each with where it begins.
    letters: Vec<(GlyphId, f64)>,
    /// Of the ink, from the first letter up to the end of the last. 0 when there is nothing to see.
    pub width: f64,
}

/// `height` is that of a capital. What the font does not have becomes a box.
pub fn line(text: &str, font: Font, height: f64) -> Line {
    let face = face(font);
    let unit = height / f64::from(face.capital_height().unwrap_or(1400));
    let mut letters = vec![];
    let (mut at, mut begin, mut end) = (0.0, None, 0.0);
    let mut before = None;
    for c in text.chars() {
        let glyph = face.glyph_index(c).unwrap_or_default();
        if let Some(before) = before {
            at += f64::from(closer(face, before, glyph));
        }
        if let Some(ink) = face.glyph_bounding_box(glyph) {
            begin.get_or_insert(at + f64::from(ink.x_min));
            end = at + f64::from(ink.x_max);
            letters.push((glyph, at));
        }
        at += f64::from(face.glyph_hor_advance(glyph).unwrap_or(0));
        before = Some(glyph);
    }
    let begin = begin.unwrap_or(0.0);
    letters.iter_mut().for_each(|l| l.1 -= begin);
    Line { face, unit, letters, width: (end - begin) * unit }
}

/// By how much the second of these letters moves, as with `To`.
fn closer(face: &Face, a: GlyphId, b: GlyphId) -> i16 {
    let lookups = face.tables().gpos.iter().flat_map(|t| t.lookups);
    let pairs = lookups.flat_map(|l| l.subtables.into_iter::<PositioningSubtable>()).filter_map(|s| match s {
        PositioningSubtable::Pair(pair) => Some(pair),
        _ => None,
    });
    for pair in pairs {
        let Some(i) = pair.coverage().get(a) else { continue };
        let found = match pair {
            PairAdjustment::Format1 { sets, .. } => sets.get(i).and_then(|s| s.get(b)),
            PairAdjustment::Format2 { classes, matrix, .. } => matrix.get((classes.0.get(a), classes.1.get(b))),
        };
        if let Some((first, _)) = found {
            return first.x_advance;
        }
    }
    0
}

impl Line {
    pub fn letters(&self) -> usize {
        self.letters.len()
    }

    /// To be filled by the rule `nonzero`. The line of the letters is at y = 0, and its width is multiplied by `narrow`.
    pub fn contours(&self, narrow: f64, off: f64) -> Vec<Contour> {
        let mut pen = Pen { line: self, narrow, off, begin: 0.0, all: vec![] };
        for (glyph, begin) in &self.letters {
            pen.begin = *begin;
            self.face.outline_glyph(*glyph, &mut pen);
        }
        pen.all
    }
}

struct Pen<'a> {
    line: &'a Line,
    narrow: f64,
    off: f64,
    begin: f64,
    all: Vec<Contour>,
}

impl Pen<'_> {
    fn point(&self, x: f32, y: f32) -> Point {
        [(f64::from(x) + self.begin) * self.line.unit * self.narrow, -f64::from(y) * self.line.unit]
    }

    fn curve(&mut self, curve: impl Fn(Point) -> [Point; 3]) {
        if let Some(contour) = self.all.last_mut()
            && let Some(from) = contour.last().copied()
        {
            outline::curve(contour, from, curve(from), self.off);
        }
    }
}

impl OutlineBuilder for Pen<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.all.push(vec![self.point(x, y)]);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.point(x, y);
        if let Some(contour) = self.all.last_mut() {
            contour.push(p);
        }
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let (by, to) = (self.point(x1, y1), self.point(x, y));
        self.curve(|from| quadratic(from, by, to));
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let points = [self.point(x1, y1), self.point(x2, y2), self.point(x, y)];
        self.curve(|_| points);
    }

    fn close(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_font_has_what_names_in_groningen_need() {
        let letters = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789ÄËÏÖÜäëïöüÁÉÍÓÚáéíóúÀÈàèÂÊÎÔÛâêîôûÇçÑñĲĳ.,:;'’‘\"„”&/()+-–!?€²½";
        for font in [Font::Regular, Font::Bold] {
            let missing: String = letters.chars().filter(|c| face(font).glyph_index(*c).is_none()).collect();
            assert_eq!(missing, "");
        }
    }

    #[test]
    fn a_line_begins_and_ends_at_its_ink() {
        for (text, letters) in [("Herestraat", 10), (" a b ", 2), ("i", 1), ("漢", 1)] {
            let line = line(text, Font::Bold, 70.0);
            let x: Vec<f64> = line.contours(1.0, 0.1).iter().flatten().map(|p| p[0]).collect();
            let (low, high) = (x.iter().copied().fold(f64::MAX, f64::min), x.iter().copied().fold(f64::MIN, f64::max));
            assert!(low.abs() < 0.2 && (high - line.width).abs() < 0.2, "{text}: {low} to {high} of {}", line.width);
            assert_eq!(line.letters(), letters);
        }
        assert_eq!(line("  ", Font::Regular, 70.0).width, 0.0);
    }

    #[test]
    fn a_capital_is_as_high_as_asked() {
        let y: Vec<f64> = line("H", Font::Regular, 70.0).contours(1.0, 0.1).iter().flatten().map(|p| p[1]).collect();
        assert!(y.iter().all(|y| (-70.0..=0.0).contains(y)) && y.contains(&-70.0) && y.contains(&0.0), "{y:?}");
    }

    #[test]
    fn some_pairs_stand_closer() {
        for font in [Font::Regular, Font::Bold] {
            let face = face(font);
            let by = |a, b| closer(face, face.glyph_index(a).unwrap(), face.glyph_index(b).unwrap());
            assert!(by('T', 'o') < 0 && by('A', 'V') < 10 * by('H', 'H'));
        }
    }
}
