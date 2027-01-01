//! Arguments that a call finds in registers and in lists ([`Service::CallList`], [`Service::ConstructList`]). Where
//! nothing can tell, they go from there straight to the registers of the function.
use super::library::{append_reserved, copies, index_out, int_out, objects, read_items, reserve, takes_list};
use super::*;

/// The most registers that the arguments of one call are in.
const MOST: u32 = u32::BITS;

/// The arguments in `count` registers from `first`. One whose bit is set in `lists` holds a list of them.
#[derive(Clone, Copy)]
pub(super) struct Parts<'r> {
    pub r: &'r Regs,
    pub first: u32,
    pub count: u32,
    pub lists: u32,
}

impl<'r> Parts<'r> {
    pub fn registers(r: &'r Regs, first: u32, count: u32) -> Self { Self { r, first, count, lists: 0 } }

    fn is_list(&self, i: u32) -> bool { self.lists != 0 && self.lists >> (i % MOST) & 1 != 0 }

    /// How many arguments there are, when none of them is missing and every list can be read in place.
    pub fn whole(&self) -> Option<usize> {
        let there = |v: &Value| v.tag() != abi::HOLE;
        let mut total = 0;
        for i in 0..self.count {
            total += self.r.peek(self.first + i, |v| {
                if !self.is_list(i) { return there(v).then_some(1); }
                v.read_stored(|kind, items| (matches!(kind, abi::LIST | abi::TUPLE) && items.dense()).then_some(items.len())).flatten()
            })?;
        }
        Some(total)
    }

    /// Give the arguments of [`Parts::whole`] in order.
    #[inline]
    pub fn each(&self, mut f: impl FnMut(&Value)) {
        for i in 0..self.count {
            self.r.peek(self.first + i, |v| if self.is_list(i) { read_items(v, |items| items.iter().for_each(&mut f)); } else { f(v) });
        }
    }

    /// What a list of the arguments is made of.
    fn sources(&self, f: &mut dyn FnMut(copies::Source<'_>)) {
        for i in 0..self.count {
            self.r.peek(self.first + i, |v| f(if self.is_list(i) { copies::Source::all(v) } else { copies::Source::One(v) }));
        }
    }

    /// Whether `v` is one of the lists.
    fn takes_from(&self, v: &Value) -> bool { (0..self.count).any(|i| self.is_list(i) && self.r.peek(self.first + i, |list| list.same(v))) }

    /// The arguments. An element that is missing is what reading it gives.
    pub fn values(&self, ctx: &Context) -> Res<Vec<Value>> {
        let mut out = Vec::new();
        self.collect(ctx, &mut out)?;
        Ok(out)
    }

    /// [`Parts::values`] behind what `out` holds.
    fn collect(&self, ctx: &Context, out: &mut Vec<Value>) -> Res<()> {
        for i in 0..self.count {
            let v = self.r.get(self.first + i);
            if !self.is_list(i) {
                ctx.push(out, v)?;
                continue;
            }
            let from = out.len();
            let read = ctx.try_storage(|| read_items(&v, |items| {
                out.try_reserve(items.len()).ok()?;
                append_reserved(out, items, false);
                Some(true)
            }).unwrap_or(Some(false)))?;
            if !read {
                let mut items = ctx.collect(&v)?;
                reserve(ctx, out, items.len())?;
                out.append(&mut items);
            }
            for at in from..out.len() {
                if out[at].tag() == abi::HOLE { out[at] = ctx.get(&v, &index_out(ctx, at - from))?; }
            }
        }
        Ok(())
    }
}

impl Context {
    /// Call `R(a)` with the arguments of `parts`, and with [`abi::NAMED`] in `c` the map behind them.
    pub(super) fn call_parts(&self, a: u32, parts: &Parts<'_>, c: u32) -> Res<()> {
        let r = parts.r;
        let failed = |status| self.call_failed(r, a, c, status);
        let (has_receiver, named) = (c & abi::RECEIVER != 0, c & abi::NAMED != 0);
        if let Some(total) = (!named).then(|| parts.whole()).flatten() {
            if let Some(done) = self.call_whole(a, parts, total, has_receiver) { return done.or_else(failed); }
        }
        let f = r.get(a);
        let mut args = Vec::new();
        if has_receiver {
            match self.receiver_for(&f, r.get(a - 1)) {
                Ok(Some(on)) => self.push(&mut args, on)?,
                Ok(None) => {}
                Err(status) => return failed(status),
            }
        }
        parts.collect(self, &mut args)?;
        self.mark_site(a, 2);
        let done = if named { self.invoke_keywords(&f, args, &r.get(parts.first + parts.count)) } else { self.invoke(&f, args) };
        done.or_else(failed)?;
        self.deliver_pack(r, a, 2);
        Ok(())
    }

    /// The call with `total` arguments, none of them missing. `None`, with nothing done, when it needs the general path.
    fn call_whole(&self, a: u32, parts: &Parts<'_>, total: usize, has_receiver: bool) -> Option<Res<()>> {
        let r = parts.r;
        let word = r.word(a);
        if word.tag != abi::NATIVE {
            let entry = r.peek(a, |f| self.direct_entry(f, None, u32::try_from(total).ok()?, has_receiver))?;
            return self.direct_frame_of(r.get(a), Value::NIL, entry, Some([a, 2]), |mut frame| {
                if entry.passes { frame.push(r.get(a - 1)); }
                parts.each(|v| frame.push(v.clone()));
            }, |status| self.leave_direct(r, a, 2, status));
        }
        let id = Intrinsic::from_id(word.bits as u32)?;
        let passes = has_receiver && word.bits & abi::NATIVE_METHOD != 0;
        if passes && !r.peek(a - 1, |on| self.receives_itself(word, on)) { return None; }
        let value = match self.native_in_place(id, a, parts, total, passes) {
            Some(value) => value,
            None => {
                self.mark_site(a, 2);
                let mut args = Vec::new();
                if let Err(status) = reserve(self, &mut args, total + 1) { return Some(Err(status)); }
                if passes { args.push(r.get(a - 1)); }
                parts.each(|v| args.push(v.clone()));
                if takes_list(id) { self.intrinsic(id, args) } else { self.intrinsic_with(id, &args) }
            }
        };
        Some(value.map(|value| {
            self.clear_pack();
            r.set(a, value);
        }))
    }

    /// What a native that calls nothing gives for arguments that it can read where they are.
    fn native_in_place(&self, id: Intrinsic, a: u32, parts: &Parts<'_>, total: usize, passes: bool) -> Option<Res<Value>> {
        use Intrinsic as I;
        let r = parts.r;
        match id {
            I::ListPush if passes && !self.rules().has(Rules::NIL_REMOVES) && !r.peek(a - 1, |list| parts.takes_from(list)) => {
                Some(self.edit_list(r, a - 1, total, |items| {
                    parts.each(|v| items.push(v.clone()));
                    items.len()
                })?.map(|length| if self.rules().has(Rules::NIL_MUTATORS) { Value::NIL } else { int_out(self, length as i64) }))
            }
            I::ListOf if !passes && total <= abi::SHORT_LIST as usize => {
                Some(self.new_list_by(abi::LIST, total, |out| parts.each(|v| out.push(v.clone()))))
            }
            I::ListOf if !passes => Some(copies::joined(self, abi::LIST, |f| parts.sources(f))),
            #[cfg(feature = "aot-lib-math")]
            I::Min | I::Max | I::Hypot if !passes && parts.count == 1 && parts.lists == 1 => {
                let number = |v: &Value| matches!(v.tag(), abi::NUM | abi::INT | abi::INT32 | abi::FLOAT32);
                r.peek(parts.first, |list| read_items(list, |items| {
                    items.iter().fold(true, |all, v| all & number(v)).then(|| self.scalar_intrinsic(id, Some((a, 2)), || self.dispatch_plain(id, items)))
                })).flatten()
            }
            _ => None,
        }
    }

    /// Construct `R(a)` with the arguments of `parts` into `R(a)`.
    pub(super) fn construct_parts(&self, a: u32, parts: &Parts<'_>) -> Res<()> {
        let class = parts.r.get(a);
        self.mark_site(a, 2);
        let made = match self.construct_known(parts, &class) {
            Some(made) => made?,
            None => objects::construct_list(self, class, parts.values(self)?, None)?,
        };
        parts.r.set(a, made);
        Ok(())
    }
}
