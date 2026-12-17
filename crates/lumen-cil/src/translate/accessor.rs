//! Generate the IL of an extern UnsafeAccessor declaration when it is first
//! requested. The declaration's own argument and return ABI never changes.
//! The target and any casts are bound to exact descriptors, since a private
//! member in another module need not have a token in the declaring module.

mod constraints;
mod signature;
mod stub;

use cildec::{TableId, Token};

use super::{AsmId, FieldId, GenericArgs, IlBody, MethodId, Result, Runtime, SigType, TypeId, NEEDS_EXACT};
use crate::metadata::assembly::parse_method_sig;
use crate::metadata::attribute::Reader;
use crate::metadata::MethodSignature;
use crate::runtime::RtExc;
use crate::types::{MethodImpl, TypeSystem};
use crate::types::type_name::{self as names, Pattern};
pub(super) use stub::Binding;

const ATTRIBUTE: &str = "System.Runtime.CompilerServices.UnsafeAccessorAttribute";
const KIND: &str = "System.Runtime.CompilerServices.UnsafeAccessorKind";
const TYPE_ATTRIBUTE: &str = "System.Runtime.CompilerServices.UnsafeAccessorTypeAttribute";

const BAD: &str = "System.BadImageFormatException: Invalid UnsafeAccessor declaration.";
const UNSUPPORTED: &str = "System.NotSupportedException: UnsafeAccessorType cannot expose a value or a byref return as object.";
const AMBIGUOUS: &str = "System.Reflection.AmbiguousMatchException: Multiple members match the UnsafeAccessor declaration.";
const CONSTRAINTS: &str = "System.InvalidProgramException: Generic constraints on the accessor do not satisfy the target.";

/// Translation failures use strings in the image and shared generic caches.
/// Raise the corresponding exception only on entry into the failing method.
pub(crate) fn managed_error(error: &str) -> Option<RtExc> {
    let (name, message) = error.split_once(": ")?;
    match name {
        "System.TypeLoadException" | "System.BadImageFormatException" |
        "System.ArgumentException" | "System.InvalidOperationException" |
        "System.MissingMethodException" | "System.MissingFieldException" |
        "System.Reflection.AmbiguousMatchException" | "System.NotSupportedException" |
        "System.InvalidProgramException" | "System.IO.FileNotFoundException" | "System.IO.FileLoadException" => {
            Some(RtExc::Other { type_name: name.into(), message: message.into() })
        }
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Constructor,
    Method,
    StaticMethod,
    Field,
    StaticField,
}

impl Kind {
    fn is_static(self) -> bool {
        matches!(self, Self::StaticMethod | Self::StaticField)
    }

    fn is_field(self) -> bool {
        matches!(self, Self::Field | Self::StaticField)
    }
}

/// A same-named definition in the application must not opt in. In particular
/// the normal loader's last-resort CoreLib search for an arbitrary missing
/// TypeRef is too permissive for a well-known attribute. Only accept that
/// fallback for the framework facades used by trimmed applications.
fn core_type(ts: &mut TypeSystem, asm: AsmId, token: Token, wanted: &str) -> Result<bool> {
    if ts.token_type_name(asm, token).as_deref() != Some(wanted) {
        return Ok(false);
    }
    let core = ts.corelib_asm()?;
    if token.table() == Some(TableId::TypeDef) {
        return Ok(asm == core);
    }
    if token.table() != Some(TableId::TypeRef) {
        return Ok(false);
    }
    let module = ts.universe.get(asm);
    let info = module.type_ref(token.rid())?;
    if info.scope.table() != Some(TableId::AssemblyRef) {
        return Ok(false);
    }
    let Some(name) = module.assembly_ref_name(info.scope.rid()) else { return Ok(false) };
    let Some(target) = ts.universe.assembly_ref(asm, info.scope.rid()) else { return Ok(false) };
    let def = if matches!(name, "System.Runtime" | "mscorlib" | "netstandard") {
        ts.universe.find_in(target, info.namespace, info.name)
    } else if ts.universe.get(target).name.eq_ignore_ascii_case(name) {
        ts.universe.find_exact(target, info.namespace, info.name)
    } else {
        None
    };
    Ok(def.is_some_and(|d| d.asm == core && ts.universe.get(core).full_type_name(d.rid) == wanted))
}

fn attribute(ts: &mut TypeSystem, asm: AsmId, parent: Token, wanted: &'static str) -> Result<Option<Vec<u8>>> {
    let module = ts.universe.get(asm).clone();
    let mut found = None;
    for (ctor, blob) in module.attribute_blobs(parent) {
        let Some(token) = module.attribute_type(ctor) else { continue };
        if !core_type(ts, asm, token, wanted)? {
            continue;
        }
        let (name, sig) = match ctor.table() {
            Some(TableId::MethodDef) => (module.method_name(ctor.rid()), module.method_sig(ctor.rid())?),
            Some(TableId::MemberRef) => {
                let info = module.member_ref(ctor.rid())?;
                (info.name, parse_method_sig(info.sig)?)
            }
            _ => return Err(BAD.into()),
        };
        let param = match &sig.params[..] {
            [SigType::ValueType(t)] if wanted == ATTRIBUTE => core_type(ts, asm, *t, KIND)?,
            [SigType::String] if wanted == TYPE_ATTRIBUTE => true,
            _ => false,
        };
        if found.is_some() || !param || name != ".ctor" || !sig.has_this || sig.vararg || sig.unmanaged
            || sig.generic_arity != 0 || sig.returns_value()
        {
            return Err(BAD.into());
        }
        found = Some(blob);
    }
    Ok(found)
}

fn parse<'a>(blob: &'a [u8], fallback: &'static str) -> Option<(Kind, &'a str)> {
    let mut reader = Reader::new(blob)?;
    let kind = match reader.u32()? {
        0 => Kind::Constructor,
        1 => Kind::Method,
        2 => Kind::StaticMethod,
        3 => Kind::Field,
        4 => Kind::StaticField,
        _ => return None,
    };
    let name = match reader.u16()? {
        0 if kind == Kind::Constructor => "",
        0 => fallback,
        1 => {
            let property = reader.named()?;
            if property.field || property.tag != 0x0e || property.name != "Name" {
                return None;
            }
            reader.string()?.unwrap_or("")
        }
        _ => return None,
    };
    (reader.is_empty() && (kind != Kind::Constructor || name.is_empty())).then_some((kind, name))
}

