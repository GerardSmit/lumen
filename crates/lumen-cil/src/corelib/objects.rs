//! Natives of the object model: the parts of `System.Object`, `System.String`, `System.Array`,
//! `System.Type` and `System.ValueType` whose managed bodies need runtime support (type objects,
//! identity hash codes, the string and array layouts). They run on the layouts of `heap.rs`, so
//! the rest of CoreLib's managed code can use them unchanged.
//!
//! [`lookup`] is the table for non-virtual and static methods (what call sites and CoreLib IL
//! reach by name); [`replacement`] is for virtual methods, which are only reached through a
//! vtable and so must not be bound at the call site.

use crate::heap::NativeEntry;
use crate::objects::{chars_of, obj_of};
use crate::runtime::{RtExc, Runtime};
use crate::types::method_table::Shape;
use crate::types::TypeKind;
use crate::value::Value;

type R = Result<Value, Value>;

fn str_arg(rt: &mut Runtime, v: &Value) -> Result<Vec<u16>, Value> {
    match chars_of(v) {
        Some(c) => Ok(c.to_vec()),
        None => rt.null_ref(),
    }
}

fn addr_arg(v: &Value) -> usize {
    match v {
        Value::Ptr(p) => *p,
        other => other.as_integer().unwrap_or(0) as usize,
    }
}

fn int_arg(v: &Value) -> i64 {
    v.as_integer().unwrap_or(0)
}

fn concat(rt: &mut Runtime, parts: &[Value]) -> R {
    let mut out: Vec<u16> = Vec::new();
    for p in parts {
        if let Some(c) = chars_of(p) {
            out.extend_from_slice(c);
        }
    }
    rt.new_string_u16(&out)
}

fn substring(rt: &mut Runtime, s: &Value, start: i64, len: Option<i64>) -> R {
    let c = str_arg(rt, s)?;
    let n = c.len() as i64;
    let len = len.unwrap_or(n - start);
    if start < 0 || len < 0 || start > n || start + len > n {
        let (param, msg) = if start < 0 {
            ("startIndex", "StartIndex cannot be less than zero.")
        } else if start > n {
            ("startIndex", "startIndex cannot be larger than length of string.")
        } else {
            ("length", "Index and length must refer to a location within the string.")
        };
        return Err(arg_error(rt, "System.ArgumentOutOfRangeException", &format!("{msg} (Parameter '{param}')")));
    }
    if start == 0 && len == n {
        return Ok(s.clone());
    }
    rt.new_string_u16(&c[start as usize..(start + len) as usize])
}

fn bool_(b: bool) -> R {
    Ok(Value::bool(b))
}

fn str_eq(a: &Value, b: &Value) -> bool {
    match (chars_of(a), chars_of(b)) {
        (Some(x), Some(y)) => x == y,
        (None, None) => a.is_null() && b.is_null(),
        _ => false,
    }
}

fn array_obj<'a>(rt: &mut Runtime, v: &'a Value) -> Result<&'a crate::heap::Obj, Value> {
    match obj_of(v).filter(|o| o.is_managed()) {
        Some(o) => Ok(o),
        None => Err(rt.exc(RtExc::NullReference)),
    }
}

pub(crate) fn md_dim(o: &crate::heap::Obj, dim: usize) -> Option<(u32, i32)> {
    let rank = o.method_table().rank as usize;
    if dim >= rank {
        return None;
    }
    // SAFETY: a multi-dimensional array stores `rank` lengths then `rank` lower bounds at +16.
    unsafe {
        let h = (o.ref_addr() + 16) as *const u32;
        Some((*h.add(dim), *(h.add(rank + dim) as *const i32)))
    }
}

fn type_name_of(rt: &mut Runtime, t: &Value) -> Result<crate::types::TypeId, Value> {
    match rt.type_of_type_object(t) {
        Some(t) => Ok(t),
        None => rt.bad_program("not a runtime type"),
    }
}

/// The name CoreCLR reports for `t`: ``Namespace.List`1`` for a generic type, the same with the
/// type arguments in brackets for an instantiation (`with_args`, as `ToString` prints them).
pub(crate) fn clr_name(rt: &Runtime, t: crate::types::TypeId, with_args: bool) -> String {
    clr_name_in(rt, t, with_args, false)
}

