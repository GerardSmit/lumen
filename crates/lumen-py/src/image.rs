//! Python bytecode images (AOT-BC): a module's code object tree, the way a `.pyc` holds it, in
//! the shared-VM image container. Python's shared-loop prototypes are translated from code
//! objects on first run, so the code objects are what the image keeps; constants other than code
//! objects use the `marshal` encoding.

use std::collections::HashMap;
use std::rc::Rc;

use lumen_common::aot::vm_image::{self, Image};
use lumen_common::aot::wire::{Reader, Writer};
use lumen_common::aot::{version_bytes, Language};

use crate::ast::{BinOp, CmpOp};
use crate::bytecode::{Code, Op, UnOp};
use crate::object::{Kind, Obj, Value};
use crate::vm::Interp;

/// Bumped when the encoding below (or the `Op` set) changes.
const VERSION: u64 = 0x5059_0001;

const K_NONE: u8 = 0;
const K_FALSE: u8 = 1;
const K_TRUE: u8 = 2;
const K_INT: u8 = 3;
const K_FLOAT: u8 = 4;
const K_ELLIPSIS: u8 = 5;
const K_CODE: u8 = 6;
const K_MARSHAL: u8 = 7;
const K_NOT_IMPLEMENTED: u8 = 8;

fn binop(b: u8) -> Result<BinOp, String> {
    use BinOp::*;
    [Add, Sub, Mult, MatMult, Div, Mod, Pow, LShift, RShift, BitOr, BitXor, BitAnd, FloorDiv]
        .get(b as usize)
        .copied()
        .ok_or_else(|| "bad binary operator".into())
}

fn unop(b: u8) -> Result<UnOp, String> {
    use UnOp::*;
    [Neg, Pos, Invert, Not].get(b as usize).copied().ok_or_else(|| "bad unary operator".into())
}

fn cmpop(b: u8) -> Result<CmpOp, String> {
    use CmpOp::*;
    [Eq, NotEq, Lt, LtE, Gt, GtE, Is, IsNot, In, NotIn]
        .get(b as usize)
        .copied()
        .ok_or_else(|| "bad comparison".into())
}

