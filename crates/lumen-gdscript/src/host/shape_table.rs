//! The compound math types as data: their fields, default values and print forms. The
//! dynamic tier builds them from this table; the hosted classes in `math.rs` implement the
//! same types natively.

pub enum Kind {
    Num,
    /// A field that is itself a value type, by name.
    Of(&'static str),
}

pub struct Field {
    pub name: &'static str,
    pub kind: Kind,
    /// The components of the default, or none for the default of the field's own type.
    pub default: &'static [f64],
}

pub struct Shape {
    pub name: &'static str,
    pub names: &'static [&'static str],
    pub fields: &'static [Field],
    /// A positional `{}` template; `{:g}` prints a number without a trailing `.0`.
    pub template: &'static str,
    /// The field path each placeholder takes.
    pub args: &'static [&'static [&'static str]],
    /// The components the constructor also takes instead of the fields.
    pub parts: &'static [&'static [&'static str]],
}

macro_rules! shape {
    ($m:ident, $name:literal, [$($f:literal : $kind:expr, $def:expr);+ $(;)?], $tpl:literal, [$([$($p:literal),+]),+ $(,)?] $(, [$([$($q:literal),+]),+])?) => {
        pub mod $m {
            use super::*;
            pub const NAMES: &[&str] = &[$($f),+];
            pub const SHAPE: Shape = Shape {
                name: $name,
                names: NAMES,
                fields: &[$(Field { name: $f, kind: $kind, default: $def }),+],
                template: $tpl,
                args: &[$(&[$($p),+]),+],
                parts: &[$($(&[$($q),+]),+)?],
            };
        }
    };
}

shape!(color, "Color", ["r": Kind::Num, &[0.0]; "g": Kind::Num, &[0.0]; "b": Kind::Num, &[0.0]; "a": Kind::Num, &[1.0]],
    "({}, {}, {}, {})", [["r"], ["g"], ["b"], ["a"]]);
shape!(rect2, "Rect2", ["position": Kind::Of("Vector2"), &[]; "size": Kind::Of("Vector2"), &[]],
    "[P: {}, S: {}]", [["position"], ["size"]], [["position", "x"], ["position", "y"], ["size", "x"], ["size", "y"]]);
shape!(rect2i, "Rect2i", ["position": Kind::Of("Vector2i"), &[]; "size": Kind::Of("Vector2i"), &[]],
    "[P: {}, S: {}]", [["position"], ["size"]], [["position", "x"], ["position", "y"], ["size", "x"], ["size", "y"]]);
shape!(plane, "Plane", ["normal": Kind::Of("Vector3"), &[]; "d": Kind::Num, &[0.0]],
    "[N: {}, D: {:g}]", [["normal"], ["d"]], [["normal", "x"], ["normal", "y"], ["normal", "z"], ["d"]]);
shape!(quaternion, "Quaternion", ["x": Kind::Num, &[0.0]; "y": Kind::Num, &[0.0]; "z": Kind::Num, &[0.0]; "w": Kind::Num, &[1.0]],
    "({:g}, {:g}, {:g}, {:g})", [["x"], ["y"], ["z"], ["w"]]);
shape!(aabb, "AABB", ["position": Kind::Of("Vector3"), &[]; "size": Kind::Of("Vector3"), &[]],
    "[P: {}, S: {}]", [["position"], ["size"]]);
shape!(basis, "Basis", ["x": Kind::Of("Vector3"), &[1.0, 0.0, 0.0]; "y": Kind::Of("Vector3"), &[0.0, 1.0, 0.0]; "z": Kind::Of("Vector3"), &[0.0, 0.0, 1.0]],
    "[X: {}, Y: {}, Z: {}]", [["x"], ["y"], ["z"]]);
shape!(transform2d, "Transform2D", ["x": Kind::Of("Vector2"), &[1.0, 0.0]; "y": Kind::Of("Vector2"), &[0.0, 1.0]; "origin": Kind::Of("Vector2"), &[]],
    "[X: {}, Y: {}, O: {}]", [["x"], ["y"], ["origin"]]);
shape!(transform3d, "Transform3D", ["basis": Kind::Of("Basis"), &[]; "origin": Kind::Of("Vector3"), &[]],
    "[X: {}, Y: {}, Z: {}, O: {}]", [["basis", "x"], ["basis", "y"], ["basis", "z"], ["origin"]], [["basis", "x"], ["basis", "y"], ["basis", "z"], ["origin"]]);
shape!(projection, "Projection", ["x": Kind::Of("Vector4"), &[1.0, 0.0, 0.0, 0.0]; "y": Kind::Of("Vector4"), &[0.0, 1.0, 0.0, 0.0]; "z": Kind::Of("Vector4"), &[0.0, 0.0, 1.0, 0.0]; "w": Kind::Of("Vector4"), &[0.0, 0.0, 0.0, 1.0]],
    "[X: {}, Y: {}, Z: {}, W: {}]", [["x"], ["y"], ["z"], ["w"]]);

/// Color names by their normalized spelling (lowercase, no space, `_` or `-`), with the
/// spellings that share a value.
pub const RED: [f64; 4] = [1.0, 0.0, 0.0, 1.0];
pub const GREEN: [f64; 4] = [0.0, 1.0, 0.0, 1.0];
pub const BLUE: [f64; 4] = [0.0, 0.0, 1.0, 1.0];
pub const WHITE: [f64; 4] = [1.0, 1.0, 1.0, 1.0];
pub const BLACK: [f64; 4] = [0.0, 0.0, 0.0, 1.0];
pub const YELLOW: [f64; 4] = [1.0, 1.0, 0.0, 1.0];
pub const CYAN: [f64; 4] = [0.0, 1.0, 1.0, 1.0];
pub const MAGENTA: [f64; 4] = [1.0, 0.0, 1.0, 1.0];
pub const GRAY: [f64; 4] = [0.745098, 0.745098, 0.745098, 1.0];
pub const TRANSPARENT: [f64; 4] = [1.0, 1.0, 1.0, 0.0];

pub const NAMED_COLORS: &[(&[&str], [f64; 4])] = &[
    (&["red"], RED),
    (&["green"], GREEN),
    (&["blue"], BLUE),
    (&["white"], WHITE),
    (&["black"], BLACK),
    (&["yellow"], YELLOW),
    (&["cyan", "aqua"], CYAN),
    (&["magenta", "fuchsia"], MAGENTA),
    (&["gray"], GRAY),
    (&["transparent"], TRANSPARENT),
];

/// The color constants a script reads as `Color.NAME`.
pub const COLOR_CONSTANTS: &[&str] = &["RED", "GREEN", "BLUE", "WHITE", "BLACK", "YELLOW", "TRANSPARENT"];

/// Constants that equal the type's default value.
pub fn identity_constants(name: &str) -> &'static [&'static str] {
    match name {
        "Quaternion" | "Basis" | "Transform2D" | "Transform3D" | "Projection" => &["IDENTITY"],
        _ => &[],
    }
}

pub fn named_color(normalized: &str) -> Option<[f64; 4]> {
    NAMED_COLORS.iter().find(|(names, _)| names.contains(&normalized)).map(|(_, rgba)| *rgba)
}

/// One placeholder value of a print form.
pub enum Part {
    Real(f64),
    Text(String),
}

impl Shape {
    /// The print form, with `field` giving the value at each placeholder's path.
    pub fn render(&self, field: &dyn Fn(&[&str]) -> Part) -> String {
        let mut out = String::new();
        let mut rest = self.template;
        let mut next = 0;
        while let Some(at) = rest.find('{') {
            out.push_str(&rest[..at]);
            let end = rest[at..].find('}').map_or(rest.len(), |e| at + e + 1);
            let short = &rest[at..end] == "{:g}";
            match self.args.get(next).map(|p| field(p)) {
                Some(Part::Real(x)) if short => {
                    let s = crate::ops::fmt_float(x);
                    out.push_str(s.strip_suffix(".0").unwrap_or(&s));
                }
                Some(Part::Real(x)) => out.push_str(&crate::ops::fmt_float(x)),
                Some(Part::Text(s)) => out.push_str(&s),
                None => {}
            }
            next += 1;
            rest = &rest[end..];
        }
        out.push_str(rest);
        out
    }
}
