//! The map is divided along the squares of web maps ("slippy map") at zoom 15, about 734 x 732 m in Groningen. The local frame is
//! RD New minus [`ORIGIN`]: x east, y north, metres. The squares lie turned by almost a degree in it.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

pub const ZOOM: u32 = 15;
pub const CRS: &str = "EPSG:28992";
pub const ORIGIN: [f64; 2] = [235_940.0, 581_920.0];

/// A square of the grid. `y` goes south.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Tile {
    pub x: u32,
    pub y: u32,
}

/// What can be claimed: a square, or what belongs to the map as a whole, such as the sky.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Place {
    Base,
    At(Tile),
}

/// Degrees to RD New, by the series of Schreutelkamp and Strang van Hees. It is 0.3 m off here, which moves the borders
/// of the tiles a little and nothing else. It needs no tables, so every program finds the same borders.
fn rd(lat: f64, lon: f64) -> [f64; 2] {
    let (p, l) = (0.36 * (lat - 52.155_174_40), 0.36 * (lon - 5.387_206_21));
    let sum = |terms: &[(i32, i32, f64)]| -> f64 {
        terms
            .iter()
            .map(|(a, b, k)| k * p.powi(*a) * l.powi(*b))
            .sum()
    };
    let x = sum(&[
        (0, 1, 190_094.945),
        (1, 1, -11_832.228),
        (2, 1, -114.221),
        (0, 3, -32.391),
        (1, 0, -0.705),
        (3, 1, -2.340),
        (1, 3, -0.608),
        (0, 2, -0.008),
        (2, 3, 0.148),
    ]);
    let y = sum(&[
        (1, 0, 309_056.544),
        (0, 2, 3638.893),
        (2, 0, 73.077),
        (1, 2, -157.984),
        (3, 0, 59.788),
        (0, 1, 0.433),
        (2, 2, -6.439),
        (1, 1, -0.032),
        (0, 4, 0.092),
        (1, 4, -0.054),
    ]);
    [155_000.0 + x, 463_000.0 + y]
}

/// North-west corner of a square in the local frame, to the millimetre.
fn corner(x: u32, y: u32) -> [f64; 2] {
    let n = f64::from(1u32 << ZOOM);
    let lon = f64::from(x) / n * 360.0 - 180.0;
    let lat = (std::f64::consts::PI * (1.0 - 2.0 * f64::from(y) / n))
        .sinh()
        .atan();
    let [e, n] = rd(lat.to_degrees(), lon);
    [e - ORIGIN[0], n - ORIGIN[1]].map(|v| (v * 1000.0).round() / 1000.0)
}

/// How far a point lies to the left of the line from a to b, in metres.
pub fn left_of(a: [f64; 2], b: [f64; 2], p: [f64; 2]) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    (dx * (p[1] - a[1]) - dy * (p[0] - a[0])) / dx.hypot(dy)
}

impl Tile {
    /// South-west, south-east, north-east, north-west. Neighbours have the same corners, so the same edge.
    pub fn outline(self) -> [[f64; 2]; 4] {
        let Self { x, y } = self;
        [
            corner(x, y + 1),
            corner(x + 1, y + 1),
            corner(x + 1, y),
            corner(x, y),
        ]
    }

    /// Where points of this tile are counted from: whole metres.
    pub fn origin(self) -> [f64; 3] {
        let [sw, ..] = self.outline();
        [sw[0].floor(), sw[1].floor(), 0.0]
    }

    /// Metres that a point lies outside; negative inside.
    pub fn outside(self, p: [f64; 2]) -> f64 {
        let o = self.outline();
        let sides = (0..4).map(|i| -left_of(o[i], o[(i + 1) % 4], p));
        sides.fold(f64::MIN, f64::max)
    }

    /// The tile that holds a point of the local frame. One on the edge belongs to the west or the south.
    pub fn at(p: [f64; 2]) -> Self {
        // Near the origin of the frame all tiles are nearly the same size, so walking there takes few steps.
        let mut t = Self { x: 16984, y: 10641 };
        for _ in 0..200 {
            let [sw, se, ne, nw] = t.outline();
            let size = se[0] - sw[0];
            let steps = |d: f64| {
                if d > 0.0 {
                    (d / size).ceil().min(1e6) as u32
                } else {
                    0
                }
            };
            let west = steps(-left_of(nw, sw, p));
            let east = steps(-left_of(se, ne, p));
            let south = steps(-left_of(sw, se, p));
            let north = steps(-left_of(ne, nw, p));
            if west + east + south + north == 0 {
                break;
            }
            let most = (1 << ZOOM) - 2;
            t.x = (t.x + east).saturating_sub(west).min(most);
            t.y = (t.y + south).saturating_sub(north).min(most);
        }
        t
    }