fn op(w: &mut Writer, op: &Op) {
    match op {
        Op::Nop => {
            w.u8(0);
        }
        Op::Pop => {
            w.u8(1);
        }
        Op::Dup => {
            w.u8(2);
        }
        Op::DupTwo => {
            w.u8(3);
        }
        Op::Swap(a0) => {
            w.u8(4);
            w.uv(*a0 as u64);
        }
        Op::Rot3 => {
            w.u8(5);
        }
        Op::Rot4 => {
            w.u8(6);
        }
        Op::LoadConst(a0) => {
            w.u8(7);
            w.uv(*a0 as u64);
        }
        Op::LoadFast(a0) => {
            w.u8(8);
            w.uv(*a0 as u64);
        }
        Op::StoreFast(a0) => {
            w.u8(9);
            w.uv(*a0 as u64);
        }
        Op::DelFast(a0) => {
            w.u8(10);
            w.uv(*a0 as u64);
        }
        Op::LoadName(a0) => {
            w.u8(11);
            w.uv(*a0 as u64);
        }
        Op::StoreName(a0) => {
            w.u8(12);
            w.uv(*a0 as u64);
        }
        Op::DelName(a0) => {
            w.u8(13);
            w.uv(*a0 as u64);
        }
        Op::LoadGlobal(a0) => {
            w.u8(14);
            w.uv(*a0 as u64);
        }
        Op::StoreGlobal(a0) => {
            w.u8(15);
            w.uv(*a0 as u64);
        }
        Op::DelGlobal(a0) => {
            w.u8(16);
            w.uv(*a0 as u64);
        }
        Op::LoadDeref(a0) => {
            w.u8(17);
            w.uv(*a0 as u64);
        }
        Op::StoreDeref(a0) => {
            w.u8(18);
            w.uv(*a0 as u64);
        }
        Op::DelDeref(a0) => {
            w.u8(19);
            w.uv(*a0 as u64);
        }
        Op::LoadClosure(a0) => {
            w.u8(20);
            w.uv(*a0 as u64);
        }
        Op::LoadClassDeref(a0) => {
            w.u8(21);
            w.uv(*a0 as u64);
        }
        Op::LoadAttr(a0) => {
            w.u8(22);
            w.uv(*a0 as u64);
        }
        Op::StoreAttr(a0) => {
            w.u8(23);
            w.uv(*a0 as u64);
        }
        Op::DelAttr(a0) => {
            w.u8(24);
            w.uv(*a0 as u64);
        }
        Op::LoadMethod(a0) => {
            w.u8(25);
            w.uv(*a0 as u64);
        }
        Op::Subscr => {
            w.u8(26);
        }
        Op::StoreSubscr => {
            w.u8(27);
        }
        Op::DelSubscr => {
            w.u8(28);
        }
        Op::Binary(a0) => {
            w.u8(29);
            w.u8(*a0 as u8);
        }
        Op::Inplace(a0) => {
            w.u8(30);
            w.u8(*a0 as u8);
        }
        Op::Unary(a0) => {
            w.u8(31);
            w.u8(*a0 as u8);
        }
        Op::Compare(a0) => {
            w.u8(32);
            w.u8(*a0 as u8);
        }
        Op::Jump(a0) => {
            w.u8(33);
            w.uv(*a0 as u64);
        }
        Op::JumpIfFalse(a0) => {
            w.u8(34);
            w.uv(*a0 as u64);
        }
        Op::JumpIfTrue(a0) => {
            w.u8(35);
            w.uv(*a0 as u64);
        }
        Op::JumpIfFalseKeep(a0) => {
            w.u8(36);
            w.uv(*a0 as u64);
        }
        Op::JumpIfTrueKeep(a0) => {
            w.u8(37);
            w.uv(*a0 as u64);
        }
        Op::ForIter(a0) => {
            w.u8(38);
            w.uv(*a0 as u64);
        }
        Op::GetIter => {
            w.u8(39);
        }
        Op::BuildTuple(a0) => {
            w.u8(40);
            w.uv(*a0 as u64);
        }
        Op::BuildList(a0) => {
            w.u8(41);
            w.uv(*a0 as u64);
        }
        Op::BuildSet(a0) => {
            w.u8(42);
            w.uv(*a0 as u64);
        }
        Op::BuildSetConst(a0) => {
            w.u8(43);
            w.uv(*a0 as u64);
        }
        Op::BuildMap(a0) => {
            w.u8(44);
            w.uv(*a0 as u64);
        }
        Op::BuildSlice(a0) => {
            w.u8(45);
            w.uv(*a0 as u64);
        }
        Op::BuildString(a0) => {
            w.u8(46);
            w.uv(*a0 as u64);
        }
        Op::ListAppend(a0) => {
            w.u8(47);
            w.uv(*a0 as u64);
        }
        Op::SetAdd(a0) => {
            w.u8(48);
            w.uv(*a0 as u64);
        }
        Op::MapAdd(a0) => {
            w.u8(49);
            w.uv(*a0 as u64);
        }
        Op::ListExtend(a0) => {
            w.u8(50);
            w.uv(*a0 as u64);
        }
        Op::SetUpdate(a0) => {
            w.u8(51);
            w.uv(*a0 as u64);
        }
        Op::DictUpdate(a0) => {
            w.u8(52);
            w.uv(*a0 as u64);
        }
        Op::KwMerge => {
            w.u8(53);
        }
        Op::ListToTuple => {
            w.u8(54);
        }
        Op::UnpackSequence(a0) => {
            w.u8(55);
            w.uv(*a0 as u64);
        }
        Op::UnpackEx(a0, a1) => {
            w.u8(56);
            w.uv(*a0 as u64);
            w.uv(*a1 as u64);
        }
        Op::FormatValue(a0, a1) => {
            w.u8(57);
            w.u8(*a0);
            w.bool(*a1);
        }
        Op::MakeFunction(a0) => {
            w.u8(58);
            w.uv(*a0 as u64);
        }
        Op::Call(a0) => {
            w.u8(59);
            w.uv(*a0 as u64);
        }
        Op::CallKw(a0) => {
            w.u8(60);
            w.uv(*a0 as u64);
        }
        Op::CallEx(a0) => {
            w.u8(61);
            w.uv(*a0 as u64);
        }
        Op::CallMethod(a0) => {
            w.u8(62);
            w.uv(*a0 as u64);
        }
        Op::ReturnValue => {
            w.u8(63);
        }
        Op::Raise(a0) => {
            w.u8(64);
            w.uv(*a0 as u64);
        }
        Op::SetupBlock(a0) => {
            w.u8(65);
            w.uv(*a0 as u64);
        }
        Op::PopBlock => {
            w.u8(66);
        }
        Op::PushExcInfo => {
            w.u8(67);
        }
        Op::PopExcInfo(a0) => {
            w.u8(68);
            w.uv(*a0 as u64);
        }
        Op::UnwindExc(a0) => {
            w.u8(69);
            w.uv(*a0 as u64);
        }
        Op::CheckExcMatch => {
            w.u8(70);
        }
        Op::ExcStarWrap => {
            w.u8(71);
        }
        Op::ExcStarSplit => {
            w.u8(72);
        }
        Op::ExcStarEnd => {
            w.u8(73);
        }
        Op::Reraise => {
            w.u8(74);
        }
        Op::CleanupReraise => {
            w.u8(75);
        }
        Op::EndFinally => {
            w.u8(76);
        }
        Op::SetupWith(a0) => {
            w.u8(77);
            w.uv(*a0 as u64);
        }
        Op::BeforeAsyncWith => {
            w.u8(78);
        }
        Op::WithCallExit => {
            w.u8(79);
        }
        Op::WithExceptStart => {
            w.u8(80);
        }
        Op::WithExceptEnd(a0) => {
            w.u8(81);
            w.uv(*a0 as u64);
        }
        Op::ImportName(a0) => {
            w.u8(82);
            w.uv(*a0 as u64);
        }
        Op::ImportFrom(a0) => {
            w.u8(83);
            w.uv(*a0 as u64);
        }
        Op::ImportStar => {
            w.u8(84);
        }
        Op::LoadBuildClass => {
            w.u8(85);
        }
        Op::YieldValue => {
            w.u8(86);
        }
        Op::YieldFrom => {
            w.u8(87);
        }
        Op::GetAwaitable => {
            w.u8(88);
        }
        Op::GetYieldFromIter => {
            w.u8(89);
        }
        Op::GetAIter => {
            w.u8(90);
        }
        Op::GetANext => {
            w.u8(91);
        }
        Op::EndAsyncFor(a0) => {
            w.u8(92);
            w.uv(*a0 as u64);
        }
        Op::AsyncGenWrap => {
            w.u8(93);
        }
        Op::LoadAssertionError => {
            w.u8(94);
        }
        Op::SetupAnnotations => {
            w.u8(95);
        }
        Op::LoadLocals => {
            w.u8(96);
        }
        Op::LoadFromDictOrDeref(a0) => {
            w.u8(97);
            w.uv(*a0 as u64);
        }
        Op::LoadFromDictOrGlobals(a0) => {
            w.u8(98);
            w.uv(*a0 as u64);
        }
        Op::CallIntrinsic1(a0) => {
            w.u8(99);
            w.uv(*a0 as u64);
        }
        Op::CallIntrinsic2(a0) => {
            w.u8(100);
            w.uv(*a0 as u64);
        }
        Op::MatchClass(a0, a1) => {
            w.u8(101);
            w.uv(*a0 as u64);
            w.uv(*a1 as u64);
        }
        Op::MatchMapping => {
            w.u8(102);
        }
        Op::MatchSequence => {
            w.u8(103);
        }
        Op::MatchKeys(a0) => {
            w.u8(104);
            w.uv(*a0 as u64);
        }
        Op::MatchLen(a0, a1) => {
            w.u8(105);
            w.uv(*a0 as u64);
            w.bool(*a1);
        }
        Op::MatchStarSlice(a0, a1) => {
            w.u8(106);
            w.uv(*a0 as u64);
            w.uv(*a1 as u64);
        }
        Op::MatchSeqItem(a0) => {
            w.u8(107);
            w.iv(*a0 as i64);
        }
        Op::MatchRest(a0) => {
            w.u8(108);
            w.uv(*a0 as u64);
        }
    }
}