/// `Type.FullName`: the arguments of an instantiation are bracketed and assembly-qualified.
fn clr_full_name(rt: &Runtime, t: crate::types::TypeId) -> String {
    clr_name_in(rt, t, true, true)
}

fn clr_name_in(rt: &Runtime, t: crate::types::TypeId, with_args: bool, qualified: bool) -> String {
    let d = rt.ts.ty(t);
    if let Some(def) = d.generic_def {
        let mut s = rt.ts.ty(def).name.to_string();
        if with_args {
            let args: Vec<String> = d
                .generic_args
                .iter()
                .map(|&a| {
                    let n = clr_name_in(rt, a, true, qualified);
                    if qualified {
                        format!("[{n}, {}]", assembly_of(rt, a))
                    } else {
                        n
                    }
                })
                .collect();
            s = format!("{s}[{}]", args.join(","));
        }
        return s;
    }
    if with_args && d.generic_params > 0 {
        let names: Vec<String> = rt.ts.generic_param_infos(t).iter().map(|p| p.name.to_string()).collect();
        return format!("{}[{}]", d.name, names.join(","));
    }
    match (d.kind, d.element) {
        (TypeKind::SzArray, Some(e)) => format!("{}[]", clr_name_in(rt, e, with_args, qualified)),
        (TypeKind::Array { rank }, Some(e)) => format!("{}[{}]", clr_name_in(rt, e, with_args, qualified), ",".repeat(rank.saturating_sub(1) as usize)),
        (TypeKind::ByRef, Some(e)) => format!("{}&", clr_name_in(rt, e, with_args, qualified)),
        (TypeKind::Pointer, Some(e)) => format!("{}*", clr_name_in(rt, e, with_args, qualified)),
        _ => d.name.to_string(),
    }
}

/// The display name of the assembly that declares `t` (an array's or instantiation's element or
/// definition).
fn assembly_of(rt: &Runtime, t: crate::types::TypeId) -> String {
    let mut cur = t;
    while let Some(e) = rt.ts.ty(cur).element {
        cur = e;
    }
    let d = rt.ts.ty(cur);
    match d.generic_def.map_or(d.def, |g| rt.ts.ty(g).def) {
        Some(def) => rt.ts.universe.get(def.asm).display_name(),
        None => String::new(),
    }
}

/// The part of a full name after the namespace and any enclosing type; a bracketed argument
/// list or array suffix stays with it.
pub(crate) fn simple_name(full: &str) -> &str {
    let head_end = full.find('[').unwrap_or(full.len());
    let start = full[..head_end].rfind(['.', '+']).map_or(0, |i| i + 1);
    &full[start..]
}