#[derive(Clone, Copy)]
struct Check {
    ty: TypeId,
    byref: bool,
    input_only: bool,
}

struct Declaration<'a> {
    kind: Kind,
    name: &'a str,
    sig: MethodSignature<Pattern>,
    checks: Vec<Option<Check>>,
    method: MethodId,
    owner: TypeId,
}

impl<'a> Declaration<'a> {
    fn read(ts: &mut TypeSystem, method: MethodId, args: &GenericArgs, blob: &'a [u8]) -> Result<Self> {
        let md = ts.method(method);
        let (asm, rid, sig) = (md.asm, md.rid, md.sig().clone());
        if !md.is_static() || sig.has_this || md.check_sig().is_err() || sig.unmanaged
            || sig.generic_arity as usize != args.method.len()
        {
            return Err(BAD.into());
        }
        let (kind, name) = parse(blob, md.name).ok_or(BAD)?;
        let mut signature = sig.try_map_types(|ty| Pattern::from_sig(ts, asm, ty))?;
        let mut checks = vec![None; sig.params.len()];
        for (seq, attrs, param) in ts.universe.get(asm).param_rows(rid) {
            let Some(data) = attribute(ts, asm, Token::new(TableId::Param, param), TYPE_ATTRIBUTE)? else { continue };
            let mut reader = Reader::new(&data).ok_or(BAD)?;
            let text = reader.string().ok_or(BAD)?.ok_or("System.InvalidProgramException: UnsafeAccessorType needs a type name.")?;
            if reader.u16() != Some(0) || !reader.is_empty() {
                return Err(BAD.into());
            }
            let translated = names::resolve(ts, asm, args, text)?;
            let actual = translated.close(ts, args)?;
            if ts.is_value_type(actual) {
                return Err(UNSUPPORTED.into());
            }
            let target = match seq {
                0 => &mut signature.ret,
                _ => signature.params.get_mut(usize::from(seq - 1)).ok_or(BAD)?,
            };
            if seq == 0 && matches!(target, Pattern::ByRef(_)) {
                return Err(UNSUPPORTED.into());
            }
            // Compare the resolved CoreLib handles, as in CoreCLR's
            // UpdateDeclarationSigWithTypes. A TypeRef to System.Object is
            // equivalent to ELEMENT_TYPE_OBJECT, but an open !0 which happens
            // to be object at this call site is not an opaque declaration.
            let object = Pattern::Named(ts.known_type("System.Object")?);
            let check = match (&translated, &*target) {
                (Pattern::ByRef(ty), Pattern::ByRef(original)) if **original == object => {
                    let ty = ty.close(ts, args)?;
                    if !ts.is_ref_type(ty) {
                        return Err(UNSUPPORTED.into());
                    }
                    Some(Check { ty, byref: true, input_only: attrs & 1 != 0 })
                }
                (Pattern::Pointer(_), Pattern::Pointer(original))
                    if **original == Pattern::Named(ts.known_type("System.Void")?) => None,
                (_, original) if *original == object && ts.is_ref_type(actual) => {
                    Some(Check { ty: actual, byref: false, input_only: false })
                }
                _ => return Err(BAD.into()),
            };
            *target = translated;
            if seq != 0 {
                checks[usize::from(seq - 1)] = check;
            }
        }
        let receiver = match kind {
            Kind::Constructor => {
                if !sig.returns_value() || matches!(signature.ret, Pattern::ByRef(_)) {
                    return Err(BAD.into());
                }
                &signature.ret
            }
            _ => signature.params.first().ok_or(BAD)?,
        };
        if kind.is_field() && (signature.params.len() != 1 || !matches!(signature.ret, Pattern::ByRef(_))) {
            return Err(BAD.into());
        }
        let (receiver, byref) = match receiver {
            Pattern::ByRef(inner) => (&**inner, true),
            other => (other, false),
        };
        if matches!(receiver, Pattern::Var(..) | Pattern::ByRef(_) | Pattern::Pointer(_) | Pattern::Function(_)) {
            return Err(BAD.into());
        }
        let owner = receiver.close(ts, args)?;
        if matches!(kind, Kind::Method | Kind::Field) && ts.is_value_type(owner) && !byref {
            return Err(BAD.into());
        }
        if ts.ty(owner).generic_params != 0 && ts.ty(owner).generic_def.is_none() {
            return Err(BAD.into());
        }
        let name = if kind == Kind::Constructor { ".ctor" } else { name };
        Ok(Self { kind, name, sig: signature, checks, method, owner })
    }