fn read_op(r: &mut Reader<'_>) -> Result<Op, String> {
    Ok(match r.u8()? {
        0 => Op::Nop,
        1 => Op::Pop,
        2 => Op::Dup,
        3 => Op::DupTwo,
        4 => Op::Swap(r.u32()?),
        5 => Op::Rot3,
        6 => Op::Rot4,
        7 => Op::LoadConst(r.u32()?),
        8 => Op::LoadFast(r.u32()?),
        9 => Op::StoreFast(r.u32()?),
        10 => Op::DelFast(r.u32()?),
        11 => Op::LoadName(r.u32()?),
        12 => Op::StoreName(r.u32()?),
        13 => Op::DelName(r.u32()?),
        14 => Op::LoadGlobal(r.u32()?),
        15 => Op::StoreGlobal(r.u32()?),
        16 => Op::DelGlobal(r.u32()?),
        17 => Op::LoadDeref(r.u32()?),
        18 => Op::StoreDeref(r.u32()?),
        19 => Op::DelDeref(r.u32()?),
        20 => Op::LoadClosure(r.u32()?),
        21 => Op::LoadClassDeref(r.u32()?),
        22 => Op::LoadAttr(r.u32()?),
        23 => Op::StoreAttr(r.u32()?),
        24 => Op::DelAttr(r.u32()?),
        25 => Op::LoadMethod(r.u32()?),
        26 => Op::Subscr,
        27 => Op::StoreSubscr,
        28 => Op::DelSubscr,
        29 => Op::Binary(binop(r.u8()?)?),
        30 => Op::Inplace(binop(r.u8()?)?),
        31 => Op::Unary(unop(r.u8()?)?),
        32 => Op::Compare(cmpop(r.u8()?)?),
        33 => Op::Jump(r.u32()?),
        34 => Op::JumpIfFalse(r.u32()?),
        35 => Op::JumpIfTrue(r.u32()?),
        36 => Op::JumpIfFalseKeep(r.u32()?),
        37 => Op::JumpIfTrueKeep(r.u32()?),
        38 => Op::ForIter(r.u32()?),
        39 => Op::GetIter,
        40 => Op::BuildTuple(r.u32()?),
        41 => Op::BuildList(r.u32()?),
        42 => Op::BuildSet(r.u32()?),
        43 => Op::BuildSetConst(r.u32()?),
        44 => Op::BuildMap(r.u32()?),
        45 => Op::BuildSlice(r.u32()?),
        46 => Op::BuildString(r.u32()?),
        47 => Op::ListAppend(r.u32()?),
        48 => Op::SetAdd(r.u32()?),
        49 => Op::MapAdd(r.u32()?),
        50 => Op::ListExtend(r.u32()?),
        51 => Op::SetUpdate(r.u32()?),
        52 => Op::DictUpdate(r.u32()?),
        53 => Op::KwMerge,
        54 => Op::ListToTuple,
        55 => Op::UnpackSequence(r.u32()?),
        56 => Op::UnpackEx(r.u32()?, r.u32()?),
        57 => Op::FormatValue(r.u8()?, r.bool()?),
        58 => Op::MakeFunction(r.u32()?),
        59 => Op::Call(r.u32()?),
        60 => Op::CallKw(r.u32()?),
        61 => Op::CallEx(r.u32()?),
        62 => Op::CallMethod(r.u32()?),
        63 => Op::ReturnValue,
        64 => Op::Raise(r.u32()?),
        65 => Op::SetupBlock(r.u32()?),
        66 => Op::PopBlock,
        67 => Op::PushExcInfo,
        68 => Op::PopExcInfo(r.u32()?),
        69 => Op::UnwindExc(r.u32()?),
        70 => Op::CheckExcMatch,
        71 => Op::ExcStarWrap,
        72 => Op::ExcStarSplit,
        73 => Op::ExcStarEnd,
        74 => Op::Reraise,
        75 => Op::CleanupReraise,
        76 => Op::EndFinally,
        77 => Op::SetupWith(r.u32()?),
        78 => Op::BeforeAsyncWith,
        79 => Op::WithCallExit,
        80 => Op::WithExceptStart,
        81 => Op::WithExceptEnd(r.u32()?),
        82 => Op::ImportName(r.u32()?),
        83 => Op::ImportFrom(r.u32()?),
        84 => Op::ImportStar,
        85 => Op::LoadBuildClass,
        86 => Op::YieldValue,
        87 => Op::YieldFrom,
        88 => Op::GetAwaitable,
        89 => Op::GetYieldFromIter,
        90 => Op::GetAIter,
        91 => Op::GetANext,
        92 => Op::EndAsyncFor(r.u32()?),
        93 => Op::AsyncGenWrap,
        94 => Op::LoadAssertionError,
        95 => Op::SetupAnnotations,
        96 => Op::LoadLocals,
        97 => Op::LoadFromDictOrDeref(r.u32()?),
        98 => Op::LoadFromDictOrGlobals(r.u32()?),
        99 => Op::CallIntrinsic1(r.u32()?),
        100 => Op::CallIntrinsic2(r.u32()?),
        101 => Op::MatchClass(r.u32()?, r.u32()?),
        102 => Op::MatchMapping,
        103 => Op::MatchSequence,
        104 => Op::MatchKeys(r.u32()?),
        105 => Op::MatchLen(r.u32()?, r.bool()?),
        106 => Op::MatchStarSlice(r.u32()?, r.u32()?),
        107 => Op::MatchSeqItem(r.iv()? as i32),
        108 => Op::MatchRest(r.u32()?),
        _ => return Err("unknown instruction".into()),
    })
}

