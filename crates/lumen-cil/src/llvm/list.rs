//! Closed List<double>. The call target has to be followed by the
//! translator's exact argument moves and consuming call. There are no
//! control-flow joins, escaping enumerators, or user callbacks.
use super::*;
use lumen_vm::bytecode::jit::llvm::{ListOp as L, ManagedOp as M};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Push,
    Get,
    Set,
    Count,
    #[cfg(feature = "aot-linq")]
    Sum { average: bool },
}

#[cfg(feature = "aot-linq")]
fn reduction(rt: &mut Runtime, double: TypeId, id: MethodId) -> Result<Action, String> {
    let core = rt.ts.corelib_asm()?;
    let md = rt.ts.method(id);
    md.check_sig()?;
    let (asm, owner, name, sig) = (md.asm, md.owner, md.name, md.sig().clone());
    let module = rt.ts.universe.get(asm);
    let source = |a| rt.ts.universe.get(a).path.as_deref().and_then(std::path::Path::parent);
    if !md.is_static() || sig.has_this || md.inst.is_some() || sig.generic_arity != 0
        || sig.vararg || sig.unmanaged || sig.ret != SigType::R8 || sig.params.len() != 1
        || module.name != "System.Linq" || rt.ts.ty(owner).name.as_ref() != "System.Linq.Enumerable"
        || source(asm).is_none() || source(asm) != source(core)
        || (rt.ts.ty(owner).cctor.is_some() && !rt.ts.initialises_lazily(owner))
        || !matches!(name, "Sum" | "Average")
    {
        return Err("unproved numeric sequence reduction".into());
    }
    let enumerable = rt.ts.known_type("System.Collections.Generic.IEnumerable`1")?;
    let expected = rt.ts.instantiate_type(enumerable, &[double])?;
    if rt.ts.type_of_sig(asm, &sig.params[0])? != expected {
        return Err("expected the IEnumerable<double> overload".into());
    }
    Ok(Action::Sum { average: name == "Average" })
}

fn method(rt: &mut Runtime, owner: TypeId, double: TypeId, id: MethodId) -> Result<Action, String> {
    #[cfg(feature = "aot-linq")]
    if rt.ts.method(id).is_static() { return reduction(rt, double, id); }
    let md = collection::instance(rt, owner, id)?;
    let sig = md.sig();
    let r8 = |t| collection::r8(t, double);
    Ok(match (md.name, sig.params.as_slice(), &sig.ret) {
        ("Add", [v], SigType::Void) if r8(v) => Action::Push,
        ("set_Item", [SigType::I4, v], SigType::Void) if r8(v) => Action::Set,
        ("get_Item", [SigType::I4], v) if r8(v) => Action::Get,
        ("get_Count", [], SigType::I4) => Action::Count,
        _ => return Err(format!("unsupported closed list member {}", md.name)),
    })
}

pub(super) fn lower(
    rt: &mut Runtime, p: &Proto<Runtime>, code: &[(usize, Insn)], at: usize, ctor: MethodId,
    ops: &mut BTreeMap<usize, M>,
) -> Result<bool, String> {
    let (pc, new) = &code[at];
    let owner = TypeId(new.aux);
    let Some(double) = collection::closed(rt, owner, ctor, "System.Collections.Generic.List`1", 1,
        "expected the framework List<double> with its default constructor")?
        else { return Ok(false) };
    // CoreLib's lazy empty backing array is unobservable. No static
    // field access in the specialized methods can expose it.
    if rt.ts.ty(owner).cctor.is_some() && !rt.ts.initialises_lazily(owner) {
        return Err("unexpected eager list initializer".into());
    }
    let dst = new.a();
    ops.insert(code[at + 2].0, L::Target { dst: code[at + 2].1.a(), receiver: None }.into());
    ops.insert(code[at + 3].0, L::Begin { base: dst }.into());
    let mut capacity = 0;
    let mut rest = code[at + 4..].iter();
    while let Some((pos, i)) = rest.next() {
        let w = i.a();
        if i.opcode() == extops::NULLCHK {
            ops.insert(*pos, L::Check { base: w }.into());
            continue;
        }
        let Some((id, receiver)) = collection::target(rt, p, owner, i)? else {
            if i.op() == Some(Op::Call) { return Err("unresolved call in list body".into()); }
            continue;
        };
        let action = method(rt, owner, double, id)?;
        let sig = rt.ts.method(id).sig();
        let argc = sig.arg_count();
        if w + argc >= 256 || receiver.is_some_and(|r| r != w + 1) {
            return Err("invalid closed list call window".into());
        }
        ops.insert(*pos, L::Target { dst: w, receiver }.into());
        if receiver.is_none() {
            for n in 1..=argc {
                let (_, arg) = rest.next().ok_or("missing list argument")?;
                if arg.op() != Some(Op::Move) || arg.a() != w + n {
                    return Err("unexpected closed list argument".into());
                }
            }
        }
        let (call_pc, call) = rest.next().ok_or("missing list invocation")?;
        if call.op() != Some(Op::Call) || call.a() != w || call.b() != argc + 1
            || call.c() != 1 + usize::from(sig.returns_value())
        {
            return Err("unexpected closed list invocation".into());
        }
        let base = w + 1;
        let op = match action {
            Action::Push => {
                capacity += 1;
                L::Push { base, src: w + 2 }.into()
            }
            Action::Count => L::Count { dst: w, base }.into(),
            Action::Get => M::Read { dst: w, array: base, index: w + 2 },
            Action::Set => M::Write { array: base, index: w + 2, src: w + 3 },
            #[cfg(feature = "aot-linq")]
            Action::Sum { average } => L::Sum { dst: w, base, average }.into(),
        };
        ops.insert(*call_pc, op);
    }
    ops.insert(*pc, M::Dense { dst, first: None, count: capacity,
        policy: lumen_vm::aot_abi::ZERO_BASED, integer_only: true });
    Ok(true)
}
