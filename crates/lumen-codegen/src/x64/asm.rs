//! x86-64 instruction encoding: REX/VEX prefixes, ModRM/SIB addressing, labels and fixups.
//!
//! Every jump is emitted long. At the end those whose displacements fit in 8 bits become short ones,
//! and the code after them moves up. As that only ever moves code closer together, every jump that
//! fit before still does.

pub type Label = usize;

/// A ModRM `r/m` operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RM {
    Reg(u8),
    /// `[base + index << scale + disp]`, scale as log2.
    Mem {
        base: u8,
        index: Option<(u8, u8)>,
        disp: i32,
    },
    /// `[rip + label]`
    Rip(Label),
    /// `[rip + distance]` of an address, for the loader to fill in.
    At(u64),
}

impl RM {
    pub fn mem(base: u8, disp: i32) -> RM {
        RM::Mem {
            base,
            index: None,
            disp,
        }
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Rel32,
    /// The displacement of a jump.
    Jump,
    /// That of one made short.
    Rel8,
    /// A jump-table entry: `label - base` as i32.
    Table(u32),
}

struct Fixup {
    pos: u32,
    /// From there to the address displacements are relative to (the end of the instruction).
    left: u32,
    label: u32,
    kind: Kind,
}

const UNBOUND: u32 = u32::MAX;

pub struct Asm {
    pub buf: Vec<u8>,
    labels: Vec<u32>,
    /// The labels in the order they were bound in.
    bound: Vec<u32>,
    fixups: Vec<Fixup>,
    /// Padding: from where, to a multiple of what, and with what.
    aligned: Vec<(u32, u32, u8)>,
    /// The places of the distances to addresses.
    pub near: Vec<super::Near>,
}

/// Where code went when jumps became short: from each place on, how far up it moved.
#[derive(Default)]
pub struct Moved(Vec<(u32, u32)>);

impl Moved {
    /// Where the `places`, which are in order, are now.
    pub fn follow<'a>(&self, places: impl Iterator<Item = &'a mut usize>) {
        let (mut k, mut by) = (0, 0);
        for p in places {
            while let Some(&(_, up)) = self.0.get(k).filter(|m| m.0 as usize <= *p) {
                (k, by) = (k + 1, up);
            }
            *p -= by as usize;
        }
    }
}

pub const RAX: u8 = 0;
pub const RCX: u8 = 1;
pub const RDX: u8 = 2;
pub const RSP: u8 = 4;
pub const RBP: u8 = 5;
pub const R10: u8 = 10;
pub const R11: u8 = 11;

impl Asm {
    /// With room for about `bytes` of code.
    pub fn new(bytes: usize) -> Asm {
        Asm {
            buf: Vec::with_capacity(bytes),
            labels: Vec::new(),
            bound: Vec::new(),
            fixups: Vec::new(),
            aligned: Vec::new(),
            near: Vec::new(),
        }
    }

    pub fn new_label(&mut self) -> Label {
        self.labels.push(UNBOUND);
        self.labels.len() - 1
    }

    pub fn bind(&mut self, l: Label) {
        debug_assert!(self.labels[l] == UNBOUND, "label bound twice");
        self.labels[l] = self.buf.len() as u32;
        self.bound.push(l as u32);
    }

    fn fix(&mut self, label: Label, kind: Kind, left: usize) {
        self.fixups.push(Fixup { pos: self.buf.len() as u32, left: left as u32, label: label as u32, kind });
        self.u32(0);
    }

    pub fn pos(&self) -> usize {
        self.buf.len()
    }

    pub fn byte(&mut self, b: u8) {
        self.buf.push(b);
    }

    pub fn bytes(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }

    pub fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn align(&mut self, n: usize, fill: u8) {
        self.aligned.push((self.buf.len() as u32, n as u32, fill));
        while !self.buf.len().is_multiple_of(n) {
            self.buf.push(fill);
        }
    }