    fn field(&self, ts: &mut TypeSystem, args: &GenericArgs) -> Result<FieldId> {
        let Pattern::ByRef(expected) = &self.sig.ret else { return Err(BAD.into()) };
        for f in ts.ty(self.owner).fields.clone() {
            let field = ts.field(f);
            if field.is_static() != self.kind.is_static() || field.is_literal() || &*field.name != self.name {
                continue;
            }
            // Compare the open declaration to the FieldDef, but take the
            // actual address on the closed type, including its own statics.
            let (asm, rid, actual) = (field.asm, field.rid, field.ty.clone());
            let declared = ts.universe.get(asm).field_type(rid)?;
            if Pattern::from_sig(ts, asm, &declared)? == **expected &&
                ts.type_of_sig_in(asm, &actual, &GenericArgs::default())? == expected.close(ts, args)?
            {
                return Ok(f);
            }
        }
        Err(format!("System.MissingFieldException: Field not found: '{}.{}'.", ts.ty(self.owner).name, self.name))
    }

    fn method(&self, ts: &mut TypeSystem, args: &GenericArgs) -> Result<MethodId> {
        let construct = self.kind == Kind::Constructor;
        let params = &self.sig.params[usize::from(!construct)..];
        let mut candidates = Vec::new();
        for m in ts.ty(self.owner).methods.clone() {
            let md = ts.method(m);
            if md.name != self.name || md.is_static() != self.kind.is_static() {
                continue;
            }
            let (asm, rid) = (md.asm, md.rid);
            let sig = ts.universe.get(asm).method_sig(rid)?;
            if sig.params.len() != params.len() || sig.generic_arity != self.sig.generic_arity
                || sig.vararg != self.sig.vararg || sig.unmanaged != self.sig.unmanaged
                || sig.has_this == self.kind.is_static()
            {
                continue;
            }
            if construct {
                if sig.returns_value() {
                    continue;
                }
            } else if Pattern::from_sig(ts, asm, &sig.ret)? != self.sig.ret {
                continue;
            }
            let mut matches = true;
            for (p, target) in params.iter().zip(&sig.params) {
                if *p != Pattern::from_sig(ts, asm, target)? {
                    matches = false;
                    break;
                }
            }
            if matches {
                candidates.push(m);
            }
        }
        let target = match candidates.as_slice() {
            [] => return Err(format!("System.MissingMethodException: Method not found: '{}.{}'.", ts.ty(self.owner).name, self.name)),
            [only] => *only,
            _ => signature::disambiguate(ts, self.method, construct, &candidates)?,
        };
        constraints::verify(ts, self.method, target, args)?;
        let method = ts.instantiate_method(target, &args.method)?;
        // A non-identity owner mapping must never make the two closed ABIs
        // disagree, even if the open signatures matched by position.
        let md = ts.method(method);
        let (asm, actual) = (md.asm, md.sig().clone());
        let empty = GenericArgs::default();
        for (p, ty) in params.iter().zip(&actual.params) {
            if p.close(ts, args)? != ts.type_of_sig_in(asm, ty, &empty)? {
                return Err(CONSTRAINTS.into());
            }
        }
        if !construct && self.sig.ret.close(ts, args)? != ts.type_of_sig_in(asm, &actual.ret, &empty)? {
            return Err(CONSTRAINTS.into());
        }
        Ok(method)
    }
}