fn strs(w: &mut Writer, v: &[Rc<str>]) {
    w.usize(v.len());
    v.iter().for_each(|s| w.str(s));
}

fn read_strs(r: &mut Reader<'_>) -> Result<Vec<Rc<str>>, String> {
    Ok((0..r.count()?).map(|_| r.str().map(Rc::from)).collect::<Result<_, _>>()?)
}

fn msg(it: &mut Interp, e: Obj) -> String {
    it.exc_message(&e)
}

fn encode_code(it: &mut Interp, w: &mut Writer, c: &Code) -> Result<(), String> {
    w.str(&c.name);
    w.str(&c.qualname);
    w.str(&c.filename);
    w.uv(c.first_line as u64);
    w.usize(c.ops.len());
    for o in &c.ops {
        op(w, o);
    }
    w.usize(c.lines.len());
    c.lines.iter().for_each(|&l| w.uv(l as u64));
    w.usize(c.consts.len());
    for k in &c.consts {
        encode_const(it, w, k)?;
    }
    w.usize(c.names.len());
    for n in &c.names {
        let v = Value::Obj(n.clone());
        w.str(v.as_str().ok_or("a name that is not a str")?);
    }
    strs(w, &c.varnames);
    strs(w, &c.cellvars);
    strs(w, &c.freevars);
    w.uv(c.argcount as u64);
    w.uv(c.posonly as u64);
    w.uv(c.kwonly as u64);
    w.uv(c.flags as u64);
    w.usize(c.cell_args.len());
    for &(a, b) in &c.cell_args {
        w.uv(a as u64);
        w.uv(b as u64);
    }
    match &c.doc {
        Some(d) => {
            w.bool(true);
            encode_const(it, w, d)?;
        }
        None => w.bool(false),
    }
    Ok(())
}