/// The natives for non-virtual and static members.
pub fn lookup(key: &str) -> Option<NativeEntry> {
    Some(match key {
        "System.Array::Clear(?)" | "System.Array::Clear(?,i4,i4)" => array_clear,
        "System.Array::Copy(?,?,i4)" | "System.Array::Copy(?,?,i8)" => |rt, a| array_copy(rt, &a[0], 0, &a[1], 0, &a[2]),
        "System.Array::Copy(?,i4,?,i4,i4)" | "System.Array::Copy(?,i8,?,i8,i8)" => |rt, a| array_copy(rt, &a[0], int_arg(&a[1]), &a[2], int_arg(&a[3]), &a[4]),
        "System.String::get_Length()" => |_, a| Ok(Value::i4(obj_of(&a[0]).map_or(0, |o| o.len()) as i32)),
        "System.String::get_Chars(i4)" => |rt, a| {
            let c = str_arg(rt, &a[0])?;
            match c.get(int_arg(&a[1]) as usize).filter(|_| int_arg(&a[1]) >= 0) {
                Some(&ch) => Ok(Value::i4(ch as i32)),
                None => Err(rt.exc(RtExc::IndexOutOfRange)),
            }
        },
        "System.String::FastAllocateString(i4)" => |rt, a| rt.new_string_zeroed(int_arg(&a[0]) as usize),
        "System.String::FastAllocateString(System.Runtime.CompilerServices.MethodTable*,i)" => |rt, a| rt.new_string_zeroed(int_arg(&a[1]) as usize),
        "System.String::.ctor(char*)" => |rt, a| {
            let mut p = addr_arg(&a[0]);
            if p == 0 {
                return rt.new_string_u16(&[]);
            }
            let mut out = Vec::new();
            // SAFETY: the program passes a pointer to a zero-terminated char sequence.
            unsafe {
                loop {
                    let c = super::mem::read::<u16>(p);
                    if c == 0 {
                        break;
                    }
                    out.push(c);
                    p += 2;
                }
            }
            rt.new_string_u16(&out)
        },
        // .NET decodes `sbyte*` as UTF-8 (invalid sequences become U+FFFD).
        "System.String::.ctor(i1*)" | "System.String::.ctor(i1*,i4,i4)" => |rt, a| {
            let p = addr_arg(&a[0]);
            if p == 0 {
                return rt.new_string_u16(&[]);
            }
            let bytes: Vec<u8> = if a.len() == 3 {
                let (start, n) = (int_arg(&a[1]), int_arg(&a[2]));
                if start < 0 || n < 0 {
                    return Err(rt.exc(RtExc::Other { type_name: "System.ArgumentOutOfRangeException".into(), message: "Index was out of range. Must be non-negative and less than the size of the collection.".into() }));
                }
                // SAFETY: the program passes a buffer holding `start + n` bytes.
                (0..n as usize).map(|i| unsafe { super::mem::read::<u8>(p + start as usize + i) }).collect()
            } else {
                let mut out = Vec::new();
                // SAFETY: the program passes a pointer to a zero-terminated byte sequence.
                unsafe {
                    let mut q = p;
                    loop {
                        let b = super::mem::read::<u8>(q);
                        if b == 0 {
                            break;
                        }
                        out.push(b);
                        q += 1;
                    }
                }
                out
            };
            let chars: Vec<u16> = String::from_utf8_lossy(&bytes).encode_utf16().collect();
            rt.new_string_u16(&chars)
        },
        "System.String::.ctor(System.ReadOnlySpan`1<char>)" => |rt, a| {
            let s = addr_arg(&a[0]);
            // SAFETY: a span is a pointer then a length.
            let (p, n) = unsafe { (super::mem::read::<usize>(s), super::mem::read::<i32>(s + 8).max(0) as usize) };
            let chars: Vec<u16> = (0..n).map(|i| unsafe { super::mem::read::<u16>(p + i * 2) }).collect();
            rt.new_string_u16(&chars)
        },
        "System.String::.ctor(char[])" | "System.String::.ctor(char[],i4,i4)" => |rt, a| {
            if a[0].is_null() {
                return rt.new_string_u16(&[]);
            }
            let o = array_obj(rt, &a[0])?;
            let (base, total) = (o.ref_addr() + 16, o.len() as usize);
            let (start, n) = if a.len() == 3 { (int_arg(&a[1]) as usize, int_arg(&a[2]) as usize) } else { (0, total) };
            if start + n > total {
                return Err(rt.exc(RtExc::IndexOutOfRange));
            }
            // SAFETY: the range was checked against the array.
            let chars: Vec<u16> = (start..start + n).map(|i| unsafe { super::mem::read::<u16>(base + i * 2) }).collect();
            rt.new_string_u16(&chars)
        },
        "System.String::.ctor(char,i4)" => |rt, a| {
            let (c, n) = (int_arg(&a[0]) as u16, int_arg(&a[1]).max(0) as usize);
            rt.new_string_u16(&vec![c; n])
        },
        "System.String::Concat(string,string)" => |rt, a| concat(rt, a),
        "System.String::Concat(string,string,string)" => |rt, a| concat(rt, a),
        "System.String::Concat(string,string,string,string)" => |rt, a| concat(rt, a),
        "System.String::op_Equality(string,string)" | "System.String::Equals(string,string)" => |_, a| bool_(str_eq(&a[0], &a[1])),
        "System.String::op_Inequality(string,string)" => |_, a| bool_(!str_eq(&a[0], &a[1])),
        "System.String::Equals(string)" => |rt, a| {
            if a[0].is_null() {
                return rt.null_ref();
            }
            bool_(str_eq(&a[0], &a[1]))
        },
        "System.String::IsNullOrEmpty(string)" => |_, a| bool_(chars_of(&a[0]).map_or(true, |c| c.is_empty())),
        "System.String::Substring(i4)" => |rt, a| substring(rt, &a[0], int_arg(&a[1]), None),
        "System.String::Substring(i4,i4)" => |rt, a| substring(rt, &a[0], int_arg(&a[1]), Some(int_arg(&a[2]))),
        "System.String::Intern(string)" => |rt, a| {
            let c = str_arg(rt, &a[0])?;
            rt.intern_u16(&c)
        },
        "System.Object::GetType()" => |rt, a| {
            let Some(t) = rt.type_of_value(&a[0]) else { return rt.null_ref() };
            rt.type_object(t)
        },
        "System.Object::MemberwiseClone()" => |rt, a| rt.clone_object(&a[0]),
        "System.Runtime.CompilerServices.RuntimeHelpers::TryGetHashCode(object)" | "System.Runtime.CompilerServices.RuntimeHelpers::GetHashCode(object)" => |_, a| Ok(Value::i4(obj_of(&a[0]).map_or(0, |o| o.hash_code()))),
        "System.Array::get_Length()" => |rt, a| Ok(Value::i4(array_obj(rt, &a[0])?.len() as i32)),
        "System.Array::get_LongLength()" => |rt, a| Ok(Value::I8(array_obj(rt, &a[0])?.len() as i64)),
        "System.Array::get_Rank()" => |rt, a| {
            let o = array_obj(rt, &a[0])?;
            Ok(Value::i4(if o.method_table().shape == Shape::MdArray { o.method_table().rank as i32 } else { 1 }))
        },
        "System.Array::GetLength(i4)" => |rt, a| {
            let o = array_obj(rt, &a[0])?;
            let d = int_arg(&a[1]) as usize;
            if o.method_table().shape == Shape::SzArray {
                return if d == 0 { Ok(Value::i4(o.len() as i32)) } else { Err(rt.exc(RtExc::IndexOutOfRange)) };
            }
            match md_dim(o, d) {
                Some((n, _)) => Ok(Value::i4(n as i32)),
                None => Err(rt.exc(RtExc::IndexOutOfRange)),
            }
        },
        "System.Array::GetLowerBound(i4)" => |rt, a| {
            let o = array_obj(rt, &a[0])?;
            let d = int_arg(&a[1]) as usize;
            if o.method_table().shape == Shape::SzArray {
                return if d == 0 { Ok(Value::i4(0)) } else { Err(rt.exc(RtExc::IndexOutOfRange)) };
            }
            match md_dim(o, d) {
                Some((_, lb)) => Ok(Value::i4(lb)),
                None => Err(rt.exc(RtExc::IndexOutOfRange)),
            }
        },
        "System.Array::GetUpperBound(i4)" => |rt, a| {
            let o = array_obj(rt, &a[0])?;
            let d = int_arg(&a[1]) as usize;
            if o.method_table().shape == Shape::SzArray {
                return if d == 0 { Ok(Value::i4(o.len() as i32 - 1)) } else { Err(rt.exc(RtExc::IndexOutOfRange)) };
            }
            match md_dim(o, d) {
                Some((n, lb)) => Ok(Value::i4(lb + n as i32 - 1)),
                None => Err(rt.exc(RtExc::IndexOutOfRange)),
            }
        },
        "System.Console::WriteLine(object)" => |rt, a| {
            let s = if a[0].is_null() { String::new() } else { rt.to_string_of(&a[0])? };
            rt.write_out(&s);
            rt.write_out("\n");
            Ok(Value::Null)
        },
        "System.Console::Write(object)" => |rt, a| {
            let s = if a[0].is_null() { String::new() } else { rt.to_string_of(&a[0])? };
            rt.write_out(&s);
            Ok(Value::Null)
        },
        _ => return None,
    })
}

