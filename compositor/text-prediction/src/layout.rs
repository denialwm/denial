//! Letter-key geometry for the spatial model.
//!
//! [`KeyboardLayout::phone`] mirrors the letters layer of the mobile shell's
//! keyboard (`shell_osk_panel.dart`). The shell reports each touch as an
//! offset from its key's center in key pitches, which
//! [`KeyboardLayout::touch_at`] places on this geometry, so the keyboard's
//! real size never matters. Hit testing uses square hit boxes:
//! every point of a row band belongs to the key whose box is nearest, gaps and
//! side insets included.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    pub fn distance(self, other: Self) -> f32 {
        (self.x - other.x).hypot(self.y - other.y)
    }
}

/// One key: its visual rectangle and what it types. `None` for keys that
/// type no letter (shift, backspace).
#[derive(Clone, Copy, Debug)]
pub struct Key {
    pub byte: Option<u8>,
    pub left: f32,
    pub right: f32,
}

#[derive(Clone, Debug)]
pub struct Row {
    pub top: f32,
    pub bottom: f32,
    pub keys: Vec<Key>,
}

#[derive(Clone, Debug)]
pub struct KeyboardLayout {
    rows: Vec<Row>,
    centers: [Option<Point>; 128],
    /// Horizontal distance between neighbouring letter centers, the unit of
    /// every spatial cost.
    pitch: f32,
    /// Vertical distance between neighbouring row centers.
    row_pitch: f32,
}

impl KeyboardLayout {
    pub fn new(rows: Vec<Row>) -> Self {
        let mut centers = [None; 128];
        for row in &rows {
            let y = (row.top + row.bottom) / 2.0;
            for key in &row.keys {
                if let Some(byte) = key.byte {
                    centers[usize::from(byte)] = Some(Point::new((key.left + key.right) / 2.0, y));
                }
            }
        }
        let pitch = rows
            .first()
            .and_then(|row| {
                let letters: Vec<_> = row.keys.iter().filter(|key| key.byte.is_some()).collect();
                (letters.len() >= 2).then(|| {
                    let first = letters[0];
                    let last = letters[letters.len() - 1];
                    ((last.left + last.right) - (first.left + first.right))
                        / 2.0
                        / (letters.len() - 1) as f32
                })
            })
            .unwrap_or(1.0);
        let row_pitch = match rows.as_slice() {
            [first, second, ..] => (second.top + second.bottom - first.top - first.bottom) / 2.0,
            _ => pitch,
        };
        Self {
            rows,
            centers,
            pitch,
            row_pitch,
        }
    }

    /// The mobile shell's US letters layer on a `width` x `row_height`
    /// keyboard (logical pixels), with its padding and gaps. The second row's
    /// nine letters are as wide as the first row's ten, half a key of space
    /// at each side.
    pub fn phone(width: f32, row_height: f32) -> Self {
        Self::from_rows(
            &[b"qwertyuiop", b"asdfghjkl", b"zxcvbnm"],
            width,
            row_height,
        )
    }

