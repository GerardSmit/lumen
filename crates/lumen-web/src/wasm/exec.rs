//! A bytecode interpreter for the decoded [`Module`]. Stack machine with structured control flow
//! (block/loop/if resolved to jump targets by a one-time label scan). Covers the MVP numeric,
//! comparison, conversion, variable, memory, and call opcodes, plus sign-extension, saturating
//! truncation, bulk-memory (0xFC) and exception-handling ops. Traps (OOB, divide-by-zero,
//! unreachable, indirect-call type mismatch) surface as [`Abort::Trap`] → a JS
//! `WebAssembly.RuntimeError`, thrown exceptions as [`Abort::Throw`].

use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::rc::Rc;

use lumen_js::embed::{SharedBufferHandle, Value};

use super::exn::{self, Abort, CatchArm, Eh, Exn, Handlers};
use super::parse::{FuncType, MAX_MEMORY_PAGES, MAX_TABLE_SIZE, Module, ValType};

pub const PAGE_SIZE: usize = 65536;

pub enum Val {
    I32(i32),
    I64(i64),
    F32(f32),
    F64(f64),
    /// A function's store address, or the null of any reference type.
    Ref(Option<u32>),
    /// A non-null host reference (`externref`).
    Extern(Value),
    /// A non-null `exnref`.
    Exn(Rc<Exn>),
    /// A `v128` as its low and high 64 bits (24-byte values keep the scalar stack compact).
    V128([u64; 2]),
}

const _: () = assert!(std::mem::size_of::<Val>() <= 24);

impl Clone for Val {
    #[inline(always)]
    fn clone(&self) -> Val {
        match self {
            Val::Extern(value) => Val::Extern(value.clone()),
            Val::Exn(exn) => Val::Exn(Rc::clone(exn)),
            // SAFETY: the other variants are plain data, so a bitwise copy is a clone. One branch and
            // a fixed-size copy keep `local.get` as fast as for a `Copy` type.
            _ => unsafe { std::ptr::read(self) },
        }
    }
}

impl std::fmt::Debug for Val {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Val::I32(v) => write!(f, "I32({v})"),
            Val::I64(v) => write!(f, "I64({v})"),
            Val::F32(v) => write!(f, "F32({v})"),
            Val::F64(v) => write!(f, "F64({v})"),
            Val::Ref(v) => write!(f, "Ref({v:?})"),
            Val::Extern(_) => f.write_str("Extern(..)"),
            Val::Exn(exn) => write!(f, "{exn:?}"),
            Val::V128(v) => write!(f, "V128({v:?})"),
        }
    }
}

impl Val {
    pub fn i32(&self) -> i32 {
        match *self {
            Val::I32(v) => v,
            _ => 0,
        }
    }
    pub fn i64(&self) -> i64 {
        match *self {
            Val::I64(v) => v,
            _ => 0,
        }
    }
    pub fn f32(&self) -> f32 {
        match *self {
            Val::F32(v) => v,
            _ => 0.0,
        }
    }
    pub fn f64(&self) -> f64 {
        match *self {
            Val::F64(v) => v,
            _ => 0.0,
        }
    }
    pub fn v128(&self) -> u128 {
        match *self {
            Val::V128([lo, hi]) => lo as u128 | (hi as u128) << 64,
            _ => 0,
        }
    }
    pub fn from_v128(v: u128) -> Val {
        Val::V128([v as u64, (v >> 64) as u64])
    }
    /// Raw bits as native code stores them: integers and floats zero-extended to 64 bits,
    /// functions as their address, and everything else as null (`u64::MAX`).
    pub fn to_bits(&self) -> u64 {
        match *self {
            Val::I32(v) => v as u32 as u64,
            Val::I64(v) => v as u64,
            Val::F32(v) => v.to_bits() as u64,
            Val::F64(v) => v.to_bits(),
            Val::Ref(r) => r.map_or(u64::MAX, |i| i as u64),
            Val::V128([lo, _]) => lo,
            Val::Extern(_) | Val::Exn(_) => u64::MAX,
        }
    }
    pub fn from_bits(t: ValType, b: u64) -> Val {
        match t {
            ValType::I32 => Val::I32(b as u32 as i32),
            ValType::I64 => Val::I64(b as i64),
            ValType::F32 => Val::F32(f32::from_bits(b as u32)),
            ValType::F64 => Val::F64(f64::from_bits(b)),
            ValType::V128 => Val::V128([b, 0]),
            ValType::FuncRef
            | ValType::ExternRef
            | ValType::AnyRef
            | ValType::EqRef
            | ValType::ExnRef
            | ValType::NoExnRef => Val::Ref((b != u64::MAX).then_some(b as u32)),
        }
    }
    pub fn ty(&self) -> ValType {
        match self {
            Val::I32(_) => ValType::I32,
            Val::I64(_) => ValType::I64,
            Val::F32(_) => ValType::F32,
            Val::F64(_) => ValType::F64,
            Val::Ref(_) => ValType::FuncRef,
            Val::Extern(_) => ValType::ExternRef,
            Val::Exn(_) => ValType::ExnRef,
            Val::V128(_) => ValType::V128,
        }
    }
    pub fn default_for(t: ValType) -> Val {
        match t {
            ValType::I32 => Val::I32(0),
            ValType::I64 => Val::I64(0),
            ValType::F32 => Val::F32(0.0),
            ValType::F64 => Val::F64(0.0),
            ValType::V128 => Val::V128([0, 0]),
            _ => Val::Ref(None),
        }
    }
}

/// A callable in the store: a wasm function (with the index of its defining instance, for context)
/// or an imported host function (by id).
pub enum FuncEntity {
    Wasm {
        compiled: Rc<Compiled>,
        instance: usize,
    },
    Host {
        id: usize,
        ty: FuncType,
    },
}

impl FuncEntity {
    pub fn ty(&self) -> FuncType {
        match self {
            FuncEntity::Wasm { compiled, .. } => compiled.ty.clone(),
            FuncEntity::Host { ty, .. } => ty.clone(),
        }
    }
}

pub struct Compiled {
    pub ty: FuncType,
    pub locals: Vec<ValType>,
    pub code: Vec<u8>,
    pub labels: HashMap<usize, Label>,
}

pub struct Label {
    pub else_ip: Option<usize>,
    pub end_ip: usize,
    /// Of a `try` or `try_table`.
    pub handlers: Option<Handlers>,
}

/// A table entity: funcref slots holding store function addresses (so a table can reference
/// functions from any instance — the basis for imported/shared tables).
pub struct TableEntity {
    pub elems: Vec<Option<usize>>,
    pub max: Option<u32>,
}

pub struct MemEntity {
    pub bytes: LinearMem,
    pub max: Option<u32>,
    pub shared: bool,
    /// Incremented for every successful `memory.grow`, including a zero-page grow, so JS buffer
    /// objects are refreshed even when their captured byte length does not change.
    pub generation: u64,
}

impl MemEntity {
    /// Grow by `delta` pages; returns the previous page count, or -1 on failure.
    pub fn grow(&mut self, delta: i32) -> i32 {
        if delta < 0 {
            return -1;
        }
        let old_pages = (self.bytes.len() / PAGE_SIZE) as u32;
        let new_pages = old_pages.saturating_add(delta as u32);
        if self.max.is_some_and(|max| new_pages > max) || new_pages > MAX_MEMORY_PAGES {
            return -1;
        }
        // The largest legal wasm32 page count represents 4 GiB, which
        // cannot be encoded as a byte length on a 32-bit host.
        let Some(len) = (new_pages as usize).checked_mul(PAGE_SIZE) else { return -1 };
        if !self.bytes.resize(len, 0) {
            return -1;
        }
        self.generation = self.generation.wrapping_add(1);
        old_pages as i32
    }
}

/// JS views keep a backing owner alive. Shared buffers and native code use
/// fixed-base reservations. Interpreted, unshared buffers may move on grow
/// because the JS bridge detaches their old views before returning to JS.
pub struct LinearMem {
    backing: LinearBacking,
    base: *mut u8,
    len: usize,
    guarded: bool,
}

enum LinearBacking {
    #[cfg(feature = "jit")]
    Region(Rc<lumen_codegen::guard::Region>),
    #[cfg(not(feature = "jit"))]
    Heap(Rc<std::cell::UnsafeCell<Vec<u8>>>),
    Shared(SharedBufferHandle),
}

impl LinearMem {
    #[cfg(feature = "jit")]
    pub fn new(len: usize, max_pages: Option<u32>) -> Result<LinearMem, String> {
        use lumen_codegen::guard::{FULL_RESERVATION, Region, install};
        if len > isize::MAX as usize {
            return Err("wasm: linear memory exceeds host slice size".into());
        }
        let full = cfg!(target_arch = "x86_64") && install();
        let region = full
            .then(|| Region::reserve(FULL_RESERVATION))
            .flatten()
            .map(|r| (r, true))
            .or_else(|| {
                let max = max_pages
                    .map_or(1u64 << 32, |m| m as u64 * PAGE_SIZE as u64)
                    .min(isize::MAX as u64) as usize;
                let max = max.max(len);
                Region::reserve(max.max(PAGE_SIZE)).map(|r| (r, false))
            });
        let (region, guarded) = region.ok_or("wasm: cannot reserve linear memory")?;
        if !region.commit(len) {
            return Err("wasm: cannot commit linear memory".into());
        }
        Ok(LinearMem {
            base: region.base(),
            backing: LinearBacking::Region(Rc::new(region)),
            len,
            guarded,
        })
    }

    #[cfg(not(feature = "jit"))]
    pub fn new(len: usize, _max_pages: Option<u32>) -> Result<LinearMem, String> {
        Self::heap(len, &[])
    }