    /// A jump-table entry holding `target - base`.
    pub fn table_entry(&mut self, target: Label, base: Label) {
        self.fix(target, Kind::Table(base as u32), 0);
    }

    /// Emit `[pfx] [REX] opc modrm [sib] [disp]`; `imm_len` immediate bytes must follow (they
    /// shift the end of the instruction a RIP-relative operand is measured from). `byte` marks
    /// 8-bit register operands, which need a REX prefix to name SPL/BPL/SIL/DIL.
    pub fn op(
        &mut self,
        pfx: u8,
        w: bool,
        opc: &[u8],
        reg: u8,
        rm: RM,
        byte: bool,
        imm_len: usize,
    ) {
        let (b, x) = match rm {
            RM::Reg(r) => (r >> 3, 0),
            RM::Mem { base, index, .. } => (base >> 3, index.map_or(0, |i| i.0 >> 3)),
            RM::Rip(_) | RM::At(_) => (0, 0),
        };
        let r = (reg >> 3) & 1;
        let byte_rex = byte && ((4..8).contains(&reg) || matches!(rm, RM::Reg(4..=7)));
        let at = self.buf.len();
        self.buf.resize(at + 16, 0);
        let out: &mut [u8; 16] = (&mut self.buf[at..]).try_into().expect("16 bytes");
        let mut n = 0;
        let mut put = |b: u8| {
            out[n & 15] = b;
            n += 1;
        };
        if pfx != 0 {
            put(pfx);
        }
        if w || r != 0 || x != 0 || b != 0 || byte_rex {
            put(0x40 | (w as u8) << 3 | r << 2 | (x & 1) << 1 | (b & 1));
        }
        for &b in opc {
            put(b);
        }
        self.buf.truncate(at + n);
        self.modrm(reg, rm, imm_len);
    }

    fn modrm(&mut self, reg: u8, rm: RM, imm_len: usize) {
        let reg = (reg & 7) << 3;
        match rm {
            RM::Reg(r) => self.buf.push(0xc0 | reg | (r & 7)),
            RM::Mem { base, index, disp } => {
                let b7 = base & 7;
                let md = if disp == 0 && b7 != 5 {
                    0
                } else if i8::try_from(disp).is_ok() {
                    1
                } else {
                    2
                };
                let (idx, sc) = index.unwrap_or((4, 0));
                let sib = index.is_some() || b7 == 4;
                let first = md << 6 | reg | if sib { 4 } else { b7 };
                // The bytes from the lowest up, of which the first few count.
                let disp = disp as u32 as u64;
                let (bytes, before) = if sib {
                    (first as u64 | ((sc << 6 | (idx & 7) << 3 | b7) as u64) << 8 | disp << 16, 2)
                } else {
                    (first as u64 | disp << 8, 1)
                };
                let at = self.buf.len();
                self.buf.extend_from_slice(&bytes.to_le_bytes());
                self.buf.truncate(at + before + [0, 1, 4][md as usize]);
            }
            RM::Rip(l) => {
                self.buf.push(reg | 5);
                self.fix(l, Kind::Rel32, 4 + imm_len);
            }
            RM::At(to) => {
                self.buf.push(reg | 5);
                self.near.push(super::Near { offset: self.buf.len(), to: to.wrapping_sub(4 + imm_len as u64) });
                self.u32(0);
            }
        }
    }

    /// A VEX-encoded `0F38` instruction (BMI2): `reg`, `vvvv`, `r/m`.
    pub fn vex38(&mut self, pp: u8, w: bool, opc: u8, reg: u8, vvvv: u8, rm: RM) {
        let (b, x) = match rm {
            RM::Reg(r) => (r >> 3, 0),
            RM::Mem { base, index, .. } => (base >> 3, index.map_or(0, |i| i.0 >> 3)),
            RM::Rip(_) | RM::At(_) => (0, 0),
        };
        let r = (reg >> 3) & 1;
        self.buf.push(0xc4);
        self.buf
            .push(((r ^ 1) << 7) | (((x & 1) ^ 1) << 6) | (((b & 1) ^ 1) << 5) | 0b00010);
        self.buf.push((w as u8) << 7 | ((!vvvv) & 0xf) << 3 | pp);
        self.buf.push(opc);
        self.modrm(reg, rm, 0);
    }