fn encode_const(it: &mut Interp, w: &mut Writer, v: &Value) -> Result<(), String> {
    match v {
        Value::None => w.u8(K_NONE),
        Value::Bool(false) => w.u8(K_FALSE),
        Value::Bool(true) => w.u8(K_TRUE),
        Value::Int(i) => {
            w.u8(K_INT);
            w.iv(*i);
        }
        Value::Float(f) => {
            w.u8(K_FLOAT);
            w.f64(*f);
        }
        Value::Ellipsis => w.u8(K_ELLIPSIS),
        Value::NotImplemented => w.u8(K_NOT_IMPLEMENTED),
        Value::Obj(o) => {
            if let Kind::Code(c) = &o.kind {
                let c = c.clone();
                w.u8(K_CODE);
                return encode_code(it, w, &c);
            }
            let bytes = crate::builtins::marshalm::marshal::dump_bytes(it, v, 5).map_err(|e| msg(it, e))?;
            w.u8(K_MARSHAL);
            w.bytes(&bytes);
        }
        Value::Unbound => return Err("an unbound constant".into()),
    }
    Ok(())
}

struct Dec<'a> {
    it: &'a mut Interp,
    names: HashMap<String, Obj>,
}

impl Dec<'_> {
    fn name(&mut self, s: &str) -> Result<Obj, String> {
        if let Some(o) = self.names.get(s) {
            return Ok(o.clone());
        }
        let Value::Obj(o) = Value::str(s) else { return Err("a name that is not a str".into()) };
        self.names.insert(s.to_owned(), o.clone());
        Ok(o)
    }

    fn code(&mut self, r: &mut Reader<'_>, depth: usize) -> Result<Rc<Code>, String> {
        if depth > 200 {
            return Err("code objects nest too deeply".into());
        }
        let name = r.str()?.into();
        let qualname = r.str()?.into();
        let filename = r.str()?.into();
        let first_line = r.u32()?;
        let ops = (0..r.count()?).map(|_| read_op(r)).collect::<Result<Vec<_>, _>>()?;
        let lines = (0..r.count()?).map(|_| r.u32()).collect::<Result<Vec<_>, _>>()?;
        let consts = (0..r.count()?).map(|_| self.konst(r, depth)).collect::<Result<Vec<_>, _>>()?;
        let names = (0..r.count()?)
            .map(|_| {
                let s = r.str()?;
                self.name(s)
            })
            .collect::<Result<Vec<_>, String>>()?;
        let varnames = read_strs(r)?;
        let cellvars = read_strs(r)?;
        let freevars = read_strs(r)?;
        let argcount = r.u32()?;
        let posonly = r.u32()?;
        let kwonly = r.u32()?;
        let flags = r.u32()?;
        let cell_args = (0..r.count()?).map(|_| Ok((r.u32()?, r.u32()?))).collect::<Result<Vec<_>, String>>()?;
        let doc = if r.bool()? { Some(self.konst(r, depth)?) } else { None };
        if lines.len() != ops.len() {
            return Err("line table length differs from the code".into());
        }
        Ok(Rc::new(Code {
            name,
            qualname,
            filename,
            first_line,
            ops,
            lines,
            consts,
            names,
            varnames,
            cellvars,
            freevars,
            argcount,
            posonly,
            kwonly,
            flags,
            cell_args,
            doc,
            pyobj: Default::default(),
            info: Default::default(),
            #[cfg(feature = "shared-loop")]
            shared: Default::default(),
        }))
    }

    fn konst(&mut self, r: &mut Reader<'_>, depth: usize) -> Result<Value, String> {
        Ok(match r.u8()? {
            K_NONE => Value::None,
            K_FALSE => Value::Bool(false),
            K_TRUE => Value::Bool(true),
            K_INT => Value::Int(r.iv()?),
            K_FLOAT => Value::Float(r.f64()?),
            K_ELLIPSIS => Value::Ellipsis,
            K_NOT_IMPLEMENTED => Value::NotImplemented,
            K_CODE => Value::Obj(Code::object(&self.code(r, depth + 1)?)),
            K_MARSHAL => {
                let bytes = r.bytes()?;
                let (v, n) = crate::builtins::marshalm::marshal::load_bytes(self.it, bytes, false, false).map_err(|e| msg(self.it, e))?;
                if n != bytes.len() {
                    return Err("trailing bytes after a marshalled constant".into());
                }
                v
            }
            _ => return Err("unknown constant kind".into()),
        })
    }
}