    // Replace the owner only after successfully copying the old prefix.
    #[cfg(not(feature = "jit"))]
    fn heap(len: usize, old: &[u8]) -> Result<LinearMem, String> {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(len).map_err(|_| "wasm: cannot allocate linear memory")?;
        bytes.extend_from_slice(old);
        bytes.resize(len, 0);
        Ok(LinearMem {
            base: bytes.as_mut_ptr(),
            backing: LinearBacking::Heap(Rc::new(std::cell::UnsafeCell::new(bytes))),
            len,
            guarded: false,
        })
    }

    /// A bounded shared linear memory over a genuine engine SharedArrayBuffer backing. The
    /// handle must already have reserved the declared maximum so its base never moves.
    pub fn new_shared(handle: SharedBufferHandle) -> Result<LinearMem, String> {
        let len = handle.byte_len();
        if handle.max_len() < len || handle.current_len() != len {
            return Err("wasm: invalid shared memory backing".into());
        }
        // SAFETY: the constructor reserved the maximum before handing the handle to Wasm.
        let base = unsafe { handle.as_mut_ptr() };
        Ok(LinearMem {
            base,
            backing: LinearBacking::Shared(handle),
            len,
            guarded: false,
        })
    }

    pub fn base(&self) -> *mut u8 {
        self.base
    }

    /// Out-of-bounds accesses fault in the reserved tail (no explicit checks needed).
    pub fn guarded(&self) -> bool {
        self.guarded
    }

    /// Keeps the bytes alive (an `ArrayBuffer` viewing them holds one).
    pub fn owner(&self) -> std::rc::Rc<dyn std::any::Any> {
        match &self.backing {
            #[cfg(feature = "jit")]
            LinearBacking::Region(region) => region.clone(),
            #[cfg(not(feature = "jit"))]
            LinearBacking::Heap(bytes) => bytes.clone(),
            LinearBacking::Shared(handle) => Rc::new(handle.clone()),
        }
    }

    pub fn shared_handle(&self) -> Option<SharedBufferHandle> {
        match &self.backing {
            LinearBacking::Shared(handle) => Some(handle.clone()),
            _ => None,
        }
    }

    pub fn is_shared(&self) -> bool {
        matches!(&self.backing, LinearBacking::Shared(_))
    }

    /// Grow to `len` zero-filled bytes. On failure the backing is unchanged.
    pub fn resize(&mut self, len: usize, _fill: u8) -> bool {
        if len > isize::MAX as usize {
            return false;
        }
        if len > self.len {
            match &mut self.backing {
                #[cfg(feature = "jit")]
                LinearBacking::Region(region) => {
                    if !region.commit(len) {
                        return false;
                    }
                }
                #[cfg(not(feature = "jit"))]
                LinearBacking::Heap(_) => {
                    let Ok(grown) = Self::heap(len, self) else { return false };
                    *self = grown;
                }
                LinearBacking::Shared(handle) => {
                    if handle.grow_to(len).is_err() {
                        return false;
                    }
                }
            }
            self.len = len;
        }
        true
    }
}

impl std::ops::Deref for LinearMem {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        // SAFETY: the first `len` bytes are committed and owned by this memory.
        unsafe { std::slice::from_raw_parts(self.base(), self.len) }
    }
}

impl std::ops::DerefMut for LinearMem {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: as for `deref`.
        unsafe { std::slice::from_raw_parts_mut(self.base(), self.len) }
    }
}

/// A global's value lives in a boxed cell, so native code can address it directly and both
/// tiers see one copy.
pub struct GlobalEntity {
    ty: ValType,
    cell: Box<std::cell::UnsafeCell<[u64; 2]>>,
    /// The value when it is an `externref` or `exnref`, which have no bit form.
    held: Option<Val>,
    pub mutable: bool,
}

impl GlobalEntity {
    pub fn new(ty: ValType, val: Val, mutable: bool) -> GlobalEntity {
        let cell = Box::new(std::cell::UnsafeCell::new([0; 2]));
        let mut global = GlobalEntity {
            ty,
            cell,
            held: None,
            mutable,
        };
        global.set(val);
        global
    }
    pub fn get(&self) -> Val {
        if let Some(held) = &self.held {
            return held.clone();
        }
        let [lo, hi] = unsafe { *self.cell.get() };
        match self.ty {
            ValType::V128 => Val::V128([lo, hi]),
            ty => Val::from_bits(ty, lo),
        }
    }
    pub fn set(&mut self, v: Val) {
        *self.cell.get_mut() = match v {
            Val::V128(lanes) => lanes,
            ref other => [other.to_bits(), 0],
        };
        self.held = matches!(v, Val::Extern(_) | Val::Exn(_)).then_some(v);
    }
    pub fn ty(&self) -> ValType {
        self.ty
    }
    /// The cell's stable address.
    pub fn cell(&self) -> *mut u64 {
        self.cell.get().cast()
    }
}

/// A resolved function import: a host callback, or a function already in the store (an exported
/// wasm function, which is called directly rather than through the host).
pub enum FuncImport {
    Host(usize, FuncType),
    Store(usize),
}

/// Import values resolved by the op layer, as store addresses (for memory/table/globals — whether
/// they came from another instance or a standalone `new WebAssembly.Memory`) and host ids (for
/// imported JS functions). In module-import order per kind.
#[derive(Default)]
pub struct Imports {
    pub funcs: Vec<FuncImport>,
    pub mem_addr: Option<usize>,
    pub table_addr: Option<usize>,
    pub global_addrs: Vec<usize>,
    pub tag_addrs: Vec<usize>,
}

/// One instantiated module: index-spaces mapping its local indices to store addresses. Entities
/// themselves live in the shared [`Store`], so instances can import and share them.
pub struct Instance {
    pub module: Rc<Module>,
    pub func_addrs: Vec<usize>,
    pub table_addrs: Vec<usize>,
    pub mem_addrs: Vec<usize>,
    pub global_addrs: Vec<usize>,
    pub tag_addrs: Vec<usize>,
}

/// The shared store: flat address spaces for every instance's functions, tables, memories, globals
/// and exception tags (WebAssembly's Store). Execution and linking go through it.
#[derive(Default)]
pub struct Store {
    pub funcs: Vec<FuncEntity>,
    pub tables: Vec<TableEntity>,
    pub memories: Vec<MemEntity>,
    pub globals: Vec<GlobalEntity>,
    /// The parameter types of each exception tag. A tag's identity is its address.
    pub tags: Vec<Rc<[ValType]>>,
    pub instances: Vec<Rc<Instance>>,
    #[cfg(feature = "jit")]
    /// Native code per instance (see [`super::native`]); `None` runs it interpreted.
    pub native: Vec<Option<Box<super::native::NativeInstance>>>,
}

/// The host bridge: the op layer implements this to call imported JS functions. `results` is the
/// import's declared result types, so the host can coerce the JS return value(s) to wasm values.
/// `store` is the running store, which the host may use and replace for the duration of the call (the
/// import can re-enter wasm), and must put back before it returns.
pub trait Host {
    fn call_host(
        &mut self,
        id: usize,
        args: &[Val],
        results: &[ValType],
        store: &mut Store,
    ) -> Result<Vec<Val>, Abort>;

    /// Release shared-memory synchronization around a grow operation, which acquires the same
    /// backing lock while extending the linear memory.
    fn before_memory_grow(&mut self) {}

    /// Reacquire shared-memory synchronization after a grow operation.
    fn after_memory_grow(&mut self) {}
}

// ---- label pre-scan ---------------------------------------------------------------------------

/// Pre-compute the matching `else`/`end` position and the exception handlers of every block in a
/// function body, so branches are O(1). Requires skipping each instruction's immediates.
pub fn scan_labels(code: &[u8]) -> Result<HashMap<usize, Label>, String> {
    let mut labels = HashMap::new();
    let mut open: Vec<usize> = Vec::new();
    let mut ip = 0;
    while ip < code.len() {
        let op = code[ip];
        let start = ip;
        ip += 1;
        match op {
            0x02 | 0x03 | 0x04 | 0x06 | 0x1f => {
                // block / loop / if / try / try_table — blocktype immediate
                skip_blocktype(code, &mut ip)?;
                let handlers = match op {
                    0x06 => Some(Handlers::legacy()),
                    0x1f => Some(Handlers::read_table(code, &mut ip)?),
                    _ => None,
                };
                open.push(start);
                labels.insert(
                    start,
                    Label {
                        else_ip: None,
                        end_ip: 0,
                        handlers,
                    },
                );
            }
            0x07 | 0x19 => {
                // catch / catch_all — belong to the innermost open `try`
                let tag = if op == 0x07 {
                    Some(read_uleb(code, &mut ip)? as usize)
                } else {
                    None
                };
                match open
                    .last()
                    .and_then(|pos| labels.get_mut(pos)?.handlers.as_mut())
                {
                    Some(Handlers::Try { arms, .. }) => arms.push(CatchArm { tag, ip }),
                    _ => return Err("wasm: catch without try".into()),
                }
            }
            0x18 => {
                // delegate — also ends its `try`
                let depth = read_uleb(code, &mut ip)? as usize;
                match open.pop().and_then(|pos| labels.get_mut(&pos)) {
                    Some(Label {
                        end_ip,
                        handlers: Some(Handlers::Try { delegate, .. }),
                        ..
                    }) => {
                        *end_ip = ip;
                        *delegate = Some(depth);
                    }
                    _ => return Err("wasm: delegate without try".into()),
                }
            }
            0x05 => {
                // else — belongs to the innermost open `if`
                let pos = open.last().ok_or("wasm: else without if")?;
                if let Some(l) = labels.get_mut(pos) {
                    l.else_ip = Some(ip);
                }
            }
            0x0b => {
                // end
                let pos = open.pop().ok_or("wasm: unbalanced end")?;
                if let Some(l) = labels.get_mut(&pos) {
                    l.end_ip = ip;
                }
            }
            _ => skip_immediates(code, op, &mut ip)?,
        }
    }
    if !open.is_empty() {
        return Err("wasm: unterminated block".into());
    }
    Ok(labels)
}