    pub fn jmp(&mut self, l: Label) {
        self.buf.push(0xe9);
        self.fix(l, Kind::Jump, 4);
    }

    /// `jcc` with a hardware condition code.
    pub fn jcc(&mut self, cc: u8, l: Label) {
        self.buf.extend_from_slice(&[0x0f, 0x80 + cc]);
        self.fix(l, Kind::Jump, 4);
    }

    /// Fixed-size `call rel32` or `lea`-style displacement to a label.
    pub fn rel32(&mut self, l: Label) {
        self.fix(l, Kind::Rel32, 4);
    }

    pub fn push(&mut self, r: u8) {
        if r >= 8 {
            self.buf.push(0x41);
        }
        self.buf.push(0x50 + (r & 7));
    }

    pub fn pop(&mut self, r: u8) {
        if r >= 8 {
            self.buf.push(0x41);
        }
        self.buf.push(0x58 + (r & 7));
    }

    /// `mov r64, r64`
    pub fn mov_rr(&mut self, dst: u8, src: u8) {
        self.op(0, true, &[0x89], src, RM::Reg(dst), false, 0);
    }

    /// `mov r, r/m` (64-bit when `w`).
    pub fn mov_load(&mut self, w: bool, dst: u8, rm: RM) {
        self.op(0, w, &[0x8b], dst, rm, false, 0);
    }

    /// `mov r/m, r`
    pub fn mov_store(&mut self, w: bool, src: u8, rm: RM) {
        self.op(0, w, &[0x89], src, rm, false, 0);
    }

    /// Load a 64-bit immediate into a register with the shortest encoding. `xor` clears flags,
    /// so `flags_live` forces a `mov` for zero.
    pub fn mov_imm(&mut self, dst: u8, imm: u64, flags_live: bool) {
        if imm == 0 && !flags_live {
            self.op(0, false, &[0x31], dst, RM::Reg(dst), false, 0);
        } else if imm <= u32::MAX as u64 {
            if dst >= 8 {
                self.buf.push(0x41);
            }
            self.buf.push(0xb8 + (dst & 7));
            self.u32(imm as u32);
        } else if let Ok(i) = i32::try_from(imm as i64) {
            self.op(0, true, &[0xc7], 0, RM::Reg(dst), false, 4);
            self.u32(i as u32);
        } else {
            self.buf.push(0x48 | (dst >> 3));
            self.buf.push(0xb8 + (dst & 7));
            self.u64(imm);
        }
    }

    /// Group-1 ALU with an immediate (`/digit`), choosing the 8-bit form when it fits.
    pub fn alu_imm(&mut self, w: bool, digit: u8, rm: RM, imm: i32) {
        if let Ok(b) = i8::try_from(imm) {
            self.op(0, w, &[0x83], digit, rm, false, 1);
            self.buf.push(b as u8);
        } else {
            self.op(0, w, &[0x81], digit, rm, false, 4);
            self.u32(imm as u32);
        }
    }

    /// A `/digit` operation of a byte and an immediate one.
    pub fn byte_imm(&mut self, opc: u8, digit: u8, rm: RM, imm: u8) {
        self.op(0, false, &[opc], digit, rm, matches!(rm, RM::Reg(4..=7)), 1);
        self.buf.push(imm);
    }

    /// `test r/m, imm` for the zero flag alone, of `bytes` bytes.
    pub fn test_imm(&mut self, bytes: u8, rm: RM, imm: i32) {
        match u8::try_from(imm) {
            Ok(mask) => self.byte_imm(0xf6, 0, rm, mask),
            Err(_) => {
                self.op(0, bytes == 8, &[0xf7], 0, rm, false, 4);
                self.u32(imm as u32);
            }
        }
    }