/// The natives that replace virtual methods of the base library.
pub fn replacement(key: &str) -> Option<NativeEntry> {
    Some(match key {
        "System.Object::ToString()" => |rt, a| {
            let Some(t) = rt.type_of_value(&a[0]) else { return rt.null_ref() };
            let name = rt.ts.ty(t).name.to_string();
            rt.new_string(&name)
        },
        "System.Object::GetHashCode()" => |_, a| Ok(Value::i4(obj_of(&a[0]).map_or(0, |o| o.hash_code()))),
        "System.ValueType::Equals(object)" => |rt, a| {
            let (Some(x), Some(y)) = (obj_of(&a[0]).filter(|o| o.is_managed()), obj_of(&a[1]).filter(|o| o.is_managed())) else {
                return bool_(false);
            };
            let _ = rt;
            if x.type_id() != y.type_id() {
                return bool_(false);
            }
            let n = x.body_size();
            // SAFETY: both bodies have `n` bytes.
            bool_(unsafe { std::slice::from_raw_parts(x.body(), n) == std::slice::from_raw_parts(y.body(), n) })
        },
        "System.ValueType::GetHashCode()" => |_, a| {
            let h = obj_of(&a[0]).filter(|o| o.is_managed()).map_or(0, |o| {
                // SAFETY: the body has `body_size` bytes.
                let b = unsafe { std::slice::from_raw_parts(o.body(), o.body_size()) };
                b.iter().fold(0x811c_9dc5u32, |h, &x| (h ^ x as u32).wrapping_mul(0x0100_0193))
            });
            Ok(Value::i4(h as i32))
        },
        "System.String::GetHashCode()" => |rt, a| {
            let c = str_arg(rt, &a[0])?;
            let h = c.iter().fold(5381u32, |h, &x| h.wrapping_mul(33) ^ x as u32);
            Ok(Value::i4(h as i32))
        },
        "System.String::Equals(object)" => |_, a| bool_(chars_of(&a[1]).is_some() && str_eq(&a[0], &a[1])),
        "System.String::ToString()" => |_, a| Ok(a[0].clone()),
        "System.RuntimeType::get_Name()" => |rt, a| {
            let t = type_name_of(rt, &a[0])?;
            let full = clr_name(rt, t, false);
            let short = simple_name(&full).to_string();
            rt.new_string(&short)
        },
        "System.RuntimeType::get_FullName()" => |rt, a| {
            let t = type_name_of(rt, &a[0])?;
            let full = clr_full_name(rt, t);
            rt.new_string(&full)
        },
        "System.RuntimeType::ToString()" => |rt, a| {
            let t = type_name_of(rt, &a[0])?;
            let full = clr_name(rt, t, true);
            rt.new_string(&full)
        },
        "System.RuntimeType::get_Namespace()" => |rt, a| {
            let t = type_name_of(rt, &a[0])?;
            let full = clr_name(rt, t, false);
            let outer = full.split('+').next().unwrap_or(&full);
            match outer.rsplit_once('.') {
                Some((ns, _)) => rt.new_string(ns),
                None => Ok(Value::Null),
            }
        },
        "System.RuntimeType::get_IsEnum()" => |rt, a| {
            let t = type_name_of(rt, &a[0])?;
            bool_(rt.ts.ty(t).kind == TypeKind::Enum)
        },
        "System.RuntimeType::get_IsValueType()" => |rt, a| {
            let t = type_name_of(rt, &a[0])?;
            bool_(rt.ts.is_value_type(t))
        },
        "System.RuntimeType::get_IsInterface()" => |rt, a| {
            let t = type_name_of(rt, &a[0])?;
            bool_(rt.ts.ty(t).kind == TypeKind::Interface)
        },
        "System.RuntimeType::get_IsArray()" => |rt, a| {
            let t = type_name_of(rt, &a[0])?;
            bool_(matches!(rt.ts.ty(t).kind, TypeKind::SzArray | TypeKind::Array { .. }))
        },
        "System.RuntimeType::get_IsClass()" => |rt, a| {
            let t = type_name_of(rt, &a[0])?;
            bool_(matches!(rt.ts.ty(t).kind, TypeKind::Class | TypeKind::Delegate | TypeKind::SzArray | TypeKind::Array { .. }))
        },
        "System.RuntimeType::get_BaseType()" => |rt, a| {
            let t = type_name_of(rt, &a[0])?;
            match rt.ts.base_of(t) {
                Some(b) => rt.type_object(b),
                None => Ok(Value::Null),
            }
        },
        "System.RuntimeType::GetElementType()" => |rt, a| {
            let t = type_name_of(rt, &a[0])?;
            match rt.ts.ty(t).element {
                Some(e) => rt.type_object(e),
                None => Ok(Value::Null),
            }
        },
        "System.RuntimeType::IsAssignableFrom(?)" => |rt, a| {
            let t = type_name_of(rt, &a[0])?;
            let Some(from) = rt.type_of_type_object(&a[1]) else { return bool_(false) };
            bool_(rt.ts.is_assignable(from, t))
        },
        "System.RuntimeType::IsInstanceOfType(object)" => |rt, a| {
            let t = type_name_of(rt, &a[0])?;
            bool_(rt.is_instance(&a[1], t))
        },
        "System.RuntimeType::Equals(object)" => |_, a| bool_(a[0].identity() == a[1].identity()),
        "System.RuntimeType::GetHashCode()" => |_, a| Ok(Value::i4(obj_of(&a[0]).map_or(0, |o| o.hash_code()))),
        _ => return None,
    })
}