/// A fixed-size immediate (a float constant's bytes).
fn imm<const N: usize>(code: &[u8], ip: &mut usize) -> Result<[u8; N], String> {
    let end = ip.checked_add(N).ok_or("wasm: truncated immediate")?;
    let b = code.get(*ip..end).ok_or("wasm: truncated immediate")?;
    *ip = end;
    Ok(b.try_into().unwrap_or([0; N]))
}

fn skip_blocktype(code: &[u8], ip: &mut usize) -> Result<(), String> {
    let b = *code.get(*ip).ok_or("wasm: truncated blocktype")?;
    if b == 0x40 || ValType::from_byte(b).is_some() {
        *ip += 1;
    } else {
        // s33 type index (signed LEB)
        read_sleb(code, ip)?;
    }
    Ok(())
}

pub(super) fn read_uleb(code: &[u8], ip: &mut usize) -> Result<u64, String> {
    let mut result = 0u64;
    let mut shift = 0;
    loop {
        let b = *code.get(*ip).ok_or("wasm: truncated LEB")?;
        *ip += 1;
        result |= ((b & 0x7f) as u64) << shift;
        if b & 0x80 == 0 {
            return Ok(result);
        }
        shift += 7;
        if shift >= 64 {
            return Err("wasm: LEB128 overflow".into());
        }
    }
}

fn read_sleb(code: &[u8], ip: &mut usize) -> Result<i64, String> {
    let mut result = 0i64;
    let mut shift = 0;
    loop {
        let b = *code.get(*ip).ok_or("wasm: truncated SLEB")?;
        *ip += 1;
        result |= ((b & 0x7f) as i64) << shift;
        shift += 7;
        if b & 0x80 == 0 {
            if shift < 64 && b & 0x40 != 0 {
                result |= -1i64 << shift;
            }
            return Ok(result);
        }
        if shift >= 64 {
            return Err("wasm: LEB128 overflow".into());
        }
    }
}

/// Advance `ip` past the immediate operands of the instruction with opcode `op`.
fn skip_immediates(code: &[u8], op: u8, ip: &mut usize) -> Result<(), String> {
    match op {
        // no immediates
        0x00 | 0x01 | 0x0a | 0x0f | 0x1a | 0x1b => Ok(()),
        // single LEB immediate (tag, branch depth, call, local/global idx, ref.func)
        0x08 | 0x09 | 0x0c | 0x0d | 0x10 | 0x20 | 0x21 | 0x22 | 0x23 | 0x24 | 0x25 | 0x26
        | 0xd2 => {
            read_uleb(code, ip)?;
            Ok(())
        }
        0x0e => {
            // br_table: vec of labels + default
            let n = read_uleb(code, ip)?;
            for _ in 0..=n {
                read_uleb(code, ip)?;
            }
            Ok(())
        }
        0x11 => {
            // call_indirect: type idx + table idx
            read_uleb(code, ip)?;
            read_uleb(code, ip)?;
            Ok(())
        }
        0x1c => {
            // typed select: vec of value types
            let n = read_uleb(code, ip)? as usize;
            *ip = ip.checked_add(n).ok_or("wasm: truncated select")?;
            Ok(())
        }
        0xd0 => {
            *ip += 1; // ref.null t
            Ok(())
        }
        0x41 => {
            read_sleb(code, ip)?; // i32.const
            Ok(())
        }
        0x42 => {
            read_sleb(code, ip)?; // i64.const
            Ok(())
        }
        0x43 => {
            *ip += 4; // f32.const
            Ok(())
        }
        0x44 => {
            *ip += 8; // f64.const
            Ok(())
        }
        // memory load/store: memarg (align + offset)
        0x28..=0x3e => {
            read_uleb(code, ip)?;
            read_uleb(code, ip)?;
            Ok(())
        }
        0x3f | 0x40 => {
            *ip += 1; // memory.size / memory.grow (reserved byte)
            Ok(())
        }
        0xfd => super::simd::skip_immediates(code, ip),
        0xfc => {
            let sub = read_uleb(code, ip)?;
            match sub {
                8 => {
                    read_uleb(code, ip)?;
                    *ip += 1;
                } // memory.init: dataidx, mem
                9 => {
                    read_uleb(code, ip)?;
                } // data.drop
                10 => {
                    *ip += 2;
                } // memory.copy: two mem indices
                11 => {
                    *ip += 1;
                } // memory.fill: mem
                12 | 14 => {
                    read_uleb(code, ip)?;
                    read_uleb(code, ip)?;
                } // table.init: elemidx, table; table.copy: two tables
                13 | 15..=17 => {
                    read_uleb(code, ip)?;
                } // elem.drop, table.grow/size/fill
                _ => {} // trunc_sat variants: no immediate
            }
            Ok(())
        }
        // everything else (numeric/comparison/etc.) has no immediate
        _ => Ok(()),
    }
}

// ---- interpreter ------------------------------------------------------------------------------

macro_rules! binop {
    ($stack:expr, $t:ident, $variant:ident, $f:expr) => {{
        let b = pop($stack)?.$t();
        let a = pop($stack)?.$t();
        $stack.push(Val::$variant($f(a, b)));
    }};
}
macro_rules! cmpop {
    ($stack:expr, $t:ident, $f:expr) => {{
        let b = pop($stack)?.$t();
        let a = pop($stack)?.$t();
        $stack.push(Val::I32(if $f(a, b) { 1 } else { 0 }));
    }};
}

pub(super) struct Ctrl<'c> {
    is_loop: bool,
    end_ip: usize,
    start_ip: usize, // for loops: branch target
    pub(super) stack_height: usize,
    arity: usize,
    pub(super) eh: Eh<'c>,
}