    /// Builds a three-row phone keyboard layout from its letter rows,
    /// matching `shell_osk_panel.dart`'s spacing and third-row Shift/Backspace
    /// ends.
    pub fn from_rows(letter_rows: &[&[u8]; 3], width: f32, row_height: f32) -> Self {
        let compact = width < 560.0;
        let padding = if compact { 8.0 } else { 12.0 };
        let gap = if compact { 5.0 } else { 6.0 };
        let row_gap = if compact { 6.0 } else { 7.0 };
        let inner = width - 2.0 * padding;
        let top_count = letter_rows[0].len().max(1) as f32;
        let mut out = Vec::with_capacity(3);
        for (index, letters) in letter_rows.iter().enumerate() {
            let top = index as f32 * (row_height + row_gap);
            let inset = if index == 1 && letters.len() + 1 == letter_rows[0].len() {
                0.5 * (inner + gap) / top_count
            } else {
                0.0
            };
            let left = padding + inset;
            let span = inner - 2.0 * inset;
            let mut spec: Vec<(Option<u8>, f32)> = Vec::with_capacity(letters.len() + 2);
            if index == 2 {
                let end_flex = if letters.len() <= 7 { 15.0 } else { 12.5 };
                spec.push((None, end_flex));
                for &byte in *letters {
                    spec.push((Some(byte), 10.0));
                }
                spec.push((None, end_flex));
            } else {
                for &byte in *letters {
                    spec.push((Some(byte), 10.0));
                }
            }
            let flex: f32 = spec.iter().map(|(_, f)| *f).sum();
            let unit = (span - gap * (spec.len().saturating_sub(1)) as f32) / flex;
            let mut x = left;
            let mut row = Vec::with_capacity(spec.len());
            for (byte, key_flex) in spec {
                let right = x + unit * key_flex;
                row.push(Key {
                    byte,
                    left: x,
                    right,
                });
                x = right + gap;
            }
            out.push(Row {
                top,
                bottom: top + row_height,
                keys: row,
            });
        }
        Self::new(out)
    }

    /// A named standard phone layout ("qwerty", "qwertz", "azerty", "dvorak",
    /// "colemak").
    pub fn named(name: &str, width: f32, row_height: f32) -> Option<Self> {
        let rows: [&[u8]; 3] = match name {
            "qwerty" | "us" | "it" | "es" => [b"qwertyuiop", b"asdfghjkl", b"zxcvbnm"],
            "qwertz" | "de" => [b"qwertzuiop", b"asdfghjkl", b"yxcvbnm"],
            "azerty" | "fr" => [b"azertyuiop", b"qsdfghjklm", b"wxcvbn"],
            "dvorak" => [b"pyfgcrl", b"aoeuidhtns", b"qjkxbmwvz"],
            "colemak" => [b"qwfpgjluy", b"arstdhneio", b"zxcvbkm"],
            _ => return None,
        };
        Some(Self::from_rows(&rows, width, row_height))
    }

    /// Maps an XKB `(layout, variant)` pair to its mobile letters geometry,
    /// matching `osk_layouts.dart`. Falls back to US QWERTY for layouts not
    /// explicitly covered here.
    pub fn for_xkb(layout: &str, variant: &str, width: f32, row_height: f32) -> Self {
        let name = match (layout, variant) {
            ("us", v) if v.starts_with("dvorak") => "dvorak",
            ("us", v) if v.starts_with("colemak") => "colemak",
            ("fr" | "be", _) => "azerty",
            ("cz" | "sk", "qwerty") => "qwerty",
            ("de" | "at" | "ch" | "cz" | "sk" | "hu" | "hr" | "ba" | "si", _) => "qwertz",
            _ => "qwerty",
        };
        Self::named(name, width, row_height).unwrap_or_else(|| Self::phone(width, row_height))
    }

    pub fn pitch(&self) -> f32 {
        self.pitch
    }

    pub fn row_pitch(&self) -> f32 {
        self.row_pitch
    }

    /// Center of the top row's first letter key, the origin of `ShellOskSwipe`
    /// coordinates.
    pub fn origin(&self) -> Point {
        self.rows
            .first()
            .and_then(|row| {
                let y = (row.top + row.bottom) / 2.0;
                row.keys
                    .iter()
                    .find(|key| key.byte.is_some())
                    .map(|key| Point::new((key.left + key.right) / 2.0, y))
            })
            .unwrap_or(Point::new(0.0, 0.0))
    }

    /// Number of letter keys in the top row.
    pub fn top_cols(&self) -> usize {
        self.rows
            .first()
            .map_or(10, |row| row.keys.iter().filter(|k| k.byte.is_some()).count())
            .max(1)
    }

    pub fn row_count(&self) -> usize {
        self.rows.len().max(1)
    }