fn arg_error(rt: &mut Runtime, ty: &str, message: &str) -> Value {
    rt.exc(RtExc::Other { type_name: ty.into(), message: message.into() })
}

fn array_clear(rt: &mut Runtime, args: &[Value]) -> R {
    let Some(o) = obj_of(&args[0]).filter(|o| o.is_managed()) else {
        return Err(arg_error(rt, "System.ArgumentNullException", "Value cannot be null. (Parameter 'array')"));
    };
    let mt = o.method_table();
    if !matches!(mt.shape, Shape::SzArray | Shape::MdArray) {
        return Err(arg_error(rt, "System.ArgumentException", "The object must be an array."));
    }
    let (start, count) = if args.len() == 3 {
        let lower = md_dim(o, 0).map_or(0, |(_, lower)| lower);
        (int_arg(&args[1]) - i64::from(lower), int_arg(&args[2]))
    } else {
        (0, o.len() as i64)
    };
    if start < 0 || count < 0 || start + count > o.len() as i64 {
        return Err(rt.exc(RtExc::IndexOutOfRange));
    }
    // Clear the actual backing store, including external arrays, releasing
    // references in each element before overwriting them.
    let stride = mt.component_size();
    let base = o.body() as usize + start as usize * stride;
    let refs = mt.ref_offsets();
    // SAFETY: the range is inside the array and the layout comes from its own method table.
    unsafe {
        if refs.is_empty() {
            super::mem::fill(base, 0, count as usize * stride);
        } else {
            for i in 0..count as usize {
                crate::valuetypes::zero_value(base + i * stride, stride, refs);
            }
        }
    }
    Ok(Value::Null)
}