impl Store {
    /// Call the store function at `func_addr` with `args`; returns its results.
    pub fn invoke(
        &mut self,
        func_addr: usize,
        args: Vec<Val>,
        host: &mut dyn Host,
        depth: usize,
    ) -> Result<Vec<Val>, Abort> {
        if depth > 1024 || lumen_common::stack::exhausted() {
            return Err("wasm: call stack exhausted".into());
        }
        #[cfg(feature = "jit")]
        if let Some(FuncEntity::Wasm { instance, .. }) = self.funcs.get(func_addr) {
            let instance = *instance;
            if let Some(r) = super::native::invoke(self, instance, func_addr, &args, host, depth) {
                return r;
            }
        }
        // Host functions run immediately; wasm functions run below, in their defining instance's
        // context. `inst`/`compiled` are cloned Rcs so the loop can borrow `self` (the store)
        // mutably for entity access without conflicting.
        let (compiled, inst) = match self
            .funcs
            .get(func_addr)
            .ok_or("wasm: bad function index")?
        {
            FuncEntity::Host { id, ty } => {
                let (id, nres) = (*id, ty.results.len());
                let results = ty.results.clone();
                let r = host.call_host(id, &args, &results, self)?;
                if r.len() != nres {
                    return Err("wasm: host function returned wrong arity".into());
                }
                return Ok(r);
            }
            FuncEntity::Wasm { compiled, instance } => (
                compiled.clone(),
                self.instances
                    .get(*instance)
                    .ok_or("wasm: function of an uninstantiated module")?
                    .clone(),
            ),
        };
        let mem_addr = inst.mem_addrs.first().copied();

        // Locals = params (from args) then declared locals (zeroed).
        let mut locals: Vec<Val> = args;
        for &lt in &compiled.locals {
            locals.push(Val::default_for(lt));
        }

        let mut stack: Vec<Val> = Vec::new();
        let code = &compiled.code;
        // The function body has its own implicit return label.
        let mut ctrl = vec![Ctrl {
            is_loop: false,
            end_ip: code.len(),
            start_ip: 0,
            stack_height: 0,
            arity: compiled.ty.results.len(),
            eh: Eh::None,
        }];
        let labels = &compiled.labels;
        let mut ip = 0;

        // Continue with the results of a call, or at the handler of the exception it threw.
        macro_rules! finish_call {
            ($result:expr) => {
                match $result {
                    Ok(results) => stack.extend(results),
                    Err(Abort::Throw(exn)) => {
                        ip = exn::unwind(exn, &mut ctrl, &mut stack, &inst.tag_addrs)?;
                    }
                    Err(abort) => return Err(abort),
                }
            };
        }

        loop {
            if ip >= code.len() {
                break;
            }
            let op = code[ip];
            let op_start = ip;
            ip += 1;
            match op {
                0x00 => return Err("wasm: unreachable executed".into()),
                0x01 => {} // nop
                0x02 | 0x03 | 0x04 | 0x06 | 0x1f => {
                    // block / loop / if / try / try_table
                    let (params, results) = block_arity(&inst.module, code, &mut ip)?;
                    let label = labels.get(&op_start).ok_or("wasm: unscanned block")?;
                    if let Some(Handlers::Table { body, .. }) = &label.handlers {
                        ip = *body;
                    }
                    if op == 0x04 {
                        let cond = pop(&mut stack)?.i32();
                        if cond == 0 {
                            // jump to else (if any) or past end
                            match label.else_ip {
                                Some(e) => ip = e,
                                None => {
                                    ip = label.end_ip;
                                    continue;
                                }
                            }
                        }
                    }
                    ctrl.push(Ctrl {
                        is_loop: op == 0x03,
                        end_ip: label.end_ip,
                        start_ip: ip, // body start (loop branch target)
                        stack_height: stack.len().saturating_sub(params),
                        arity: if op == 0x03 { params } else { results },
                        eh: label.handlers.as_ref().map_or(Eh::None, Eh::Try),
                    });
                }
                0x05 | 0x07 | 0x19 => {
                    // else / catch / catch_all: reached only by falling out of the arm before it →
                    // jump to end
                    if let Some(c) = ctrl.pop() {
                        ip = c.end_ip;
                    }
                }
                0x0b => {
                    // end
                    if ctrl.pop().is_none() {
                        break; // function end
                    }
                }
                0x18 => {
                    // delegate: the end of a `try` that completed
                    read_uleb(code, &mut ip)?;
                    ctrl.pop();
                }
                0x08 => {
                    let t = read_uleb(code, &mut ip)? as usize;
                    let tag = *inst.tag_addrs.get(t).ok_or("wasm: bad tag index")?;
                    let arity = self.tags.get(tag).ok_or("wasm: bad tag index")?.len();
                    let start = stack
                        .len()
                        .checked_sub(arity)
                        .ok_or("wasm: stack underflow")?;
                    let exn = Exn::new(tag, stack.split_off(start));
                    ip = exn::unwind(exn, &mut ctrl, &mut stack, &inst.tag_addrs)?;
                }
                0x09 => {
                    let l = read_uleb(code, &mut ip)? as usize;
                    let frame = ctrl.len().checked_sub(l + 1).map(|i| &ctrl[i].eh);
                    let Some(Eh::Caught(exn)) = frame else {
                        return Err("wasm: rethrow outside of a catch".into());
                    };
                    let exn = Rc::clone(exn);
                    ip = exn::unwind(exn, &mut ctrl, &mut stack, &inst.tag_addrs)?;
                }
                0x0a => match pop_value(&mut stack)? {
                    Val::Exn(exn) => {
                        ip = exn::unwind(exn, &mut ctrl, &mut stack, &inst.tag_addrs)?;
                    }
                    _ => return Err("wasm: throw_ref of a null exception".into()),
                },
                0x0c => {
                    let l = read_uleb(code, &mut ip)? as usize;
                    do_branch(&mut ctrl, &mut stack, &mut ip, l)?;
                }
                0x0d => {
                    let l = read_uleb(code, &mut ip)? as usize;
                    let cond = pop(&mut stack)?.i32();
                    if cond != 0 {
                        do_branch(&mut ctrl, &mut stack, &mut ip, l)?;
                    }
                }
                0x0e => {
                    let n = read_uleb(code, &mut ip)?;
                    let mut targets =
                        Vec::with_capacity((n as usize).min(code.len().saturating_sub(ip)));
                    for _ in 0..n {
                        targets.push(read_uleb(code, &mut ip)? as usize);
                    }
                    let default = read_uleb(code, &mut ip)? as usize;
                    let idx = pop(&mut stack)?.i32();
                    let l = if (idx as usize) < targets.len() {
                        targets[idx as usize]
                    } else {
                        default
                    };
                    do_branch(&mut ctrl, &mut stack, &mut ip, l)?;
                }
                0x0f => {
                    // return
                    break;
                }
                0x10 => {
                    let f = read_uleb(code, &mut ip)? as usize;
                    let addr = *inst.func_addrs.get(f).ok_or("wasm: bad function index")?;
                    let ty = self.funcs.get(addr).ok_or("wasm: bad function index")?.ty();
                    let mut args = Vec::with_capacity(ty.params.len());
                    for _ in 0..ty.params.len() {
                        args.push(stack.pop().ok_or("wasm: stack underflow on call")?);
                    }
                    args.reverse();
                    finish_call!(self.invoke(addr, args, host, depth + 1));
                }
                0x11 => {
                    let type_idx = read_uleb(code, &mut ip)? as usize;
                    let table_idx = read_uleb(code, &mut ip)? as usize;
                    let elem = pop(&mut stack)?.i32();
                    let table_addr = *inst
                        .table_addrs
                        .get(table_idx)
                        .ok_or("wasm: bad table index")?;
                    // Table slots hold store function addresses, so an imported/shared table can
                    // dispatch to functions from any instance.
                    let addr = self.tables[table_addr]
                        .elems
                        .get(elem as usize)
                        .copied()
                        .ok_or("wasm: undefined element (indirect call)")?
                        .ok_or("wasm: uninitialized table element")?;
                    let expected = inst
                        .module
                        .types
                        .get(type_idx)
                        .ok_or("wasm: bad type index")?;
                    let actual = self
                        .funcs
                        .get(addr)
                        .ok_or("wasm: undefined element (indirect call)")?
                        .ty();
                    if !same_type(expected, &actual) {
                        return Err("wasm: indirect call type mismatch".into());
                    }
                    let mut args = Vec::with_capacity(actual.params.len());
                    for _ in 0..actual.params.len() {
                        args.push(stack.pop().ok_or("wasm: stack underflow")?);
                    }
                    args.reverse();
                    finish_call!(self.invoke(addr, args, host, depth + 1));
                }
                0x1a => {
                    stack.pop();
                } // drop
                0x1b | 0x1c => {
                    // select / typed select
                    if op == 0x1c {
                        skip_immediates(code, op, &mut ip)?;
                    }
                    let c = pop(&mut stack)?.i32();
                    let b = pop_value(&mut stack)?;
                    let a = pop_value(&mut stack)?;
                    stack.push(if c != 0 { a } else { b });
                }
                0x20 => {
                    let i = read_uleb(code, &mut ip)? as usize;
                    stack.push(locals.get(i).ok_or("wasm: bad local index")?.clone());
                }
                0x21 => {
                    let i = read_uleb(code, &mut ip)? as usize;
                    let v = stack.pop().ok_or("wasm: stack underflow")?;
                    *locals.get_mut(i).ok_or("wasm: bad local index")? = v;
                }
                0x22 => {
                    let i = read_uleb(code, &mut ip)? as usize;
                    let v = stack.last().ok_or("wasm: stack underflow")?.clone();
                    *locals.get_mut(i).ok_or("wasm: bad local index")? = v;
                }
                0x23 => {
                    let i = read_uleb(code, &mut ip)? as usize;
                    let addr = *inst.global_addrs.get(i).ok_or("wasm: bad global index")?;
                    stack.push(self.globals[addr].get());
                }
                0x24 => {
                    let i = read_uleb(code, &mut ip)? as usize;
                    let addr = *inst.global_addrs.get(i).ok_or("wasm: bad global index")?;
                    let v = stack.pop().ok_or("wasm: stack underflow")?;
                    self.globals[addr].set(v);
                }
                // memory loads/stores
                0x28..=0x3e => {
                    let ma = mem_addr.ok_or("wasm: no memory")?;
                    self.mem_op(ma, op, code, &mut ip, &mut stack)?;
                }
                0x3f => {
                    ip += 1; // reserved
                    let ma = mem_addr.ok_or("wasm: no memory")?;
                    stack.push(Val::I32((self.memories[ma].bytes.len() / PAGE_SIZE) as i32));
                }
                0x40 => {
                    ip += 1;
                    let ma = mem_addr.ok_or("wasm: no memory")?;
                    let delta = pop(&mut stack)?.i32();
                    host.before_memory_grow();
                    stack.push(Val::I32(self.mem_grow(ma, delta)));
                    host.after_memory_grow();
                }
                0x41 => stack.push(Val::I32(read_sleb(code, &mut ip)? as i32)),
                0x42 => stack.push(Val::I64(read_sleb(code, &mut ip)?)),
                0x43 => {
                    stack.push(Val::F32(f32::from_le_bytes(imm(code, &mut ip)?)));
                }
                0x44 => {
                    stack.push(Val::F64(f64::from_le_bytes(imm(code, &mut ip)?)));
                }
                0xfc => {
                    self.op_fc(mem_addr, code, &mut ip, &mut stack)?;
                }
                0xfd => self.op_simd(mem_addr, code, &mut ip, &mut stack)?,
                0xd0 => {
                    ip += 1; // reference type
                    stack.push(Val::Ref(None));
                }
                0xd1 => {
                    let null = matches!(pop_value(&mut stack)?, Val::Ref(None));
                    stack.push(Val::I32(null as i32));
                }
                0xd2 => {
                    let f = read_uleb(code, &mut ip)? as usize;
                    let addr = *inst.func_addrs.get(f).ok_or("wasm: bad function index")?;
                    stack.push(Val::Ref(Some(addr as u32)));
                }
                _ => numeric(op, &mut stack)?,
            }
        }

        // Return the top `results` values.
        let nres = compiled.ty.results.len();
        let start = stack
            .len()
            .checked_sub(nres)
            .ok_or("wasm: stack underflow on return")?;
        Ok(stack.split_off(start))
    }

    /// Grow the memory at store address `mem_addr` by `delta` pages; returns the previous page
    /// count, or -1 on failure.
    pub fn mem_grow(&mut self, mem_addr: usize, delta: i32) -> i32 {
        self.memories
            .get_mut(mem_addr)
            .map_or(-1, |m| m.grow(delta))
    }

    /// Allocate a memory of `min_pages` pages; `Err` when the limits are invalid or the memory
    /// cannot be reserved (a JS `RangeError`).
    pub fn alloc_memory(&mut self, min_pages: usize, max: Option<u32>) -> Result<usize, String> {
        let limit = MAX_MEMORY_PAGES as usize;
        if min_pages > limit || max.is_some_and(|m| m as usize > limit || (m as usize) < min_pages)
        {
            return Err("wasm: invalid memory size".into());
        }
        let len = min_pages.checked_mul(PAGE_SIZE).ok_or("wasm: invalid memory size")?;
        let bytes = LinearMem::new(len, max)?;
        self.memories.push(MemEntity {
            bytes,
            max,
            shared: false,
            generation: 0,
        });
        Ok(self.memories.len() - 1)
    }

