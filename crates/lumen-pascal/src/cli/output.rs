//! Lower a closed Pascal program from its real, already typed bytecode.
//! Inline direct procedures and scalar-replace globals and concatenations.
//! The regular frontend decides precedence, signedness and where operands
//! are narrowed. Integer expressions use the standalone scalar compiler.
use super::{native, Program, Runtime, Value};
use crate::extops::{self as ex, Conv};
use lumen_vm::bytecode::{ArithOp, Callee, Lang, Op, Proto, jit::llvm::{Compiler, Integer, Writer}};
use std::rc::Rc;

#[derive(Clone)]
enum Part<'ir> {
    Literal(Rc<str>),
    Decimal(Integer<'ir>),
}

#[derive(Clone)]
enum Slot<'ir> {
    Empty,
    Word(Integer<'ir>),
    Text(Vec<Part<'ir>>),
    Line,
    Format,
    Proc(Rc<Proto<Runtime>>),
}

impl<'ir> Slot<'ir> {
    fn constant(w: &mut Writer<'_, 'ir>, v: &Value) -> Result<Self, String> {
        Ok(match v {
            Value::Nil => Self::Empty,
            Value::Int(n) => Self::Word(w.integer(*n)),
            Value::Str(s) => {
                let text = lumen_vm::string::plain_utf8(s.as_str().as_bytes())
                    .ok_or("Pascal stream text requires plain UTF-8")?;
                Self::Text(vec![Part::Literal(text.into())])
            }
            Value::Char(c) => {
                let ch = char::from_u32(u32::from(*c)).ok_or("unpaired Pascal character")?;
                Self::Text(vec![Part::Literal(ch.to_string().into())])
            }
            Value::Func(_) => match Runtime::callee(v) {
                Callee::Closure(f) if f.upvals.is_empty() => Self::Proc(f.proto.clone()),
                Callee::Native => {
                    let n = native(v).ok_or("missing Pascal native")?;
                    match n.name.to_ascii_lowercase().as_str() {
                        "writeln" => Self::Line,
                        "inttostr" => Self::Format,
                        _ => return Err(format!("unsupported Pascal stream binding {}", n.name)),
                    }
                }
                _ => return Err("unproved Pascal stream procedure".into()),
            },
            _ => return Err("unsupported Pascal stream constant".into()),
        })
    }

    fn word(&self) -> Option<Integer<'ir>> {
        if let Self::Word(n) = self { Some(*n) } else { None }
    }

    fn text(&self) -> Result<Vec<Part<'ir>>, String> {
        Ok(match self {
            Self::Text(parts) => parts.clone(),
            Self::Word(n) => vec![Part::Decimal(*n)],
            _ => return Err("expected Pascal text or integer".into()),
        })
    }
}

struct Script<'ir> {
    first: u32,
    globals: Vec<Slot<'ir>>,
    budget: usize,
}

impl<'ir> Script<'ir> {
    fn global(&mut self, slot: u32) -> Result<&mut Slot<'ir>, String> {
        slot.checked_sub(self.first).and_then(|n| self.globals.get_mut(n as usize))
            .ok_or_else(|| "Pascal stream references an external global".to_string())
    }

    fn body(
        &mut self, w: &mut Writer<'_, 'ir>, proto: &Proto<Runtime>, args: &[Slot<'ir>], depth: usize,
    ) -> Result<(), String> {
        if depth > 16 || args.len() != usize::from(proto.nparams) {
            return Err("recursive or mismatched Pascal stream call".into());
        }
        let mut r = vec![Slot::Empty; 256];
        r[..args.len()].clone_from_slice(args);
        for (pc, i) in proto.insns() {
            if self.budget == 0 { return Err("Pascal procedure expansion budget".into()); }
            self.budget -= 1;
            let line = proto.line_at(pc);
            w.location(line, 0);
            let (a, b, c) = (i.a(), i.b(), i.c());
            let slot = match i.op() {
                Some(Op::Nop) => continue,
                Some(Op::Return) if b == 1 => return Ok(()),
                Some(Op::LoadNil) => {
                    r[a..=a + b].fill(Slot::Empty);
                    continue;
                }
                Some(Op::LoadInt) => Slot::Word(w.integer(i.d() as i64)),
                Some(Op::LoadK | Op::LoadKX) => {
                    let k = if i.op() == Some(Op::LoadK) { i.du() } else { i.aux as usize };
                    Slot::constant(w, &proto.consts[k])?
                }
                Some(Op::Move) => r[b].clone(),
                Some(Op::Call) if b != 0 && a + b <= r.len() => {
                    let args = &r[a + 1..a + b];
                    match (&r[a], c, args) {
                        (Slot::Line, 1, [] | [_]) => {
                            if let Some(value) = args.first() {
                                for part in value.text()? {
                                    match part {
                                        Part::Literal(s) => w.write(&s)?,
                                        Part::Decimal(n) => w.write_integer(n)?,
                                    }
                                }
                            }
                            w.write("\n")?;
                            Slot::Empty
                        }
                        (Slot::Format, 2, [Slot::Word(x)]) => Slot::Text(vec![Part::Decimal(*x)]),
                        (Slot::Proc(p), 1, _) => {
                            self.body(w, p, args, depth + 1)?;
                            Slot::Empty
                        }
                        _ => return Err(format!("line {line}: unproved Pascal stream call")),
                    }
                }
                Some(op) if ArithOp::of(op) == Some(ArithOp::Add) && matches!(r[b], Slot::Text(_)) => {
                    let mut parts = r[b].text()?;
                    let next = if op.arithmetic_constant() {
                        Slot::constant(w, &proto.consts[c])?
                    } else {
                        r[c].clone()
                    };
                    parts.extend(next.text()?);
                    if parts.len() > 64 { return Err("Pascal stream concatenation budget".into()); }
                    Slot::Text(parts)
                }
                None if i.opcode() == ex::LDGLOB => self.global(i.aux)?.clone(),
                None if i.opcode() == ex::STGLOB => {
                    let dst = self.global(i.aux)?;
                    if matches!(dst, Slot::Proc(_)) || matches!(r[a], Slot::Proc(_) | Slot::Line | Slot::Format) {
                        return Err("unproved Pascal procedure assignment".into());
                    }
                    *dst = r[a].clone();
                    continue;
                }
                None if i.opcode() == ex::CONV && c == Conv::Str as usize => Slot::Text(r[b].text()?),
                Some(op) if op == Op::Neg || ArithOp::of(op).is_some() =>
                    Slot::Word(w.arithmetic(proto, &i, |reg| r[reg].word())?),
                None if matches!(i.opcode(), ex::CONV | ex::BITS | ex::NOT) =>
                    Slot::Word(w.arithmetic(proto, &i, |reg| r[reg].word())?),
                _ => return Err(format!("line {line}: unsupported Pascal stream opcode {}", i.opcode())),
            };
            r[a] = slot;
        }
        Err("Pascal stream expected a procedure return".into())
    }
}

pub(super) fn compile(rt: &Runtime, p: &Program, compiler: &mut Compiler) -> Result<(), String> {
    let Callee::Closure(main) = Runtime::callee(&p.main) else { return Err("missing Pascal main".into()) };
    compiler.add_stream("main", |w| {
        let start = p.first_global as usize;
        let globals = rt.globals[start..start + p.globals as usize].iter()
            .map(|v| Slot::constant(w, v)).collect::<Result<_, _>>()?;
        let mut script = Script { first: p.first_global, globals, budget: 4096 };
        script.body(w, &main.proto, &[], 0)?;
        Ok(0)
    })
}
