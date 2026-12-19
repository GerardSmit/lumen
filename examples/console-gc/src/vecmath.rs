//! `vecmath`: vectors as records, for compiled programs of every language. A `Vec3` argument is
//! any record with numeric `x`, `y` and `z`; a `Vec3` result is a new one.

#[lumen_bind::module(name = "vecmath")]
pub mod vecmath {
    /// A point or direction in space.
    #[record]
    pub struct Vec3 {
        pub x: f64,
        pub y: f64,
        pub z: f64,
    }

    #[op]
    pub fn vec3(x: f64, y: f64, z: f64) -> Vec3 {
        Vec3 { x, y, z }
    }

    #[op]
    pub fn add(a: Vec3, b: Vec3) -> Vec3 {
        Vec3 { x: a.x + b.x, y: a.y + b.y, z: a.z + b.z }
    }

    #[op]
    pub fn sub(a: Vec3, b: Vec3) -> Vec3 {
        Vec3 { x: a.x - b.x, y: a.y - b.y, z: a.z - b.z }
    }

    #[op]
    pub fn scale(a: Vec3, k: f64) -> Vec3 {
        Vec3 { x: a.x * k, y: a.y * k, z: a.z * k }
    }

    #[op]
    pub fn dot(a: Vec3, b: Vec3) -> f64 {
        a.x * b.x + a.y * b.y + a.z * b.z
    }

    #[op]
    pub fn cross(a: Vec3, b: Vec3) -> Vec3 {
        Vec3 { x: a.y * b.z - a.z * b.y, y: a.z * b.x - a.x * b.z, z: a.x * b.y - a.y * b.x }
    }

    #[op]
    pub fn length(a: Vec3) -> f64 {
        libm::sqrt(a.x * a.x + a.y * a.y + a.z * a.z)
    }

    #[op]
    pub fn normalize(a: Vec3) -> Vec3 {
        let n = libm::sqrt(a.x * a.x + a.y * a.y + a.z * a.z);
        if n == 0.0 { return a; }
        Vec3 { x: a.x / n, y: a.y / n, z: a.z / n }
    }
}
