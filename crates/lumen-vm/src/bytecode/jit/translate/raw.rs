//! Calls of natives on plain words (`Lang::raw_entry`): where the interpreter saw a call site call one
//! native that takes and returns numbers and booleans, native code compares the called value with it,
//! takes the arguments out of their values and calls the native's entry itself.

use super::*;
use crate::bytecode::jit::NativeUse;
use lumen_common::native::raw::{Raw, RawEntry};

/// Integers from the least on, `span` of them.
struct Range {
    least: i64,
    span: i64,
}

/// The integers a float holds exactly, all those below them too.
const EXACT: i64 = 1 << 53;

impl<L: Lang> Tr<'_, '_, L> {
    /// The call at `pc` of `R(a)` with `n` arguments, whose result is wanted unless `!want`, when the
    /// site called one native with a raw entry so far; `used` are the registers a call reads.
    pub(super) fn raw_call(&mut self, pc: usize, a: usize, n: usize, want: bool, used: &RegSet) -> bool {
        if self.aot || !L::RAW_ENTRIES || self.outer.is_some() || self.var(a).is_some() {
            return false;
        }
        let Some(site) = self.p.jit.native_at(pc) else { return false };
        let NativeUse::Raw(entry) = site.what else { return false };
        // The register of the native, and the first argument behind it.
        let at = a + site.by.is_some() as usize;
        let (first, given) = (at + 1, n + a - at);
        if !entry.takes(given) || at != a && self.var(at).is_some()
            || !(0..given).all(|k| self.may_be(first + k, entry.arg(k)))
        {
            return false;
        }

        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        for (r, (tag, word)) in site.by.map(|w| (a, w)).into_iter().chain([(at, site.word)]) {
            let t = self.tag(r);
            let same = self.is_tag(t, tag);
            self.guard_or(same, slow);
            let s = self.slots();
            let have = self.fb.load(HANDLE_AS_I64, s, Self::roff(r) + PAYLOAD);
            let wanted = self.i64c(word as i64);
            let same = self.fb.icmp(IntCC::Eq, have, wanted);
            self.guard_or(same, slow);
        }
        self.pin(site.pin);

        let words: Vec<V> = (0..given).map(|k| self.raw_word(first + k, entry.arg(k), slow)).collect();
        let offset = self.ptrc(self.lay.t_raw as i64);
        let area = self.fb.binary(BinaryOp::Iadd, self.th, offset);
        for (k, word) in words.into_iter().enumerate() {
            self.fb.store(MemKind::I64, area, word, 8 * k as i32);
        }
        let f = self.helper(entry.call as usize, &[PTR, PTR], Some(Type::I32));
        let count = self.ptrc(given as i64);
        let failed = self.fb.call_fn(f, &[area, count])[0];
        let zero = self.i32c(0);
        let ok = self.fb.icmp(IntCC::Eq, failed, zero);
        let (done, bad) = (self.fb.create_block(), self.fb.create_block());
        self.fb.brif(ok, done, &[], bad, &[]);
        self.fb.switch_to_block(bad);
        self.fb.mark_cold();
        let st = self.call_pc(helpers::h_raw_end::<L> as helpers::H2<L> as usize, pc, Some(1));
        self.status(st, pc);
        self.fb.jump(join, &[]);

        self.fb.switch_to_block(done);
        if let Some(flag) = L::RAW_FLAG {
            let flag = self.ptrc(flag() as i64);
            let set = self.fb.load(MemKind::I32U8, flag, 0);
            let (due, on) = (self.fb.create_block(), self.fb.create_block());
            self.fb.brif(set, due, &[], on, &[]);
            self.fb.switch_to_block(due);
            self.fb.mark_cold();
            let st = self.call_pc(helpers::h_raw_after::<L> as helpers::H1<L> as usize, pc, None);
            self.status(st, pc);
            self.fb.jump(on, &[]);
            self.fb.switch_to_block(on);
        }
        if want {
            self.raw_result(pc, (a, first, n), &entry, area, join);
        } else {
            self.math_window(a, first..a + 1 + n, n);
            self.fb.jump(join, &[]);
        }

        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        if !self.skip(pc) {
            self.sync_set(used);
            let st = self.call_pc(helpers::h_call::<L> as helpers::H1<L> as usize, pc, None);
            self.status(st, pc);
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        true
    }

    /// Whether floats are all the numbers the language has.
    pub(super) fn floats_only(&self) -> bool {
        self.spec.int_tag.is_none()
    }

    /// Whether what is known of `R(r)` allows it to be a `raw`.
    fn may_be(&self, r: usize, raw: Raw) -> bool {
        match (self.var(r), self.kind(r)) {
            (None, _) => true,
            (Some(_), Kind::Bool) => raw == Raw::Bool,
            (Some(_), Kind::Int) => raw != Raw::Bool,
            // Only where a float stands for an integer.
            (Some(_), Kind::Num) => raw == Raw::F64 || self.floats_only() && raw != Raw::Bool,
            _ => false,
        }
    }

    /// The word of argument `R(r)`; `miss` when the ordinary call has to convert it, or to refuse it.
    fn raw_word(&mut self, r: usize, raw: Raw, miss: Block) -> V {
        let var = self.var(r);
        let int = var.is_some() && self.kind(r) == Kind::Int;
        if raw == Raw::Bool {
            let b = match var {
                Some(v) => self.fb.use_var(v),
                None => {
                    let t = self.tag(r);
                    let ok = self.is_tag(t, <L::Value as VmValue>::BOOL_TAG);
                    self.guard_or(ok, miss);
                    let s = self.slots();
                    self.fb.load(MemKind::I32U8, s, Self::roff(r) + Self::BOOL)
                }
            };
            return self.fb.convert(ConvOp::Uext, Type::I64, b);
        }
        let float = raw == Raw::F64;
        if float && var.is_none() && !self.floats_only() {
            return self.raw_float(r, miss);
        }
        // An integer, unboxed or in a slot with a tag of its own.
        if int || var.is_none() && !self.floats_only() {
            let i = match var {
                Some(v) => self.int_val(r, v),
                None => {
                    let t = self.tag(r);
                    let tag = self.int_tag();
                    let ok = self.is_tag(t, tag);
                    self.guard_or(ok, miss);
                    self.payload_i64(r)
                }
            };
            if float {
                let x = self.fb.convert(ConvOp::FromSint, Type::F64, i);
                return self.fb.convert(ConvOp::Bitcast, Type::I64, x);
            }
            self.raw_range(i, raw, false, miss);
            return i;
        }
        let x = match var {
            Some(v) => self.fb.use_var(v),
            None => {
                let t = self.tag(r);
                let tag = self.spec.num_tag;
                let ok = self.is_tag(t, tag);
                self.guard_or(ok, miss);
                if float {
                    return self.payload_i64(r);
                }
                self.payload_f64(r)
            }
        };
        self.float_word(x, raw, miss)
    }

    /// The word of the argument `x`, a float, for a number that `raw` holds.
    pub(super) fn float_word(&mut self, x: V, raw: Raw, miss: Block) -> V {
        if raw == Raw::F64 {
            return self.fb.convert(ConvOp::Bitcast, Type::I64, x);
        }
        let i = self.fb.convert(ConvOp::ToSintSat, Type::I64, x);
        let back = self.fb.convert(ConvOp::FromSint, Type::F64, i);
        let whole = self.fb.fcmp(FloatCC::Eq, back, x);
        self.guard_or(whole, miss);
        self.raw_range(i, raw, true, miss);
        i
    }

    /// The bits of the float that the number in the slot of `R(r)` is, an integer or a float.
    fn raw_float(&mut self, r: usize, miss: Block) -> V {
        let (whole, other, done) = (self.fb.create_block(), self.fb.create_block(), self.fb.create_block());
        let bits = self.fb.append_block_param(done, Type::I64);
        let (t, tag) = (self.tag(r), self.int_tag());
        let int = self.is_tag(t, tag);
        self.fb.brif(int, whole, &[], other, &[]);

        self.fb.switch_to_block(whole);
        let i = self.payload_i64(r);
        let x = self.fb.convert(ConvOp::FromSint, Type::F64, i);
        let x = self.fb.convert(ConvOp::Bitcast, Type::I64, x);
        self.fb.jump(done, &[x]);

        self.fb.switch_to_block(other);
        let ok = self.is_tag(t, self.spec.num_tag);
        self.fb.guard(ok, miss);
        let x = self.payload_i64(r);
        self.fb.jump(done, &[x]);

        self.fb.switch_to_block(done);
        bits
    }

    /// Miss unless `i` is an integer that `raw` holds, and, when it was a float, one below which no
    /// float skips any.
    fn raw_range(&mut self, i: V, raw: Raw, float: bool, miss: Block) {
        let range = match raw {
            Raw::I32 => Range { least: i32::MIN as i64, span: 1 << 32 },
            Raw::U32 => Range { least: 0, span: 1 << 32 },
            Raw::U64 if float => Range { least: 0, span: EXACT },
            Raw::U64 => Range { least: 0, span: i64::MIN },
            Raw::I64 if float => Range { least: 1 - EXACT, span: 2 * EXACT - 1 },
            _ => return,
        };
        let least = self.i64c(range.least);
        let from = self.fb.binary(BinaryOp::Isub, i, least);
        let span = self.i64c(range.span);
        let ok = self.fb.icmp(IntCC::Ult, from, span);
        self.guard_or(ok, miss);
    }

    /// Make the word the entry left the value of `R(a)`, clear the call window and go to `join`.
    fn raw_result(&mut self, pc: usize, (a, first, n): (usize, usize, usize), entry: &RawEntry, area: V, join: Block) {
        match entry.ret {
            Raw::Void => {
                self.math_window(a, first..a + 1 + n, n);
                if L::UNIT_TAG != self.spec.nil_tag {
                    self.store_tag(a, L::UNIT_TAG);
                }
            }
            Raw::F64 => {
                let x = self.fb.load(MemKind::F64, area, 0);
                self.math_window(a, first..a + 1 + n, n);
                self.raw_num(a, x);
            }
            Raw::Bool => {
                let word = self.fb.load(MemKind::I64, area, 0);
                let b = self.fb.convert(ConvOp::Wrap, Type::I32, word);
                self.math_window(a, first..a + 1 + n, n);
                self.raw_bool(a, b);
            }
            raw @ (Raw::I32 | Raw::U32 | Raw::I64 | Raw::U64) => {
                let i = self.fb.load(MemKind::I64, area, 0);
                if matches!(raw, Raw::I64 | Raw::U64) {
                    // Which value an integer is that no float holds is the language's to say, where
                    // floats are all it has; so is one past the signed integers.
                    let range = match raw {
                        _ if self.floats_only() => Range { least: 1 - EXACT, span: 2 * EXACT - 1 },
                        Raw::U64 => Range { least: 0, span: i64::MIN },
                        _ => Range { least: 0, span: 0 },
                    };
                    if range.span != 0 {
                        let (fits, wide) = (self.fb.create_block(), self.fb.create_block());
                        let least = self.i64c(range.least);
                        let from = self.fb.binary(BinaryOp::Isub, i, least);
                        let span = self.i64c(range.span);
                        let ok = self.fb.icmp(IntCC::Ult, from, span);
                        self.fb.brif(ok, fits, &[], wide, &[]);
                        self.fb.switch_to_block(wide);
                        self.fb.mark_cold();
                        let st = self.call_pc(helpers::h_raw_end::<L> as helpers::H2<L> as usize, pc, Some(0));
                        self.status(st, pc);
                        self.fb.jump(join, &[]);
                        self.fb.switch_to_block(fits);
                    }
                }
                self.math_window(a, first..a + 1 + n, n);
                if self.floats_only() {
                    let x = self.fb.convert(ConvOp::FromSint, Type::F64, i);
                    self.raw_num(a, x);
                } else {
                    self.raw_int(a, i);
                }
            }
        }
        self.fb.jump(join, &[]);
    }
}