    pub fn ret(&mut self) {
        self.buf.push(0xc3);
    }

    /// How far label `l` is from the end of the instruction with `f`.
    fn distance(&self, f: &Fixup) -> Result<i64, String> {
        match self.labels[f.label as usize] {
            UNBOUND => Err("x64: unbound label".into()),
            to => Ok(to as i64 - (f.pos + f.left) as i64),
        }
    }

    /// Resolve every fixup, with jumps made short that can be if `shorten`. Returns where code went.
    pub fn finish(&mut self, shorten: bool) -> Result<Moved, String> {
        let moved = if shorten { self.shorten()? } else { Moved::default() };
        for f in &self.fixups {
            let at = f.pos as usize;
            let d = self.distance(f)?;
            let d = match f.kind {
                Kind::Rel8 => {
                    self.buf[at] = i8::try_from(d).map_err(|_| "x64: short jump out of range")? as u8;
                    continue;
                }
                Kind::Rel32 | Kind::Jump => i32::try_from(d).map_err(|_| "x64: displacement out of range")?,
                Kind::Table(base) => {
                    let base = self.labels[base as usize];
                    if base == UNBOUND {
                        return Err("x64: unbound label".into());
                    }
                    self.labels[f.label as usize].wrapping_sub(base) as i32
                }
            };
            self.buf[at..at + 4].copy_from_slice(&d.to_le_bytes());
        }
        Ok(moved)
    }

    fn shorten(&mut self) -> Result<Moved, String> {
        for k in 0..self.fixups.len() {
            let f = &self.fixups[k];
            if matches!(f.kind, Kind::Jump) && i8::try_from(self.distance(f)?).is_ok() {
                self.fixups[k].kind = Kind::Rel8;
            }
        }
        let mut moved: Vec<(u32, u32)> = Vec::new();
        // What is before `from` has moved, to before `to`.
        let (mut from, mut to) = (0usize, 0usize);
        let mut padding = self.aligned.iter().peekable();
        let mut fixups = self.fixups.iter_mut().peekable();
        let buf = &mut self.buf;
        let up = |buf: &mut Vec<u8>, from: &mut usize, to: &mut usize, end: usize| {
            if from != to {
                buf.copy_within(*from..end, *to);
            }
            *to += end - *from;
            *from = end;
        };
        loop {
            let pad = padding.peek().map_or(u32::MAX, |p| p.0);
            // (Nothing is both, and padding comes before what is after it.)
            if fixups.peek().is_some_and(|f| f.pos < pad) {
                let f = fixups.next().expect("one more");
                let pos = f.pos as usize;
                if !matches!(f.kind, Kind::Rel8) {
                    f.pos -= (from - to) as u32;
                    continue;
                }
                // `jmp` has one byte before its displacement, and `jcc` two.
                let (start, short) = match buf[pos - 1] {
                    0xe9 => (pos - 1, 0xeb),
                    cc => (pos - 2, cc - 0x10),
                };
                up(buf, &mut from, &mut to, start);
                buf[to] = short;
                f.pos = to as u32 + 1;
                f.left = 1;
                to += 2;
                from = pos + 4;
                moved.push((from as u32, (from - to) as u32));
            } else if let Some(&(at, n, fill)) = padding.next() {
                up(buf, &mut from, &mut to, at as usize);
                from = from.next_multiple_of(n as usize);
                let end = to.next_multiple_of(n as usize);
                buf[to..end].fill(fill);
                to = end;
                moved.push((from as u32, (from - to) as u32));
            } else {
                break;
            }
        }
        let end = buf.len();
        up(buf, &mut from, &mut to, end);
        buf.truncate(to);
        let moved = Moved(moved);
        let (mut k, mut by) = (0, 0);
        for &l in &self.bound {
            let p = &mut self.labels[l as usize];
            while let Some(&(_, up)) = moved.0.get(k).filter(|m| m.0 <= *p) {
                (k, by) = (k + 1, up);
            }
            *p -= by;
        }
        Ok(moved)
    }
}