    /// The name of the part of a model that lies in this tile: `a/b.dae` -> `a/b.16984-10641.dae`
    pub fn name_in(self, name: &str) -> String {
        match name.rsplit_once('.') {
            Some((stem, end)) if !end.contains('/') => format!("{stem}.{self}.{end}"),
            _ => format!("{name}.{self}"),
        }
    }

    /// The tile that a name of [`Tile::name_in`] is about.
    pub fn of_part(name: &str) -> Option<Self> {
        let mut ends = name.rsplit('.').take(2);
        ends.find_map(|end| end.parse::<Place>().ok()?.tile())
    }

    pub fn neighbours(self) -> impl Iterator<Item = Self> {
        let around = (-1i64..=1).flat_map(|dx| (-1i64..=1).map(move |dy| (dx, dy)));
        around.filter(|d| *d != (0, 0)).filter_map(move |(dx, dy)| {
            let x = u32::try_from(i64::from(self.x) + dx).ok()?;
            let y = u32::try_from(i64::from(self.y) + dy).ok()?;
            Some(Self { x, y })
        })
    }
}

impl fmt::Display for Tile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", self.x, self.y)
    }
}

impl Place {
    pub fn tile(self) -> Option<Tile> {
        match self {
            Self::Base => None,
            Self::At(t) => Some(t),
        }
    }
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Base => f.write_str("base"),
            Self::At(t) => t.fmt(f),
        }
    }
}

impl FromStr for Place {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        if s == "base" {
            return Ok(Self::Base);
        }
        let number = |s: &str| {
            let plain = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
            let n = plain.then(|| s.parse::<u32>().ok()).flatten()?;
            // One tile has one name.
            (n < 1 << ZOOM && n.to_string() == s).then_some(n)
        };
        let tile = s.split_once('-').and_then(|(x, y)| {
            Some(Tile {
                x: number(x)?,
                y: number(y)?,
            })
        });
        tile.map(Self::At)
            .ok_or_else(|| format!("{s:?} is not a tile; one looks like 16984-10641"))
    }
}

impl Serialize for Place {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        to.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Place {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        let text = std::borrow::Cow::<str>::deserialize(from)?;
        text.parse().map_err(de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIDDLE: Tile = Tile { x: 16984, y: 10641 };

    #[test]
    fn borders_lie_where_the_national_transformation_puts_them() {
        // By PROJ, for the tile with the origin of the frame.
        let known = [
            [-468.091, -581.959],
            [265.795, -569.629],
            [253.439, 162.432],
            [-480.336, 150.103],
        ];
        for (ours, theirs) in MIDDLE.outline().iter().zip(known) {
            let off = (ours[0] - theirs[0]).hypot(ours[1] - theirs[1]);
            assert!(off < 0.35, "{ours:?} is {off} m from {theirs:?}");
        }
    }

    #[test]
    fn neighbours_share_their_edge_and_every_point_has_one_tile() {
        let [_, se, ne, _] = MIDDLE.outline();
        let [sw, _, _, nw] = Tile {
            x: MIDDLE.x + 1,
            ..MIDDLE
        }
        .outline();
        assert_eq!((se, ne), (sw, nw));
        for x in -14..14 {
            for y in -14..14 {
                let p = [f64::from(x) * 997.3, f64::from(y) * 991.7];
                let t = Tile::at(p);
                assert!(t.outside(p) <= 0.0, "{p:?} is not in {t}");
                assert!(t.neighbours().all(|n| n.outside(p) >= 0.0), "{p:?}");
            }
        }
    }

    #[test]
    fn a_far_away_point_ends_too() {
        Tile::at([1e9, -1e9]);
        Tile::at([f64::NAN, 0.0]);
    }

    #[test]
    fn names_read_back_and_nothing_else_does() {
        for name in ["base", "16984-10641", "0-0"] {
            assert_eq!(name.parse::<Place>().unwrap().to_string(), name);
        }
        for wrong in [
            "", "Base", "1", "1-", "-1-2", "+1-2", "01-2", "1-2-3", "40000-1", "../1-2",
        ] {
            assert!(wrong.parse::<Place>().is_err(), "{wrong}");
        }
    }
}
