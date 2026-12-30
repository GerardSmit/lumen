//! The objects of a saved state, each with what it holds.

use std::any::Any;
use std::cell::Cell;
use std::rc::Rc;

use lumen_common::buffer::ByteStore;
use lumen_vm::bytecode::image::{Decode, Encode};
use lumen_vm::bytecode::saved::{closure_in, Parked};
use lumen_vm::heap::Gc;

use crate::class::{LuauClass, LuauObject};
use crate::obj::{become_closure, Buffer, CoStatus, Finishing, Obj, ObjKind, Thread, Upval, Userdata};
use crate::runtime::{Continuation, Resumer, Runtime};
use crate::steps::{Keep, Unfinished};
use crate::table::Table;
use crate::value::Value;

use super::{Loader, Reader, Saver, Writer};

const TABLE: u8 = 0;
const CLOSURE: u8 = 1;
const NATIVE: u8 = 2;
const USERDATA: u8 = 3;
const THREAD: u8 = 4;
const BUFFER: u8 = 5;
const VARIABLE: u8 = 6;
const CLASS: u8 = 7;
const INSTANCE: u8 = 8;
const UNFINISHED: u8 = 9;

/// What the data of a userdata is.
const PROXY: u8 = 0;
const WAITING: u8 = 1;
const STORED: u8 = 2;

const STATUSES: [CoStatus; 4] = [CoStatus::Fresh, CoStatus::Suspended, CoStatus::Dead, CoStatus::Active];
const FINISHES: [&str; 3] = ["finished", "error", "cancelled"];

impl Saver<'_> {
    /// Write what the object `g` holds.
    pub(super) fn write(&mut self, w: &mut Writer, g: &Gc<Obj>) -> Result<(), String> {
        let object = g.try_borrow().map_err(|_| "it is in use")?;
        match &object.kind {
            ObjKind::Table(t) => {
                w.u8(TABLE);
                t.save(self, w)
            }
            ObjKind::Closure(f) => {
                w.u8(CLOSURE);
                self.encode_child(w, &f.cl.proto, 0)?;
                f.env.save(self, w)?;
                w.usize(f.cl.upvals.len());
                f.cl.upvals.iter().for_each(|v| self.value(w, v));
                Ok(())
            }
            ObjKind::Native(f) => {
                w.u8(NATIVE);
                w.usize(self.natives.id(f)?);
                f.upvals.save(self, w)
            }
            ObjKind::Userdata(u) => {
                w.u8(USERDATA);
                if u.borrows.get() != 0 {
                    return Err("it is in use".into());
                }
                w.u8(u.tag);
                u.meta.save(self, w)?;
                write_host_data(w, &*u.data)
            }
            ObjKind::Thread(t) => {
                w.u8(THREAD);
                self.thread(w, t)
            }
            ObjKind::Buffer(b) => {
                w.u8(BUFFER);
                w.bool(b.store.is_readonly());
                w.bytes(&b.store.try_bytes().map_err(|_| "it is in use")?);
                Ok(())
            }
            ObjKind::Upval(u) => {
                w.u8(VARIABLE);
                self.value(w, &u.value);
                Ok(())
            }
            ObjKind::Class(c) => {
                w.u8(CLASS);
                c.save(self, w)
            }
            ObjKind::Object(o) => {
                w.u8(INSTANCE);
                self.object(w, &o.class);
                o.members.save(self, w)
            }
            ObjKind::Unfinished(u) => {
                w.u8(UNFINISHED);
                u.save(self, w)
            }
        }
    }

    fn thread(&mut self, w: &mut Writer, t: &Thread) -> Result<(), String> {
        if t.status == CoStatus::Active {
            return Err("it is running".into());
        }
        w.usize(STATUSES.iter().position(|status| *status == t.status).expect("one of all"));
        t.func.save(self, w)?;
        w.bool(t.th.is_some());
        if let Some(th) = &t.th {
            th.save(w, self, closure_in::<Runtime>)?;
        }
        t.err.save(self, w)?;
        t.finalizers.save(self, w)?;
        w.bool(t.finishing.is_some());
        if let Some(Finishing { status, args, left, result }) = &t.finishing {
            w.usize(FINISHES.iter().position(|known| known == status).ok_or("it ends in an unknown way")?);
            [args, left, result].into_iter().try_for_each(|list| list.save(self, w))?;
        }
        match &t.cont {
            None => w.u8(0),
            Some(Continuation::Call(f)) => {
                w.u8(1);
                self.value(w, f);
            }
            Some(Continuation::Resumed(co, by)) => {
                w.u8(if *by == Resumer::Resume { 2 } else { 3 });
                self.object(w, co);
            }
            Some(Continuation::Run(_)) => {
                return Err("a function of the host waits in it that yielded with `yield_with` (`yield_to` can be saved)".into())
            }
        }
        t.dead_frames.save(self, w)?;
        w.bool(t.broken);
        w.bool(t.paused);
        t.given.save(self, w)?;
        match &t.break_result {
            None => w.u8(0),
            Some(Ok(values)) => {
                w.u8(1);
                values.save(self, w)?;
            }
            Some(Err(e)) => {
                w.u8(2);
                self.value(w, e);
            }
        }
        Ok(())
    }
}