type Generated = (IlBody, Vec<Option<Binding>>);

/// LLVM's method discovery normally skips declarations without IL. Use
/// the same attribute identity test as lazy translation. Body generation
/// still diagnoses invalid signatures when the declaration is compiled.
#[cfg(feature = "llvm")]
pub(crate) fn accessor_candidate(ts: &mut TypeSystem, asm: AsmId, rid: u32) -> bool {
    attribute(ts, asm, Token::new(TableId::MethodDef, rid), ATTRIBUTE).is_ok_and(|a| a.is_some())
}

pub(super) fn generate(rt: &mut Runtime, method: MethodId, args: &GenericArgs) -> Result<Option<Generated>> {
    let md = rt.ts.method(method);
    if md.imp != MethodImpl::NoBody || md.impl_flags & 3 != 0 || md.is_abstract() {
        return Ok(None);
    }
    let (asm, token) = (md.asm, Token::new(TableId::MethodDef, md.rid));
    let Some(data) = attribute(&mut rt.ts, asm, token, ATTRIBUTE)? else { return Ok(None) };
    // These operands refer to members absent from the source module's
    // metadata. They cannot be recovered through a token dictionary.
    if args.class.iter().chain(&args.method).any(|&t| rt.ts.contains_canon(t)) {
        return Err(format!("UnsafeAccessor {NEEDS_EXACT}"));
    }
    let declaration = Declaration::read(&mut rt.ts, method, args, &data)?;
    stub::build(&mut rt.ts, &declaration, args).map(Some)
}

#[cfg(test)]
mod tests {
    use super::{parse, Kind};

    #[test]
    fn named_argument_and_default_member_names() {
        assert_eq!(parse(&[1, 0, 0, 0, 0, 0, 0, 0], "Create"), Some((Kind::Constructor, "")));
        assert_eq!(parse(&[1, 0, 1, 0, 0, 0, 0, 0], "Read"), Some((Kind::Method, "Read")));
        let attr = b"\x01\0\x04\0\0\0\x01\0\x54\x0e\x04Name\x03sum";
        assert_eq!(parse(attr, "Address"), Some((Kind::StaticField, "sum")));
        for n in 0..attr.len() {
            assert!(parse(&attr[..n], "Address").is_none());
        }
        for (index, bad) in [(0, 2), (2, 0), (2, 5), (6, 2), (8, 0x53), (9, 0x08), (11, b'n')] {
            let mut malformed = *attr;
            malformed[index] = bad;
            assert!(parse(&malformed, "Address").is_none());
        }
    }
}