    /// Allocate a shared memory over a SharedArrayBuffer that has already reserved its maximum.
    pub fn alloc_shared_memory(
        &mut self,
        min_pages: usize,
        max: u32,
        handle: SharedBufferHandle,
    ) -> Result<usize, String> {
        let limit = MAX_MEMORY_PAGES as usize;
        if min_pages > limit || max as usize > limit || (max as usize) < min_pages {
            return Err("wasm: invalid shared memory size".into());
        }
        if min_pages.checked_mul(PAGE_SIZE) != Some(handle.byte_len())
            || (max as usize).checked_mul(PAGE_SIZE) != Some(handle.max_len())
        {
            return Err("wasm: shared memory backing does not match its limits".into());
        }
        let bytes = LinearMem::new_shared(handle)?;
        self.memories.push(MemEntity {
            bytes,
            max: Some(max),
            shared: true,
            generation: 0,
        });
        Ok(self.memories.len() - 1)
    }
    /// Allocate a table of `min` null elements; `Err` when the limits are invalid or too large.
    pub fn alloc_table(&mut self, min: usize, max: Option<u32>) -> Result<usize, String> {
        if min > MAX_TABLE_SIZE as usize || max.is_some_and(|m| (m as usize) < min) {
            return Err("wasm: invalid table size".into());
        }
        let mut elems = Vec::new();
        elems
            .try_reserve_exact(min)
            .map_err(|_| "wasm: cannot allocate table")?;
        elems.resize(min, None);
        self.tables.push(TableEntity { elems, max });
        Ok(self.tables.len() - 1)
    }
    pub fn alloc_global(&mut self, ty: ValType, val: Val, mutable: bool) -> usize {
        self.globals.push(GlobalEntity::new(ty, val, mutable));
        self.globals.len() - 1
    }
    pub fn alloc_tag(&mut self, params: &[ValType]) -> usize {
        self.tags.push(params.into());
        self.tags.len() - 1
    }

    /// Link `module` against resolved `imports` into a new instance; returns its index in
    /// `self.instances`. Allocates the module's defined functions/memory/tables/globals into the
    /// store, references imported entities by address, and runs element/data segments.
    pub fn instantiate(&mut self, module: Rc<Module>, imports: Imports) -> Result<usize, String> {
        let inst_idx = self.instances.len();
        let mut func_addrs = Vec::new();
        let mut table_addrs = Vec::new();
        let mut mem_addrs = Vec::new();
        let mut global_addrs = Vec::new();
        let mut tag_addrs = Vec::new();

        // Imports first (they occupy the low indices of each space).
        let mut host_funcs = imports.funcs.into_iter();
        let mut imp_tags = imports.tag_addrs.into_iter();
        let mut imp_globals = imports.global_addrs.into_iter();
        for imp in &module.imports {
            match &imp.kind {
                crate::wasm::ImportKind::Func(type_index) => {
                    match host_funcs.next().ok_or("wasm: missing function import")? {
                        FuncImport::Host(id, ty) => {
                            self.funcs.push(FuncEntity::Host { id, ty });
                            func_addrs.push(self.funcs.len() - 1);
                        }
                        FuncImport::Store(addr) => {
                            let actual = self.funcs.get(addr).ok_or("wasm: bad function import")?;
                            let expected = module
                                .types
                                .get(*type_index as usize)
                                .ok_or("wasm: bad type index")?;
                            if !same_type(expected, &actual.ty()) {
                                return Err("wasm: imported function type mismatch".into());
                            }
                            func_addrs.push(addr);
                        }
                    }
                }
                crate::wasm::ImportKind::Table(_) => {
                    let a = imports.table_addr.ok_or("wasm: missing table import")?;
                    if a >= self.tables.len() {
                        return Err("wasm: bad table import".into());
                    }
                    table_addrs.push(a);
                }
                crate::wasm::ImportKind::Memory(expected) => {
                    let a = imports.mem_addr.ok_or("wasm: missing memory import")?;
                    let memory = self.memories.get(a).ok_or("wasm: bad memory import")?;
                    let actual_pages = (memory.bytes.len() / PAGE_SIZE) as u32;
                    let maximum_mismatch = expected
                        .max
                        .is_some_and(|max| memory.max.is_none_or(|actual_max| actual_max > max));
                    if memory.shared != expected.shared
                        || actual_pages < expected.min
                        || maximum_mismatch
                    {
                        return Err("wasm: memory import type mismatch".into());
                    }
                    mem_addrs.push(a);
                }
                crate::wasm::ImportKind::Global(_) => {
                    let a = imp_globals.next().ok_or("wasm: missing global import")?;
                    if a >= self.globals.len() {
                        return Err("wasm: bad global import".into());
                    }
                    global_addrs.push(a);
                }
                crate::wasm::ImportKind::Tag(type_index) => {
                    let a = imp_tags.next().ok_or("wasm: missing tag import")?;
                    let expected = module
                        .types
                        .get(*type_index as usize)
                        .ok_or("wasm: bad type index")?;
                    if self.tags.get(a).ok_or("wasm: bad tag import")?[..] != expected.params[..] {
                        return Err("wasm: imported tag does not match the expected type".into());
                    }
                    tag_addrs.push(a);
                }
            }
        }

        // Defined functions.
        for (i, &type_idx) in module.func_types.iter().enumerate() {
            let ty = module
                .types
                .get(type_idx as usize)
                .ok_or("wasm: bad type index")?
                .clone();
            let body = module.code.get(i).ok_or("wasm: missing function body")?;
            let labels = scan_labels(&body.code)?;
            self.funcs.push(FuncEntity::Wasm {
                compiled: Rc::new(Compiled {
                    ty,
                    locals: body.locals.clone(),
                    code: body.code.clone(),
                    labels,
                }),
                instance: inst_idx,
            });
            func_addrs.push(self.funcs.len() - 1);
        }
        // Defined memory (single, MVP) and tables.
        if let Some(l) = module.memories.first() {
            let a = self.alloc_memory(l.min as usize, l.max)?;
            mem_addrs.push(a);
        }
        for t in &module.tables {
            let a = self.alloc_table(t.limits.min as usize, t.limits.max)?;
            table_addrs.push(a);
        }
        for &type_idx in &module.tags {
            let ty = module
                .types
                .get(type_idx as usize)
                .ok_or("wasm: bad type index")?;
            tag_addrs.push(self.alloc_tag(&ty.params));
        }
        // Defined globals: each init expr sees the globals resolved so far (by value).
        for g in &module.globals {
            let seen: Vec<Val> = global_addrs
                .iter()
                .map(|&a| self.globals[a].get())
                .collect();
            let v = eval_const_expr(&g.init, &seen, &func_addrs)?;
            let a = self.alloc_global(g.ty.val, v, g.ty.mutable);
            global_addrs.push(a);
        }

        let inst = Rc::new(Instance {
            module: Rc::clone(&module),
            func_addrs,
            table_addrs,
            mem_addrs,
            global_addrs,
            tag_addrs,
        });
        self.instances.push(Rc::clone(&inst));
        let seen_globals: Vec<Val> = inst
            .global_addrs
            .iter()
            .map(|&a| self.globals[a].get())
            .collect();

        // Active element segments: local function indices → store func addresses.
        for seg in &module.elems {
            let offset = eval_const_expr(&seg.offset, &seen_globals, &inst.func_addrs)?.i32() as u32
                as usize;
            let table_addr = *inst
                .table_addrs
                .get(seg.table as usize)
                .ok_or("wasm: element segment references missing table")?;
            for (k, &f) in seg.func_indices.iter().enumerate() {
                let slot = offset
                    .checked_add(k)
                    .ok_or("wasm: element segment out of table bounds")?;
                let faddr = *inst
                    .func_addrs
                    .get(f as usize)
                    .ok_or("wasm: elem func index out of range")?;
                if slot >= self.tables[table_addr].elems.len() {
                    return Err("wasm: element segment out of table bounds".into());
                }
                self.tables[table_addr].elems[slot] = Some(faddr);
            }
        }
        // Active data segments.
        for seg in &module.data {
            if let Some((_mem, offset_expr)) = &seg.active {
                let offset = eval_const_expr(offset_expr, &seen_globals, &inst.func_addrs)?.i32()
                    as u32 as usize;
                let mem_addr = *inst
                    .mem_addrs
                    .first()
                    .ok_or("wasm: data segment but no memory")?;
                let mem = &mut self.memories[mem_addr].bytes;
                let end = offset
                    .checked_add(seg.bytes.len())
                    .ok_or("wasm: data offset overflow")?;
                if end > mem.len() {
                    return Err("wasm: data segment out of memory bounds".into());
                }
                mem[offset..end].copy_from_slice(&seg.bytes);
            }
        }
        #[cfg(feature = "jit")]
        {
            let shared = self.instances[inst_idx]
                .mem_addrs
                .iter()
                .any(|&addr| self.memories.get(addr).is_some_and(|memory| memory.shared));
            let native = if shared {
                None
            } else {
                super::native::build(self, inst_idx)
            };
            self.native.resize_with(inst_idx + 1, || None);
            self.native[inst_idx] = native;
        }
        Ok(inst_idx)
    }

    /// The store address of instance `inst_idx`'s export named `name`, plus its kind.
    pub fn export_addr(
        &self,
        inst_idx: usize,
        name: &str,
    ) -> Option<(crate::wasm::ExportKind, usize)> {
        let inst = self.instances.get(inst_idx)?;
        let e = inst.module.exports.iter().find(|e| e.name == name)?;
        let addr = match e.kind {
            crate::wasm::ExportKind::Func => *inst.func_addrs.get(e.index as usize)?,
            crate::wasm::ExportKind::Memory => *inst.mem_addrs.get(e.index as usize)?,
            crate::wasm::ExportKind::Table => *inst.table_addrs.get(e.index as usize)?,
            crate::wasm::ExportKind::Global => *inst.global_addrs.get(e.index as usize)?,
            crate::wasm::ExportKind::Tag => *inst.tag_addrs.get(e.index as usize)?,
        };
        Some((e.kind, addr))
    }