impl Loader<'_> {
    /// Read what the object `g` holds.
    pub(super) fn read(&mut self, r: &mut Reader<'_>, g: &Gc<Obj>) -> Result<(), String> {
        let object = match r.u8()? {
            TABLE => ObjKind::Table(Table::load(self, r)?),
            CLOSURE => {
                let proto = self.decode_child(r, 0)?;
                let env = r.bool()?.then(|| self.table(r)).transpose()?;
                let captured: Vec<Value> = Keep::load(self, r)?;
                if captured.len() != proto.nupvals as usize {
                    return Err("a function without its variables".into());
                }
                become_closure(g, proto, captured, env);
                return Ok(());
            }
            NATIVE => {
                let f = r.usize()?;
                let upvals = Keep::load(self, r)?;
                ObjKind::Native(self.natives.get(f).ok_or("a reference to nothing")?.with(upvals))
            }
            USERDATA => {
                let tag = r.u8()?;
                let meta = r.bool()?.then(|| self.table(r)).transpose()?;
                ObjKind::Userdata(Userdata { tag, meta, data: read_host_data(r)?, borrows: Cell::new(0) })
            }
            THREAD => ObjKind::Thread(Box::new(self.read_thread(r, g)?)),
            BUFFER => {
                let readonly = r.bool()?;
                let bytes = r.bytes()?.to_vec();
                lumen_vm::footprint::count(bytes.len());
                let store = ByteStore::new(bytes);
                ObjKind::Buffer(Buffer { store: Rc::new(if readonly { store.readonly() } else { store }) })
            }
            VARIABLE => ObjKind::Upval(Upval { value: self.value(r)? }),
            CLASS => ObjKind::Class(Box::new(LuauClass::load(self, r)?)),
            INSTANCE => ObjKind::Object(LuauObject { class: self.class(r)?, members: Keep::load(self, r)? }),
            UNFINISHED => ObjKind::Unfinished(Box::new(Unfinished::load(self, r)?)),
            _ => return Err("an unknown kind of object".into()),
        };
        g.borrow_mut().kind = object;
        Ok(())
    }

    fn read_thread(&mut self, r: &mut Reader<'_>, g: &Gc<Obj>) -> Result<Thread, String> {
        let status = *STATUSES[..3].get(r.usize()?).ok_or("a coroutine that is nowhere")?;
        let func = self.value(r)?;
        if r.bool()? {
            let parked = Parked::read(r, self)?;
            self.parked.push((g.clone(), parked));
        } else if status == CoStatus::Suspended {
            return Err("a coroutine that is nowhere".into());
        }
        let err = Keep::load(self, r)?;
        let finalizers = Keep::load(self, r)?;
        let finishing = if r.bool()? {
            let status = *FINISHES.get(r.usize()?).ok_or("a coroutine that ends in an unknown way")?;
            Some(Finishing { status, args: Keep::load(self, r)?, left: Keep::load(self, r)?, result: Keep::load(self, r)? })
        } else {
            None
        };
        let cont = match r.u8()? {
            0 => None,
            1 => Some(Continuation::Call(self.value(r)?)),
            by @ (2 | 3) => Some(Continuation::Resumed(self.object(r)?, if by == 2 { Resumer::Resume } else { Resumer::Wrap })),
            _ => return Err("a coroutine that goes on in an unknown way".into()),
        };
        Ok(Thread {
            func,
            status,
            th: None,
            err,
            finalizers,
            finishing,
            cont,
            dead_frames: Keep::load(self, r)?,
            broken: r.bool()?,
            paused: r.bool()?,
            given: Keep::load(self, r)?,
            break_result: match r.u8()? {
                0 => None,
                1 => Some(Ok(Keep::load(self, r)?)),
                _ => Some(Err(self.value(r)?)),
            },
        })
    }
}