/// `Array.Copy` of one-dimensional arrays: references moved are counted, and a copy between
/// arrays of different reference types checks each element.
fn array_copy(rt: &mut Runtime, src: &Value, src_index: i64, dst: &Value, dst_index: i64, len: &Value) -> Result<Value, Value> {
    let len = len.as_integer().unwrap_or(0);
    let (Some(so), Some(dobj)) = (obj_of(src).filter(|o| o.is_managed()), obj_of(dst).filter(|o| o.is_managed())) else {
        let which = if src.is_null() { "sourceArray" } else { "destinationArray" };
        return Err(arg_error(rt, "System.ArgumentNullException", &format!("Value cannot be null. (Parameter '{which}')")));
    };
    let (smt, dmt) = (so.method_table(), dobj.method_table());
    if !matches!(smt.shape, Shape::SzArray | Shape::MdArray) || !matches!(dmt.shape, Shape::SzArray | Shape::MdArray) {
        return Err(arg_error(rt, "System.ArgumentException", "The object must be an array."));
    }
    if smt.rank != dmt.rank {
        return Err(arg_error(rt, "System.RankException", "Source and destination arrays must have the same number of dimensions."));
    }
    if len < 0 {
        return Err(arg_error(rt, "System.ArgumentOutOfRangeException", "Non-negative number required. (Parameter 'length')"));
    }
    if src_index < 0 {
        return Err(arg_error(rt, "System.ArgumentOutOfRangeException", "Number was less than the array's lower bound in the first dimension. (Parameter 'sourceIndex')"));
    }
    if dst_index < 0 {
        return Err(arg_error(rt, "System.ArgumentOutOfRangeException", "Number was less than the array's lower bound in the first dimension. (Parameter 'destinationIndex')"));
    }
    if src_index + len > so.len() as i64 {
        return Err(arg_error(rt, "System.ArgumentException", "Source array was not long enough. Check the source index, length, and the array's lower bounds. (Parameter 'sourceArray')"));
    }
    if dst_index + len > dobj.len() as i64 {
        return Err(arg_error(rt, "System.ArgumentException", "Destination array was not long enough. Check the destination index and length, and the array's lower bounds. (Parameter 'destinationArray')"));
    }
    let (n, si, di) = (len as usize, src_index as usize, dst_index as usize);
    let (ssz, dsz) = (smt.component_size(), dmt.component_size());
    // SAFETY: the ranges were checked against both lengths.
    let (sp, dp) = unsafe { (so.body().add(si * ssz) as usize, dobj.body().add(di * dsz) as usize) };
    let (st, dt) = (so.type_id(), dobj.type_id());
    if std::ptr::eq(smt, dmt) {
        let refs = smt.ref_offsets().to_vec();
        // SAFETY: same element layout, both ranges valid.
        unsafe { crate::valuetypes::copy_elements(dp, sp, n, ssz, &refs) };
        return Ok(Value::Null);
    }
    let (es, ed) = (rt.ts.ty(st).element, rt.ts.ty(dt).element);
    let (Some(es), Some(ed)) = (es, ed) else { return rt.bad_program("Array.Copy of arrays without element types") };
    let bitwise = rt.ts.is_value_type(es) && rt.ts.is_value_type(ed) && ssz == dsz && smt.ref_offsets().is_empty() && dmt.ref_offsets().is_empty();
    if bitwise {
        // SAFETY: both ranges were checked and hold plain bytes of the same width (an enum and its underlying type).
        unsafe { crate::corelib::mem::copy(dp, sp, n * ssz) };
        return Ok(Value::Null);
    }
    if rt.ts.is_value_type(es) || rt.ts.is_value_type(ed) {
        return rt.bad_program(format!("Array.Copy between {} and {} is not supported", rt.ts.ty(st).name, rt.ts.ty(dt).name));
    }
    let checked = !rt.ts.is_assignable(es, ed);
    let forward = dp < sp || dp >= sp + n * 8;
    for k in 0..n {
        let e = if forward { k } else { n - 1 - k };
        // SAFETY: `e < n`, both ranges hold references.
        unsafe {
            let v = crate::objects::load((sp + e * 8) as *const u8, crate::types::Store::Ref);
            if checked && !v.is_null() && !rt.is_instance(&v, ed) {
                return Err(rt.exc(RtExc::ArrayTypeMismatch));
            }
            crate::objects::store((dp + e * 8) as *mut u8, crate::types::Store::Ref, &v);
        }
    }
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata::Universe;
    use crate::objects::load_elem;
    use crate::types::Store;
    use std::path::Path;

    #[test]
    fn clear_external_array_preserves_header_and_other_references() {
        let mut rt = Runtime::new(Universe::new());
        rt.ts.universe.configure_for(Path::new("app.dll"));
        if rt.ts.type_named("System", "Object").is_none() {
            return;
        }
        let item = rt.new_string("kept").unwrap();
        let arr = rt.new_object_array(&vec![item.clone(); 128]).unwrap();
        let o = obj_of(&arr).unwrap();
        assert_eq!(o.at(8) as usize, o.ref_addr() + 8);
        assert_eq!(o.at(16), o.body());
        let clear = lookup("System.Array::Clear(?,i4,i4)").unwrap();
        assert!(clear(&mut rt, &[arr.clone(), Value::i4(127), Value::i4(2)]).is_err());
        clear(&mut rt, &[arr.clone(), Value::i4(1), Value::i4(126)]).unwrap();
        assert_eq!(o.len(), 128);
        for i in 0..128 {
            // SAFETY: the array has 128 object reference slots.
            let v = unsafe { load_elem(o, Store::Ref, i) };
            assert_eq!(v.identity(), if i == 0 || i == 127 { item.identity() } else { 0 });
        }
    }
}
