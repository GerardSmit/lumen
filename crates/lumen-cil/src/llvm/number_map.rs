//! Specialize the exact framework Dictionary<double, double> with its
//! default comparer. The ordinary translator supplies all stack windows,
//! conversions and arithmetic. Exclude custom comparers and escaped calls.
use super::*;
use lumen_vm::bytecode::jit::llvm::{ManagedOp as M, MapMethod as Method, MapOp as N};

fn method(
    rt: &Runtime, owner: TypeId, double: TypeId, id: MethodId,
) -> Result<Method, String> {
    let md = collection::instance(rt, owner, id)?;
    let sig = md.sig();
    let r8 = |t| collection::r8(t, double);
    Ok(match (md.name, sig.params.as_slice(), &sig.ret) {
        ("set_Item", [k, v], SigType::Void) if r8(k) && r8(v) => Method::Set,
        ("get_Item", [k], v) if r8(k) && r8(v) => Method::Get,
        ("get_Count", [], SigType::I4) => Method::Count,
        ("ContainsKey", [k], SigType::Bool) if r8(k) => Method::Has,
        _ => return Err(format!("unsupported closed dictionary member {}", md.name)),
    })
}

pub(super) fn lower(
    rt: &mut Runtime, p: &Proto<Runtime>, code: &[(usize, Insn)], at: usize, ctor: MethodId,
    ops: &mut BTreeMap<usize, M>,
) -> Result<bool, String> {
    let (pc, new) = &code[at];
    let owner = TypeId(new.aux);
    let name = "System.Collections.Generic.Dictionary`2";
    let diagnostic = "expected the framework Dictionary<double, double> with its default constructor";
    let Some(double) = collection::closed(rt, owner, ctor, name, 2, diagnostic)? else { return Ok(false) };
    if rt.ts.ty(owner).cctor.is_some() { return Err(diagnostic.into()); }

    // The shared newobj proof checked this default constructor protocol.
    // Replace its method word too. No hosted function pointer reaches IR.
    let dst = new.a();
    ops.insert(code[at + 2].0, M::Alias { dst: code[at + 2].1.a(), src: dst });
    ops.insert(code[at + 3].0, N::Check { base: dst }.into());
    let mut capacity = 0;
    for (pos, i) in &code[at + 4..] {
        let reg = i.a();
        let target = collection::target(rt, p, owner, i)?;
        let op = if let Some((id, receiver)) = target {
            let op = method(rt, owner, double, id)?;
            if op == Method::Set { capacity += 1; }
            N::Member { dst: reg, receiver, method: op }
        } else if i.opcode() == extops::NULLCHK {
            N::Check { base: reg }
        } else if i.op() == Some(Op::Call) && i.b() >= 2 && matches!(i.c(), 1 | 2) {
            N::Invoke { callee: reg, count: i.b() - 2, js: false, out: (i.c() == 2).then_some(reg) }
        } else {
            continue;
        };
        ops.insert(*pos, op.into());
    }
    ops.insert(*pc, N::New { dst, class: None, capacity }.into());
    Ok(true)
}