/// Write the data of a userdata, which is something of the host in all but a few.
fn write_host_data(w: &mut Writer, data: &dyn Any) -> Result<(), String> {
    if data.is::<()>() {
        w.u8(PROXY);
        return Ok(());
    }
    if let Some(waits) = crate::yieldable::waits(data) {
        if waits {
            return Err("a function of the host waits for what it called or yielded".into());
        }
        w.u8(WAITING);
        return Ok(());
    }
    w.u8(STORED);
    let written = lumen_bind::write_stored(w, data);
    written.unwrap_or_else(|| Err("it is an object of the host, which needs `register_stored` or `set_permanent`".into()))
}

fn read_host_data(r: &mut Reader<'_>) -> Result<Box<dyn Any>, String> {
    Ok(match r.u8()? {
        PROXY => Box::new(()),
        WAITING => crate::yieldable::idle(),
        STORED => lumen_bind::read_stored(r)?.1,
        _ => return Err("an unknown kind of data".into()),
    })
}

/// Add the step from `parent` to `child` to the `way` to it.
pub(super) fn step(way: &mut String, parent: &Gc<Obj>, child: &Gc<Obj>) {
    let is = |v: &Value| v.as_obj().is_some_and(|g| Gc::ptr_eq(g, child));
    let step = match &parent.borrow().kind {
        ObjKind::Table(t) if t.meta.as_ref().is_some_and(|meta| Gc::ptr_eq(meta, child)) => " (its metatable)".to_owned(),
        ObjKind::Table(t) => match t.entries().iter().find(|(k, v)| is(v) || is(k)) {
            Some((k, _)) if is(k) => " (a key)".into(),
            Some((Value::Str(name), _)) => format!(".{}", String::from_utf8_lossy(name)),
            Some((k, _)) => format!("[{}]", crate::ops::default_tostring(k)),
            None => " (something in it)".into(),
        },
        ObjKind::Closure(f) => match f.cl.upvals.iter().position(is) {
            Some(i) => match f.cl.proto.debug.upvals.get(i) {
                Some(variable) => format!(" (its variable '{}')", variable.name),
                None => " (a variable of it)".into(),
            },
            None if f.env.as_ref().is_some_and(|env| Gc::ptr_eq(env, child)) => " (its environment)".into(),
            None => " (something in it)".into(),
        },
        // What a variable holds has its name.
        ObjKind::Upval(_) => return,
        ObjKind::Userdata(_) => " (its metatable)".into(),
        ObjKind::Thread(t) if is(&t.func) => " (its function)".into(),
        ObjKind::Thread(_) => " (something that runs in it)".into(),
        _ => " (something in it)".into(),
    };
    way.push_str(&step);
}