    pub(super) fn mem_effective_addr(
        mem_len: usize,
        code: &[u8],
        ip: &mut usize,
        stack: &mut Vec<Val>,
        size: usize,
    ) -> Result<usize, String> {
        let _align = read_uleb(code, ip)?;
        let offset = read_uleb(code, ip)? as usize;
        let base = stack.pop().ok_or("wasm: stack underflow")?.i32() as u32 as usize;
        let addr = base
            .checked_add(offset)
            .ok_or("wasm: memory address overflow")?;
        if addr.checked_add(size).is_none_or(|end| end > mem_len) {
            return Err("wasm: out of bounds memory access".into());
        }
        Ok(addr)
    }

    fn mem_op(
        &mut self,
        mem_addr: usize,
        op: u8,
        code: &[u8],
        ip: &mut usize,
        stack: &mut Vec<Val>,
    ) -> Result<(), String> {
        let mem = &mut self.memories[mem_addr].bytes;
        macro_rules! load {
            ($size:expr, $conv:expr) => {{
                let a = Self::mem_effective_addr(mem.len(), code, ip, stack, $size)?;
                let bytes = &mem[a..a + $size];
                stack.push($conv(bytes));
            }};
        }
        macro_rules! store {
            ($t:ident, $size:expr, $bytes:expr) => {{
                let v = stack.pop().ok_or("wasm: stack underflow")?.$t();
                let a = Self::mem_effective_addr(mem.len(), code, ip, stack, $size)?;
                let b = $bytes(v);
                mem[a..a + $size].copy_from_slice(&b);
            }};
        }
        match op {
            0x28 => load!(4, |b: &[u8]| Val::I32(i32::from_le_bytes(
                b.try_into().unwrap()
            ))),
            0x29 => load!(8, |b: &[u8]| Val::I64(i64::from_le_bytes(
                b.try_into().unwrap()
            ))),
            0x2a => load!(4, |b: &[u8]| Val::F32(f32::from_le_bytes(
                b.try_into().unwrap()
            ))),
            0x2b => load!(8, |b: &[u8]| Val::F64(f64::from_le_bytes(
                b.try_into().unwrap()
            ))),
            0x2c => load!(1, |b: &[u8]| Val::I32(b[0] as i8 as i32)),
            0x2d => load!(1, |b: &[u8]| Val::I32(b[0] as i32)),
            0x2e => load!(2, |b: &[u8]| Val::I32(
                i16::from_le_bytes(b.try_into().unwrap()) as i32
            )),
            0x2f => load!(2, |b: &[u8]| Val::I32(
                u16::from_le_bytes(b.try_into().unwrap()) as i32
            )),
            0x30 => load!(1, |b: &[u8]| Val::I64(b[0] as i8 as i64)),
            0x31 => load!(1, |b: &[u8]| Val::I64(b[0] as i64)),
            0x32 => load!(2, |b: &[u8]| Val::I64(
                i16::from_le_bytes(b.try_into().unwrap()) as i64
            )),
            0x33 => load!(2, |b: &[u8]| Val::I64(
                u16::from_le_bytes(b.try_into().unwrap()) as i64
            )),
            0x34 => load!(4, |b: &[u8]| Val::I64(
                i32::from_le_bytes(b.try_into().unwrap()) as i64
            )),
            0x35 => load!(4, |b: &[u8]| Val::I64(
                u32::from_le_bytes(b.try_into().unwrap()) as i64
            )),
            0x36 => store!(i32, 4, |v: i32| v.to_le_bytes()),
            0x37 => store!(i64, 8, |v: i64| v.to_le_bytes()),
            0x38 => store!(f32, 4, |v: f32| v.to_le_bytes()),
            0x39 => store!(f64, 8, |v: f64| v.to_le_bytes()),
            0x3a => store!(i32, 1, |v: i32| [(v as u8)]),
            0x3b => store!(i32, 2, |v: i32| (v as u16).to_le_bytes()),
            0x3c => store!(i64, 1, |v: i64| [(v as u8)]),
            0x3d => store!(i64, 2, |v: i64| (v as u16).to_le_bytes()),
            0x3e => store!(i64, 4, |v: i64| (v as u32).to_le_bytes()),
            _ => return Err("wasm: bad memory opcode".into()),
        }
        Ok(())
    }

    fn op_fc(
        &mut self,
        mem_addr: Option<usize>,
        code: &[u8],
        ip: &mut usize,
        stack: &mut Vec<Val>,
    ) -> Result<(), String> {
        let sub = read_uleb(code, ip)?;
        match sub {
            // saturating truncation
            0 => {
                let v = pop(stack)?.f32();
                stack.push(Val::I32(sat_i32(v as f64)));
            }
            1 => {
                let v = pop(stack)?.f32();
                stack.push(Val::I32(sat_u32(v as f64) as i32));
            }
            2 => {
                let v = pop(stack)?.f64();
                stack.push(Val::I32(sat_i32(v)));
            }
            3 => {
                let v = pop(stack)?.f64();
                stack.push(Val::I32(sat_u32(v) as i32));
            }
            4 => {
                let v = pop(stack)?.f32();
                stack.push(Val::I64(sat_i64(v as f64)));
            }
            5 => {
                let v = pop(stack)?.f32();
                stack.push(Val::I64(sat_u64(v as f64) as i64));
            }
            6 => {
                let v = pop(stack)?.f64();
                stack.push(Val::I64(sat_i64(v)));
            }
            7 => {
                let v = pop(stack)?.f64();
                stack.push(Val::I64(sat_u64(v) as i64));
            }
            10 => {
                // memory.copy
                *ip += 2;
                let mem = &mut self.memories[mem_addr.ok_or("wasm: no memory")?].bytes;
                let n = pop(stack)?.i32() as u32 as usize;
                let src = pop(stack)?.i32() as u32 as usize;
                let dst = pop(stack)?.i32() as u32 as usize;
                let in_bounds = |a: usize| a.checked_add(n).is_some_and(|end| end <= mem.len());
                if !in_bounds(src) || !in_bounds(dst) {
                    return Err("wasm: out of bounds memory.copy".into());
                }
                mem.copy_within(src..src + n, dst);
            }
            11 => {
                // memory.fill
                *ip += 1;
                let mem = &mut self.memories[mem_addr.ok_or("wasm: no memory")?].bytes;
                let n = pop(stack)?.i32() as u32 as usize;
                let val = pop(stack)?.i32() as u8;
                let dst = pop(stack)?.i32() as u32 as usize;
                if dst.checked_add(n).is_none_or(|end| end > mem.len()) {
                    return Err("wasm: out of bounds memory.fill".into());
                }
                for b in &mut mem[dst..dst + n] {
                    *b = val;
                }
            }
            other => return Err(format!("wasm: unsupported 0xfc op {other}")),
        }
        Ok(())
    }
}

pub(super) fn do_branch(
    ctrl: &mut Vec<Ctrl<'_>>,
    stack: &mut Vec<Val>,
    ip: &mut usize,
    l: usize,
) -> Result<(), String> {
    if l >= ctrl.len() {
        return Err("wasm: branch depth out of range".into());
    }
    let target_idx = ctrl.len() - 1 - l;
    let arity = ctrl[target_idx].arity;
    let height = ctrl[target_idx].stack_height;
    let is_loop = ctrl[target_idx].is_loop;
    let target_ip = if is_loop {
        ctrl[target_idx].start_ip
    } else {
        ctrl[target_idx].end_ip
    };
    // Keep the top `arity` values, drop the rest down to the label's base height.
    let start = stack
        .len()
        .checked_sub(arity)
        .ok_or("wasm: stack underflow on branch")?;
    if start < height {
        return Err("wasm: stack underflow on branch".into());
    }
    stack.drain(height..start);
    // Popping to (and including) the target frame; a loop keeps its own frame.
    ctrl.truncate(if is_loop { target_idx + 1 } else { target_idx });
    *ip = target_ip;
    Ok(())
}

/// Parse a block's type immediate and return (param_count, result_count).
fn block_arity(module: &Module, code: &[u8], ip: &mut usize) -> Result<(usize, usize), String> {
    let b = *code.get(*ip).ok_or("wasm: truncated blocktype")?;
    if b == 0x40 {
        *ip += 1;
        Ok((0, 0))
    } else if ValType::from_byte(b).is_some() {
        *ip += 1;
        Ok((0, 1))
    } else {
        let idx = read_sleb(code, ip)? as usize;
        let ty = module.types.get(idx).ok_or("wasm: bad block type index")?;
        Ok((ty.params.len(), ty.results.len()))
    }
}

fn same_type(a: &FuncType, b: &FuncType) -> bool {
    a.params == b.params && a.results == b.results
}

pub(super) fn sat_i32(v: f64) -> i32 {
    if v.is_nan() {
        0
    } else if v <= i32::MIN as f64 {
        i32::MIN
    } else if v >= i32::MAX as f64 {
        i32::MAX
    } else {
        v as i32
    }
}
pub(super) fn sat_u32(v: f64) -> u32 {
    if v.is_nan() || v <= 0.0 {
        0
    } else if v >= u32::MAX as f64 {
        u32::MAX
    } else {
        v as u32
    }
}
fn sat_i64(v: f64) -> i64 {
    if v.is_nan() {
        0
    } else if v <= i64::MIN as f64 {
        i64::MIN
    } else if v >= i64::MAX as f64 {
        i64::MAX
    } else {
        v as i64
    }
}
fn sat_u64(v: f64) -> u64 {
    if v.is_nan() || v <= 0.0 {
        0
    } else if v >= u64::MAX as f64 {
        u64::MAX
    } else {
        v as u64
    }
}