    /// Converts a swipe coordinate (`x` in key pitches right of origin, `y` in
    /// row pitches below origin) into canonical `[0, 1] x [0, 1]` keyboard
    /// coordinates.
    pub fn normalize_swipe(&self, swipe_x: f32, swipe_y: f32) -> (f32, f32) {
        let cols = self.top_cols() as f32;
        let rows = self.row_count() as f32;
        ((swipe_x + 0.5) / cols, (swipe_y + 0.5) / rows)
    }

    /// Converts a layout point in pixels to swipe coordinates (pitches from
    /// origin).
    pub fn to_swipe_coords(&self, point: Point) -> (f32, f32) {
        let origin = self.origin();
        (
            (point.x - origin.x) / self.pitch,
            (point.y - origin.y) / self.row_pitch,
        )
    }

    /// All letter keys and their normalized `[0, 1] x [0, 1]` centers, sorted
    /// by key byte.
    pub fn normalized_keys(&self) -> Vec<(u8, f32, f32)> {
        let mut keys = Vec::new();
        for (byte, center) in self.centers.iter().enumerate() {
            if let Some(point) = center {
                let (sx, sy) = self.to_swipe_coords(*point);
                let (u, v) = self.normalize_swipe(sx, sy);
                keys.push((byte as u8, u, v));
            }
        }
        keys
    }

    pub fn center(&self, byte: u8) -> Option<Point> {
        self.centers.get(usize::from(byte)).copied().flatten()
    }

    /// Where a touch landed that a keyboard reports as `dx` letter pitches
    /// right and `dy` row pitches down from the center of the key `byte`.
    pub fn touch_at(&self, byte: u8, dx: f32, dy: f32) -> Option<Point> {
        let center = self.center(byte)?;
        Some(Point::new(
            center.x + dx * self.pitch,
            center.y + dy * self.row_pitch,
        ))
    }

    /// The key under `point` with square hit boxes. `Some(None)` is a key
    /// that types no letter; `None` is outside every row.
    pub fn key_at(&self, point: Point) -> Option<Option<u8>> {
        let count = self.rows.len();
        let row = self.rows.iter().enumerate().find(|(index, row)| {
            let above = if *index == 0 {
                f32::NEG_INFINITY
            } else {
                (self.rows[index - 1].bottom + row.top) / 2.0
            };
            let below = if index + 1 == count {
                f32::INFINITY
            } else {
                (row.bottom + self.rows[index + 1].top) / 2.0
            };
            point.y >= above && point.y < below
        })?;
        let keys = &row.1.keys;
        let index = keys
            .iter()
            .position(|key| point.x < key.right)
            .map(|index| {
                // Between two keys the nearer edge wins.
                if index > 0 && point.x < keys[index].left {
                    let previous = keys[index - 1].right;
                    if point.x - previous < keys[index].left - point.x {
                        return index - 1;
                    }
                }
                index
            })
            .unwrap_or(keys.len() - 1);
        Some(keys[index].byte)
    }

    /// Bottom edge of the letter rows; the space row starts below it.
    pub fn letters_bottom(&self) -> f32 {
        self.rows.last().map_or(0.0, |row| row.bottom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn square_hit_boxes_cover_gaps_and_insets() {
        let layout = KeyboardLayout::phone(632.0, 78.0);
        let q = layout.center(b'q').unwrap();
        let w = layout.center(b'w').unwrap();
        // Just left of the q/w midpoint is q, just right is w.
        let middle = (q.x + w.x) / 2.0;
        assert_eq!(
            layout.key_at(Point::new(middle - 0.5, q.y)),
            Some(Some(b'q'))
        );
        assert_eq!(
            layout.key_at(Point::new(middle + 0.5, q.y)),
            Some(Some(b'w'))
        );
        // The second row's side inset belongs to a.
        let a = layout.center(b'a').unwrap();
        assert_eq!(layout.key_at(Point::new(1.0, a.y)), Some(Some(b'a')));
        // Shift types no letter.
        let z = layout.center(b'z').unwrap();
        assert_eq!(layout.key_at(Point::new(5.0, z.y)), Some(None));
        assert!((layout.pitch() - (w.x - q.x)).abs() < 0.01);
    }
}
