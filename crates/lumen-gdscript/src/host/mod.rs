//! Godot's math value types (`Vector2` ... `Projection`, `Color`) as host-provided `lumen_bind`
//! classes. They are not part of the language: the CLI and the test harness install them, as a
//! Godot engine would provide them. The declarations use only neutral `lumen_bind` types, so any
//! Lumen host can expose them; each is a boxed object with copy-on-write in GDScript (the
//! `copy` protocol), where Godot stores them inline in the Variant.

pub(crate) mod math;
pub(crate) mod shape_table;

use crate::runtime::Runtime;

/// Register every value class as a global class of `rt`.
pub fn install(rt: &mut Runtime) {
    let _ = crate::bind::install_classes::<math::vector2::Module>(rt);
    let _ = crate::bind::install_classes::<math::vector2i::Module>(rt);
    let _ = crate::bind::install_classes::<math::vector3::Module>(rt);
    let _ = crate::bind::install_classes::<math::vector3i::Module>(rt);
    let _ = crate::bind::install_classes::<math::vector4::Module>(rt);
    let _ = crate::bind::install_classes::<math::vector4i::Module>(rt);
    let _ = crate::bind::install_classes::<math::shapes::Module>(rt);
}