/// Numeric, comparison, and conversion opcodes (no immediates, no memory/control).
fn numeric(op: u8, stack: &mut Vec<Val>) -> Result<(), String> {
    match op {
        // i32 comparisons
        0x45 => {
            let a = pop(stack)?.i32();
            stack.push(Val::I32((a == 0) as i32));
        }
        0x46 => cmpop!(stack, i32, |a, b| a == b),
        0x47 => cmpop!(stack, i32, |a, b| a != b),
        0x48 => cmpop!(stack, i32, |a, b| a < b),
        0x49 => cmpop!(stack, i32, |a: i32, b: i32| (a as u32) < (b as u32)),
        0x4a => cmpop!(stack, i32, |a, b| a > b),
        0x4b => cmpop!(stack, i32, |a: i32, b: i32| (a as u32) > (b as u32)),
        0x4c => cmpop!(stack, i32, |a, b| a <= b),
        0x4d => cmpop!(stack, i32, |a: i32, b: i32| (a as u32) <= (b as u32)),
        0x4e => cmpop!(stack, i32, |a, b| a >= b),
        0x4f => cmpop!(stack, i32, |a: i32, b: i32| (a as u32) >= (b as u32)),
        // i64 comparisons
        0x50 => {
            let a = pop(stack)?.i64();
            stack.push(Val::I32((a == 0) as i32));
        }
        0x51 => cmpop!(stack, i64, |a, b| a == b),
        0x52 => cmpop!(stack, i64, |a, b| a != b),
        0x53 => cmpop!(stack, i64, |a, b| a < b),
        0x54 => cmpop!(stack, i64, |a: i64, b: i64| (a as u64) < (b as u64)),
        0x55 => cmpop!(stack, i64, |a, b| a > b),
        0x56 => cmpop!(stack, i64, |a: i64, b: i64| (a as u64) > (b as u64)),
        0x57 => cmpop!(stack, i64, |a, b| a <= b),
        0x58 => cmpop!(stack, i64, |a: i64, b: i64| (a as u64) <= (b as u64)),
        0x59 => cmpop!(stack, i64, |a, b| a >= b),
        0x5a => cmpop!(stack, i64, |a: i64, b: i64| (a as u64) >= (b as u64)),
        // f32 comparisons
        0x5b => cmpop!(stack, f32, |a, b| a == b),
        0x5c => cmpop!(stack, f32, |a, b| a != b),
        0x5d => cmpop!(stack, f32, |a, b| a < b),
        0x5e => cmpop!(stack, f32, |a, b| a > b),
        0x5f => cmpop!(stack, f32, |a, b| a <= b),
        0x60 => cmpop!(stack, f32, |a, b| a >= b),
        // f64 comparisons
        0x61 => cmpop!(stack, f64, |a, b| a == b),
        0x62 => cmpop!(stack, f64, |a, b| a != b),
        0x63 => cmpop!(stack, f64, |a, b| a < b),
        0x64 => cmpop!(stack, f64, |a, b| a > b),
        0x65 => cmpop!(stack, f64, |a, b| a <= b),
        0x66 => cmpop!(stack, f64, |a, b| a >= b),
        // i32 arithmetic
        0x67 => un(stack, |a: i32| a.leading_zeros() as i32)?,
        0x68 => un(stack, |a: i32| a.trailing_zeros() as i32)?,
        0x69 => un(stack, |a: i32| a.count_ones() as i32)?,
        0x6a => binop!(stack, i32, I32, |a: i32, b: i32| a.wrapping_add(b)),
        0x6b => binop!(stack, i32, I32, |a: i32, b: i32| a.wrapping_sub(b)),
        0x6c => binop!(stack, i32, I32, |a: i32, b: i32| a.wrapping_mul(b)),
        0x6d => return idiv_i32(stack, true),
        0x6e => return idiv_i32(stack, false),
        0x6f => return irem_i32(stack, true),
        0x70 => return irem_i32(stack, false),
        0x71 => binop!(stack, i32, I32, |a: i32, b: i32| a & b),
        0x72 => binop!(stack, i32, I32, |a: i32, b: i32| a | b),
        0x73 => binop!(stack, i32, I32, |a: i32, b: i32| a ^ b),
        0x74 => binop!(stack, i32, I32, |a: i32, b: i32| a.wrapping_shl(b as u32)),
        0x75 => binop!(stack, i32, I32, |a: i32, b: i32| a.wrapping_shr(b as u32)),
        0x76 => binop!(
            stack,
            i32,
            I32,
            |a: i32, b: i32| ((a as u32).wrapping_shr(b as u32)) as i32
        ),
        0x77 => binop!(stack, i32, I32, |a: i32, b: i32| a.rotate_left(b as u32)),
        0x78 => binop!(stack, i32, I32, |a: i32, b: i32| a.rotate_right(b as u32)),
        // i64 arithmetic
        0x79 => un64(stack, |a: i64| a.leading_zeros() as i64)?,
        0x7a => un64(stack, |a: i64| a.trailing_zeros() as i64)?,
        0x7b => un64(stack, |a: i64| a.count_ones() as i64)?,
        0x7c => binop!(stack, i64, I64, |a: i64, b: i64| a.wrapping_add(b)),
        0x7d => binop!(stack, i64, I64, |a: i64, b: i64| a.wrapping_sub(b)),
        0x7e => binop!(stack, i64, I64, |a: i64, b: i64| a.wrapping_mul(b)),
        0x7f => return idiv_i64(stack, true),
        0x80 => return idiv_i64(stack, false),
        0x81 => return irem_i64(stack, true),
        0x82 => return irem_i64(stack, false),
        0x83 => binop!(stack, i64, I64, |a: i64, b: i64| a & b),
        0x84 => binop!(stack, i64, I64, |a: i64, b: i64| a | b),
        0x85 => binop!(stack, i64, I64, |a: i64, b: i64| a ^ b),
        0x86 => binop!(stack, i64, I64, |a: i64, b: i64| a.wrapping_shl(b as u32)),
        0x87 => binop!(stack, i64, I64, |a: i64, b: i64| a.wrapping_shr(b as u32)),
        0x88 => binop!(
            stack,
            i64,
            I64,
            |a: i64, b: i64| ((a as u64).wrapping_shr(b as u32)) as i64
        ),
        0x89 => binop!(stack, i64, I64, |a: i64, b: i64| a.rotate_left(b as u32)),
        0x8a => binop!(stack, i64, I64, |a: i64, b: i64| a.rotate_right(b as u32)),
        // f32 arithmetic
        0x8b => unf32(stack, |a: f32| a.abs())?,
        0x8c => unf32(stack, |a: f32| -a)?,
        0x8d => unf32(stack, |a: f32| a.ceil())?,
        0x8e => unf32(stack, |a: f32| a.floor())?,
        0x8f => unf32(stack, |a: f32| a.trunc())?,
        0x90 => unf32(stack, round_ties_even_f32)?,
        0x91 => unf32(stack, |a: f32| a.sqrt())?,
        0x92 => binop!(stack, f32, F32, |a: f32, b: f32| a + b),
        0x93 => binop!(stack, f32, F32, |a: f32, b: f32| a - b),
        0x94 => binop!(stack, f32, F32, |a: f32, b: f32| a * b),
        0x95 => binop!(stack, f32, F32, |a: f32, b: f32| a / b),
        0x96 => binop!(stack, f32, F32, wasm_min_f32),
        0x97 => binop!(stack, f32, F32, wasm_max_f32),
        0x98 => binop!(stack, f32, F32, |a: f32, b: f32| a.copysign(b)),
        // f64 arithmetic
        0x99 => unf64(stack, |a: f64| a.abs())?,
        0x9a => unf64(stack, |a: f64| -a)?,
        0x9b => unf64(stack, |a: f64| a.ceil())?,
        0x9c => unf64(stack, |a: f64| a.floor())?,
        0x9d => unf64(stack, |a: f64| a.trunc())?,
        0x9e => unf64(stack, round_ties_even_f64)?,
        0x9f => unf64(stack, |a: f64| a.sqrt())?,
        0xa0 => binop!(stack, f64, F64, |a: f64, b: f64| a + b),
        0xa1 => binop!(stack, f64, F64, |a: f64, b: f64| a - b),
        0xa2 => binop!(stack, f64, F64, |a: f64, b: f64| a * b),
        0xa3 => binop!(stack, f64, F64, |a: f64, b: f64| a / b),
        0xa4 => binop!(stack, f64, F64, wasm_min_f64),
        0xa5 => binop!(stack, f64, F64, wasm_max_f64),
        0xa6 => binop!(stack, f64, F64, |a: f64, b: f64| a.copysign(b)),
        // conversions
        0xa7 => conv(stack, |v: &Val| Val::I32(v.i64() as i32))?, // i32.wrap_i64
        0xa8 => trunc(stack, |v| v.f32() as f64, I32S, |x| Val::I32(x as i32))?, // i32.trunc_f32_s
        0xa9 => trunc(
            stack,
            |v| v.f32() as f64,
            I32U,
            |x| Val::I32(x as u32 as i32),
        )?,
        0xaa => trunc(stack, |v| v.f64(), I32S, |x| Val::I32(x as i32))?,
        0xab => trunc(stack, |v| v.f64(), I32U, |x| Val::I32(x as u32 as i32))?,
        0xac => conv(stack, |v: &Val| Val::I64(v.i32() as i64))?, // i64.extend_i32_s
        0xad => conv(stack, |v: &Val| Val::I64(v.i32() as u32 as i64))?, // i64.extend_i32_u
        0xae => trunc(stack, |v| v.f32() as f64, I64S, |x| Val::I64(x as i64))?,
        0xaf => trunc(
            stack,
            |v| v.f32() as f64,
            I64U,
            |x| Val::I64(x as u64 as i64),
        )?,
        0xb0 => trunc(stack, |v| v.f64(), I64S, |x| Val::I64(x as i64))?,
        0xb1 => trunc(stack, |v| v.f64(), I64U, |x| Val::I64(x as u64 as i64))?,
        0xb2 => conv(stack, |v: &Val| Val::F32(v.i32() as f32))?,
        0xb3 => conv(stack, |v: &Val| Val::F32(v.i32() as u32 as f32))?,
        0xb4 => conv(stack, |v: &Val| Val::F32(v.i64() as f32))?,
        0xb5 => conv(stack, |v: &Val| Val::F32(v.i64() as u64 as f32))?,
        0xb6 => conv(stack, |v: &Val| Val::F32(v.f64() as f32))?,
        0xb7 => conv(stack, |v: &Val| Val::F64(v.i32() as f64))?,
        0xb8 => conv(stack, |v: &Val| Val::F64(v.i32() as u32 as f64))?,
        0xb9 => conv(stack, |v: &Val| Val::F64(v.i64() as f64))?,
        0xba => conv(stack, |v: &Val| Val::F64(v.i64() as u64 as f64))?,
        0xbb => conv(stack, |v: &Val| Val::F64(v.f32() as f64))?,
        0xbc => conv(stack, |v: &Val| Val::I32(v.f32().to_bits() as i32))?,
        0xbd => conv(stack, |v: &Val| Val::I64(v.f64().to_bits() as i64))?,
        0xbe => conv(stack, |v: &Val| Val::F32(f32::from_bits(v.i32() as u32)))?,
        0xbf => conv(stack, |v: &Val| Val::F64(f64::from_bits(v.i64() as u64)))?,
        // sign extension
        0xc0 => conv(stack, |v: &Val| Val::I32(v.i32() as i8 as i32))?,
        0xc1 => conv(stack, |v: &Val| Val::I32(v.i32() as i16 as i32))?,
        0xc2 => conv(stack, |v: &Val| Val::I64(v.i64() as i8 as i64))?,
        0xc3 => conv(stack, |v: &Val| Val::I64(v.i64() as i16 as i64))?,
        0xc4 => conv(stack, |v: &Val| Val::I64(v.i64() as i32 as i64))?,
        other => return Err(format!("wasm: unsupported opcode 0x{other:x}")),
    }
    Ok(())
}