pub fn lumen_version() -> [u8; 16] {
    version_bytes(env!("CARGO_PKG_VERSION"))
}

/// The image of module code `code`, run as `filename`.
pub fn encode(it: &mut Interp, code: &Code, filename: &str) -> Result<Vec<u8>, String> {
    let mut w = Writer::new();
    encode_code(it, &mut w, code)?;
    let body = w.finish();
    vm_image::encode(&Image {
        language: Language::Python,
        fingerprint: VERSION,
        lumen_version: lumen_version(),
        entry: filename,
        protos: &body,
        lang: &[],
    })
    .map_err(str::to_owned)
}

/// The module code and filename of an image.
pub fn decode(it: &mut Interp, bytes: &[u8]) -> Result<(Rc<Code>, String), String> {
    let img = vm_image::parse(bytes)?;
    if img.language != Language::Python {
        return Err("not a Python bytecode image".into());
    }
    if img.fingerprint != VERSION || img.lumen_version != lumen_version() {
        return Err("bytecode image from another Lumen build (recompile it)".into());
    }
    let mut r = Reader::new(img.protos);
    let mut d = Dec { it, names: HashMap::new() };
    let code = d.code(&mut r, 0)?;
    if !r.is_empty() {
        return Err("trailing bytes after the module code".into());
    }
    Ok((code, img.entry.to_owned()))
}
