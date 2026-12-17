//! Direct calls on fresh maps and sets with binary64 keys. The frontend
//! proves the binding and argument window. The common adapter checks the
//! object, numeric lanes and result at each use of the method.
use super::*;
use crate::value::VmValue;

// The storage and control tags end below this range. These internal tags
// never cross a public entry or enter the hosted value representation.
const MAP_CLASS: u8 = 208;
const SET_CLASS: u8 = 209;
const NUMBER_MAP: u8 = 210;
const NUMBER_SET: u8 = 211;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum MapMethod {
    Set = 212,
    Add,
    Get,
    Has,
    Count,
}

impl MapMethod {
    fn resolve(tag: u8) -> Result<Self, String> {
        [Self::Set, Self::Add, Self::Get, Self::Has, Self::Count]
            .into_iter().find(|&method| method as u8 == tag)
            .ok_or_else(|| "expected a resolved collection method".into())
    }

    fn accepts(self, receiver: u8) -> bool {
        match self {
            Self::Set | Self::Get => receiver == NUMBER_MAP,
            Self::Add => receiver == NUMBER_SET,
            Self::Has | Self::Count => matches!(receiver, NUMBER_MAP | NUMBER_SET),
        }
    }

    pub fn arity(self) -> usize {
        match self {
            Self::Set => 2,
            Self::Add | Self::Get | Self::Has => 1,
            Self::Count => 0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum MapOp {
    Class { dst: usize, set: bool },
    /// A class register identifies a JS builtin. CIL proves its exact
    /// closed Dictionary type statically and has no class register.
    New { dst: usize, class: Option<usize>, capacity: usize },
    Check { base: usize },
    Member { dst: usize, receiver: Option<usize>, method: MapMethod },
    /// In JS the receiver precedes the callee. In managed IL it is
    /// argument zero. A tail expression can replace its receiver.
    Invoke { callee: usize, count: usize, js: bool, out: Option<usize> },
    Size { dst: usize, base: usize },
}

impl From<MapOp> for ManagedOp {
    fn from(op: MapOp) -> Self { Self::NumberMap(op) }
}

impl MapOp {
    pub(super) fn validate(self) -> Result<(), String> {
        match self {
            Self::New { capacity, .. } if capacity > crate::table::ordered_map::LINEAR_MAX =>
                Err("numeric collection exceeds the bounded table profile".into()),
            Self::Invoke { callee, count, js, out } if count > 2 || callee < usize::from(js)
                || callee >= 256 - usize::from(!js) - count || out.is_some_and(|r| r >= 256) =>
                Err("invalid collection argument window".into()),
            _ => Ok(()),
        }
    }

    pub(super) fn effects(self, mut read: impl FnMut(usize), mut write: impl FnMut(usize)) {
        match self {
            Self::Class { dst, .. } => write(dst),
            Self::Check { base } => read(base),
            Self::New { dst, class: r, .. } | Self::Member { dst, receiver: r, .. } => {
                if let Some(reg) = r { read(reg); }
                write(dst);
            }
            Self::Invoke { callee, count, js, out } => {
                for r in (callee - usize::from(js))..=(callee + count + usize::from(!js)) { read(r); }
                write(out.unwrap_or(callee));
            }
            Self::Size { dst, base } => { read(base); write(dst); }
        }
    }
}

impl Region<'_> {
    fn map_size(&mut self, b: &mut FunctionBuilder<'_>, obj: Arg) -> Result<Value, String> {
        if !MapMethod::Count.accepts(obj.tag) { return Err("expected a numeric map or set".into()); }
        self.checked(b, Helper::NumberMapLen, &[self.ctx, obj.v, self.scratch])?;
        Ok(b.load(MemKind::I32, self.scratch, 0))
    }

    pub(super) fn number_map<L: Lang>(
        &mut self, b: &mut FunctionBuilder<'_>, p: &Proto<L>, regs: &mut Regs, pc: usize, op: MapOp,
    ) -> Result<(), String> {
        let get = |r| register(regs, r);
        let double = |v| Ok::<_, String>(Arg { v, tag: kernel::repr::<L>(Type::F64)?.0 });
        let integer = |v| Ok::<_, String>(Arg { v, tag: kernel::repr::<L>(Type::I32)?.0 });
        match op {
            MapOp::Class { dst, set } => {
                regs[dst] = Some(Arg { v: b.iconst(Type::I32, 0), tag: if set { SET_CLASS } else { MAP_CLASS } });
            }
            MapOp::New { dst, class, capacity } => {
                let tag = match class.map(get).transpose()?.map(|c| c.tag) {
                    None | Some(MAP_CLASS) => NUMBER_MAP,
                    Some(SET_CLASS) => NUMBER_SET,
                    _ => return Err("unproved numeric collection constructor".into()),
                };
                let limit = b.iconst(Type::I32, capacity as i64);
                regs[dst] = Some(self.acquire(b, pc, Helper::NumberMapNew, &[limit], tag)?);
            }
            MapOp::Check { base } => {
                if get(base)?.tag != NUMBER_MAP { return Err("expected a fresh dictionary".into()); }
            }
            MapOp::Size { dst, base } => {
                let n = self.map_size(b, get(base)?)?;
                regs[dst] = Some(double(b.convert(ConvOp::FromUint, Type::F64, n))?);
            }
            MapOp::Member { dst, receiver, method } => {
                let v = if let Some(reg) = receiver {
                    let owner = get(reg)?;
                    if !method.accepts(owner.tag) { return Err("wrong collection receiver".into()); }
                    owner.v
                } else {
                    b.iconst(Type::I32, 0)
                };
                regs[dst] = Some(Arg { v, tag: method as u8 });
            }
            MapOp::Invoke { callee, count, js, out } => {
                let function = get(callee)?;
                let method = MapMethod::resolve(function.tag)?;
                let receiver = get(if js { callee - 1 } else { callee + 1 })?;
                let first = callee + 1 + usize::from(!js);
                let dst = out.unwrap_or(callee);
                if !method.accepts(receiver.tag) || method.arity() != count
                    || (js && function.v != receiver.v)
                    || out.is_some() != (js || method != MapMethod::Set)
                {
                    return Err("unproved collection receiver, arguments or result".into());
                }
                let obj = receiver.v;
                if method == MapMethod::Count {
                    regs[dst] = Some(integer(self.map_size(b, receiver)?)?);
                    return Ok(());
                }
                let key = kernel::number::<L>(b, regs, first, Type::F64)?;
                regs[dst] = match method {
                    MapMethod::Get => {
                        // A missing JS Map key yields undefined. Permit a
                        // numeric read only for an identical preceding store
                        // on a path with no branches. A CIL miss is an error.
                        if js && (!self.number_keys.contains(&(obj, key))
                            || p.insns().any(|(pc, i)| i.target(pc).is_some()))
                        {
                            return Err("JS Map.get needs a definitely present numeric key".into());
                        }
                        self.checked(b, Helper::NumberMapGet, &[self.ctx, obj, key, self.scratch])?;
                        Some(double(b.load(MemKind::F64, self.scratch, 0))?)
                    }
                    MapMethod::Set | MapMethod::Add => {
                        let value = if method == MapMethod::Set {
                            kernel::number::<L>(b, regs, first + 1, Type::F64)?
                        } else {
                            b.f64const(0.0)
                        };
                        self.checked(b, Helper::NumberMapSet, &[self.ctx, obj, key, value])?;
                        self.observe_write(b, obj)?;
                        if js { self.number_keys.push((obj, key)); }
                        out.map(|_| receiver)
                    }
                    MapMethod::Has => {
                        self.checked(b, Helper::NumberMapHas, &[self.ctx, obj, key, self.scratch])?;
                        let v = b.load(MemKind::I32, self.scratch, 0);
                        Some(if js { Arg { v, tag: L::Value::BOOL_TAG } } else { integer(v)? })
                    }
                    MapMethod::Count => unreachable!(),
                };
            }
        }
        Ok(())
    }
}