fn un(stack: &mut Vec<Val>, f: impl Fn(i32) -> i32) -> Result<(), String> {
    let a = pop(stack)?.i32();
    stack.push(Val::I32(f(a)));
    Ok(())
}
fn un64(stack: &mut Vec<Val>, f: impl Fn(i64) -> i64) -> Result<(), String> {
    let a = pop(stack)?.i64();
    stack.push(Val::I64(f(a)));
    Ok(())
}
fn unf32(stack: &mut Vec<Val>, f: impl Fn(f32) -> f32) -> Result<(), String> {
    let a = pop(stack)?.f32();
    stack.push(Val::F32(f(a)));
    Ok(())
}
fn unf64(stack: &mut Vec<Val>, f: impl Fn(f64) -> f64) -> Result<(), String> {
    let a = pop(stack)?.f64();
    stack.push(Val::F64(f(a)));
    Ok(())
}
// Exclusive bounds for trapping float -> int truncation: valid iff lo < x < hi. f32 inputs are
// promoted to f64 first, which is exact, so one table serves both widths.
const I32S: (f64, f64) = (-2147483649.0, 2147483648.0);
const I32U: (f64, f64) = (-1.0, 4294967296.0);
const I64S: (f64, f64) = (-9223372036854777856.0, 9223372036854775808.0);
const I64U: (f64, f64) = (-1.0, 18446744073709551616.0);

fn trunc(
    stack: &mut Vec<Val>,
    get: impl Fn(&Val) -> f64,
    (lo, hi): (f64, f64),
    make: impl Fn(f64) -> Val,
) -> Result<(), String> {
    let v = pop(stack)?;
    let x = get(&v);
    if x.is_nan() {
        return Err("wasm: invalid conversion to integer".into());
    }
    if !(x > lo && x < hi) {
        return Err("wasm: integer overflow".into());
    }
    stack.push(make(x.trunc()));
    Ok(())
}

fn conv(stack: &mut Vec<Val>, f: impl Fn(&Val) -> Val) -> Result<(), String> {
    let a = pop(stack)?;
    stack.push(f(&a));
    Ok(())
}

pub(super) fn pop_value(stack: &mut Vec<Val>) -> Result<Val, String> {
    stack
        .pop()
        .ok_or_else(|| "wasm: operand stack underflow".into())
}

/// Pop an operand that is a number or vector. It owns nothing, so it is not dropped, which keeps the
/// check for that out of every numeric instruction.
#[inline(always)]
pub(super) fn pop(stack: &mut Vec<Val>) -> Result<ManuallyDrop<Val>, String> {
    pop_value(stack).map(ManuallyDrop::new)
}

// WebAssembly min/max: NaN propagates and -0 orders below +0 (Rust's `min`/`max` ignore NaN
// and leave the sign of zero unspecified).
macro_rules! wasm_minmax {
    ($name:ident, $t:ty, $min:expr) => {
        pub(super) fn $name(a: $t, b: $t) -> $t {
            if a.is_nan() || b.is_nan() {
                <$t>::NAN
            } else if a == b {
                if $min == a.is_sign_negative() { a } else { b }
            } else if (a < b) == $min {
                a
            } else {
                b
            }
        }
    };
}
wasm_minmax!(wasm_min_f32, f32, true);
wasm_minmax!(wasm_max_f32, f32, false);
wasm_minmax!(wasm_min_f64, f64, true);
wasm_minmax!(wasm_max_f64, f64, false);

// Ties-to-even rounding that keeps the sign of zero (`nearest(-0.5)` is -0.0).
pub(super) fn round_ties_even_f32(a: f32) -> f32 {
    a.round_ties_even()
}
pub(super) fn round_ties_even_f64(a: f64) -> f64 {
    a.round_ties_even()
}

fn idiv_i32(stack: &mut Vec<Val>, signed: bool) -> Result<(), String> {
    let b = pop(stack)?.i32();
    let a = pop(stack)?.i32();
    if b == 0 {
        return Err("wasm: integer divide by zero".into());
    }
    let r = if signed {
        if a == i32::MIN && b == -1 {
            return Err("wasm: integer overflow".into());
        }
        a.wrapping_div(b)
    } else {
        ((a as u32) / (b as u32)) as i32
    };
    stack.push(Val::I32(r));
    Ok(())
}
fn irem_i32(stack: &mut Vec<Val>, signed: bool) -> Result<(), String> {
    let b = pop(stack)?.i32();
    let a = pop(stack)?.i32();
    if b == 0 {
        return Err("wasm: integer divide by zero".into());
    }
    let r = if signed {
        a.wrapping_rem(b)
    } else {
        ((a as u32) % (b as u32)) as i32
    };
    stack.push(Val::I32(r));
    Ok(())
}
fn idiv_i64(stack: &mut Vec<Val>, signed: bool) -> Result<(), String> {
    let b = pop(stack)?.i64();
    let a = pop(stack)?.i64();
    if b == 0 {
        return Err("wasm: integer divide by zero".into());
    }
    let r = if signed {
        if a == i64::MIN && b == -1 {
            return Err("wasm: integer overflow".into());
        }
        a.wrapping_div(b)
    } else {
        ((a as u64) / (b as u64)) as i64
    };
    stack.push(Val::I64(r));
    Ok(())
}
fn irem_i64(stack: &mut Vec<Val>, signed: bool) -> Result<(), String> {
    let b = pop(stack)?.i64();
    let a = pop(stack)?.i64();
    if b == 0 {
        return Err("wasm: integer divide by zero".into());
    }
    let r = if signed {
        a.wrapping_rem(b)
    } else {
        ((a as u64) % (b as u64)) as i64
    };
    stack.push(Val::I64(r));
    Ok(())
}

/// Evaluate a constant init expression (used for globals, data/elem offsets). Only const opcodes
/// and `global.get` of an already-initialized global. `funcs` maps function indices to store
/// addresses.
pub fn eval_const_expr(code: &[u8], globals: &[Val], funcs: &[usize]) -> Result<Val, String> {
    let mut ip = 0;
    let mut result = Val::I32(0);
    while ip < code.len() {
        let op = code[ip];
        ip += 1;
        match op {
            0x41 => result = Val::I32(read_sleb(code, &mut ip)? as i32),
            0x42 => result = Val::I64(read_sleb(code, &mut ip)?),
            0x43 => {
                result = Val::F32(f32::from_le_bytes(imm(code, &mut ip)?));
            }
            0x44 => {
                result = Val::F64(f64::from_le_bytes(imm(code, &mut ip)?));
            }
            0xfd => {
                if read_uleb(code, &mut ip)? != super::simd::V128_CONST as u64 {
                    return Err("wasm: bad const expr vector opcode".into());
                }
                result = Val::from_v128(u128::from_le_bytes(imm(code, &mut ip)?));
            }
            0x23 => {
                let g = read_uleb(code, &mut ip)? as usize;
                result = globals
                    .get(g)
                    .ok_or("wasm: const expr global out of range")?
                    .clone();
            }
            0xd0 => {
                ip += 1;
                result = Val::Ref(None);
            }
            0xd2 => {
                let f = read_uleb(code, &mut ip)? as usize;
                let addr = *funcs
                    .get(f)
                    .ok_or("wasm: const expr function out of range")?;
                result = Val::Ref(Some(addr as u32));
            }
            0x0b => break,
            other => return Err(format!("wasm: bad const expr opcode 0x{other:x}")),
        }
    }
    Ok(result)
}

#[cfg(test)]
#[path = "exec_tests.rs"]
mod tests;

#[cfg(test)]
mod branch_stack_tests {
    use super::*;
    #[test]
    fn malformed_branch_stack_returns_a_trap_without_a_split_index_panic() {
        let mut control = vec![Ctrl {
            is_loop: false,
            end_ip: 9,
            start_ip: 0,
            stack_height: 0,
            arity: 1,
            eh: Eh::None,
        }];
        assert!(do_branch(&mut control, &mut vec![], &mut 0, 0).is_err());
        let mut control = vec![Ctrl {
            is_loop: false,
            end_ip: 9,
            start_ip: 0,
            stack_height: 2,
            arity: 1,
            eh: Eh::None,
        }];
        assert!(do_branch(&mut control, &mut vec![Val::I32(1)], &mut 0, 0).is_err());
    }
}
