//! Class instance field definition shared by the compiled tiers.
use super::{Abrupt, Interp};
use crate::value::Exotic;
use crate::value::{Gc, Property, Value};
use std::rc::Rc;

impl Interp {
    /// DefineField for one instance field on `this`: PrivateFieldAdd for a private name,
    /// CreateDataPropertyOrThrow otherwise.
    pub(crate) fn define_instance_field(
        &mut self,
        this: &Value,
        key: &Rc<str>,
        v: Value,
    ) -> Result<(), Abrupt> {
        let Value::Obj(o) = this else {
            if Interp::is_private_key(key) {
                return Err(self.throw("TypeError", "cannot add a private field"));
            }
            return crate::builtins::cdp_or_throw(self, this, key, v).map_err(Abrupt::Throw);
        };
        if Interp::is_private_key(key) {
            // PrivateFieldAdd: stamped directly on the object (bypassing proxy traps); a second
            // add or a non-extensible receiver is a TypeError.
            if o.borrow().props.contains(key) {
                return Err(self.throw(
                    "TypeError",
                    "cannot initialize the same private field twice",
                ));
            }
            if !o.borrow().extensible {
                return Err(self.throw(
                    "TypeError",
                    "cannot add a private field to a non-extensible object",
                ));
            }
            o.borrow_mut()
                .props
                .insert(key.clone(), Property::data(v, true, false, false));
            return Ok(());
        }
        // An absent, non-numeric key on an extensible ordinary object: the ordinary
        // [[DefineOwnProperty]] of a fresh data property, without the descriptor round trip.
        let ordinary_key = !matches!(
            key.as_bytes().first(),
            None | Some(b'0'..=b'9' | b'-' | b'I' | b'N')
        );
        if ordinary_key {
            let optr = Gc::as_ptr(o) as usize;
            let fast = {
                let b = o.borrow();
                b.exotic == Exotic::None && b.extensible && !b.props.contains(key)
            } && (self.proxies.is_empty() || !self.proxies.contains_key(&optr))
                && (self.typed_arrays.is_empty() || !self.typed_arrays.contains_key(&optr))
                && (self.deferred_ns.is_empty() || !self.deferred_ns.contains_key(&optr))
                && !Gc::ptr_eq(o, &self.global);
            if fast {
                o.borrow_mut().props.insert(key.clone(), Property::plain(v));
                return Ok(());
            }
        }
        crate::builtins::cdp_or_throw(self, this, key, v).map_err(Abrupt::Throw)
    }
}
