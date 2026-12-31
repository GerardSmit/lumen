//! `Object` and `Object.prototype`, and what `Reflect` shares with them.

use super::declared::Key;
use super::*;
use lumen_bind::This;

/// The place of `toStringTag` among the well-known symbols.

/// Which of the own keys of an object are asked for.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Wanted {
    Any,
    Texts,
    Symbols,
}

/// [[OwnPropertyKeys]] of `o`.
pub(super) fn own_keys(i: &mut Interp, o: &Gc, wanted: Wanted) -> Result<Vec<Value>, Value> {
    ab(i.defer_trigger(o, None))?;
    let object = Value::Obj(o.clone());
    let mut keys = if let Some(keys) = window_proxy_own_property_keys(i, &object)? {
        keys
    } else if let Some((target, handler)) = proxy_pair(i, &object) {
        proxy_own_keys(i, &target, &handler)?
    } else if let Some(keys) = (wanted == Wanted::Texts).then(|| i.own_names_fast(o)).flatten() {
        return Ok(keys);
    } else {
        i.materialize(o);
        // The integer indices of a TypedArray are not in the property map; they come first.
        let elements = match ta_info(i, o) {
            Some(info) if wanted != Wanted::Symbols => i.ta_len(&info).unwrap_or(0),
            _ => 0,
        };
        let named = o.borrow().props.ordered_keys();
        let mut keys = Vec::with_capacity(elements + named.len());
        keys.extend((0..elements).map(|k| Value::from_string(k.to_string())));
        for k in named {
            if Interp::is_sym_key(&k) {
                if wanted != Wanted::Texts {
                    keys.extend(i.sym_from_key(&k));
                }
            } else if wanted != Wanted::Symbols {
                keys.push(Value::Str(crate::value::key_value(&k)));
            }
        }
        return Ok(keys);
    };
    match wanted {
        Wanted::Any => {}
        Wanted::Texts => keys.retain(|k| matches!(k, Value::Str(_))),
        Wanted::Symbols => keys.retain(|k| matches!(k, Value::Sym(_))),
    }
    Ok(keys)
}

/// The descriptor of the own property `key` of `o`, or undefined.
pub(super) fn own_descriptor(i: &mut Interp, o: &Gc, key: &str) -> Result<Value, Value> {
    ab(i.defer_trigger(o, Some(key)))?;
    i.materialize_lazy_globals(o, Some(key))?;
    if Interp::is_private_key(key) {
        return Ok(Value::Undefined);
    }
    let plain = i.ordinary(o).map(|b| b.props.get(key).map(|p| p.clone()));
    if let Some(property) = plain {
        return Ok(property.map_or(Value::Undefined, |p| descriptor_from_prop(i, p)));
    }
    if let Some(descriptor) = window_proxy_get_own_property(i, &Value::Obj(o.clone()), key)? {
        return Ok(descriptor);
    }
    i.materialize(o);
    // A mapped arguments index reports the live parameter value.
    if let Some(v) = i.mapped_arg_value(Gc::as_ptr(o) as usize, key) {
        if let Some(mut p) = o.borrow_mut().props.get_mut(key) {
            p.set_value(v);
        }
    }
    // A TypedArray canonical numeric index reads from the buffer; out of range there is no property.
    if let Some(info) = ta_info(i, o) {
        if i.canonical_numeric_index(key).is_some() {
            return Ok(match i.ta_index_kind(&info, key) {
                TaIndex::Element(idx) => {
                    let value = i.ta_read(&info, idx);
                    descriptor_from_prop(i, Property::data(value, true, true, true))
                }
                _ => Value::Undefined,
            });
        }
    }
    if let Some((target, handler)) = proxy_pair(i, &Value::Obj(o.clone())) {
        return proxy_gopd_value(i, &target, &handler, key);
    }
    let ptr = Gc::as_ptr(o) as usize;
    if i.is_namespace(ptr) {
        if let Some(found) = i.namespace_own_property(ptr, key) {
            return Ok(descriptor_from_prop(i, ab(found)?));
        }
    }
    let property = o.borrow().props.get(key).map(|p| p.clone());
    Ok(property.map_or(Value::Undefined, |p| descriptor_from_prop(i, p)))
}

/// Drops a direct call, which must not have changed anything yet, so that the ordinary one is made.
fn leave_direct_call(i: &mut Interp) -> Result<(), Value> {
    ab(Err(i.too_deep()))
}

/// `Object.freeze` and `Object.seal`.
fn restrict(i: &mut Interp, o: Value, freeze: bool) -> Result<Value, Value> {
    if let Value::Obj(object) = &o {
        // A proxy runs traps after its first change, and a TypedArray fails after it.
        if i.wants_script() && (proxy_pair(i, &o).is_some() || ta_info(i, object).is_some()) {
            leave_direct_call(i)?;
        }
        if !set_integrity_level(i, &o, freeze)? {
            let text = match freeze {
                true => "Object.freeze could not freeze the object",
                false => "Object.seal could not seal the object",
            };
            return Err(i.make_error("TypeError", text));
        }
    }
    Ok(o)
}

/// `__defineGetter__` and `__defineSetter__`.
fn define_accessor(i: &mut Interp, this: Value, key: Value, f: Value, getter: bool) -> Result<(), Value> {
    let name = if getter { "__defineGetter__" } else { "__defineSetter__" };
    let o = to_object_arg(i, this, name)?;
    if !f.is_callable() {
        return Err(i.make_error("TypeError", "accessor must be a function"));
    }
    let key = ab(i.to_property_key(&key))?;
    let (get, set) = if getter { (Some(f), None) } else { (None, Some(f)) };
    let desc = PartialDesc { get, set, enumerable: Some(true), configurable: Some(true), ..Default::default() };
    if !define_described(i, &o, &key, &desc)? {
        return Err(i.make_error("TypeError", format!("cannot define accessor '{}'", &*key)));
    }
    Ok(())
}

/// `__lookupGetter__` and `__lookupSetter__`.
fn lookup_accessor(i: &mut Interp, this: Value, key: Value, getter: bool) -> Result<Value, Value> {
    let name = if getter { "__lookupGetter__" } else { "__lookupSetter__" };
    let o = to_object_arg(i, this, name)?;
    let key = ab(i.to_property_key(&key))?;
    let mut cur = Value::Obj(o);
    loop {
        if let Some((target, handler)) = proxy_pair(i, &cur) {
            let desc = proxy_gopd_value(i, &target, &handler, &key)?;
            if let Value::Obj(d) = &desc {
                let accessor = d.borrow().props.contains("get") || d.borrow().props.contains("set");
                if !accessor {
                    return Ok(Value::Undefined);
                }
                return ab(i.get_member(&desc, if getter { "get" } else { "set" }));
            }
        } else if let Value::Obj(o) = &cur {
            i.materialize(o);
            if let Some(p) = o.borrow().props.get(&key) {
                let f = if getter { p.getter() } else { p.setter() };
                return Ok(f.filter(|_| p.accessor()).cloned().unwrap_or(Value::Undefined));
            }
        }
        cur = js_get_prototype_of(i, &cur)?;
        if !matches!(cur, Value::Obj(_)) {
            return Ok(Value::Undefined);
        }
    }
}

/// The texts of `Object.prototype.toString` for what has no tag of its own.
const TAGGED: [&str; 11] = [
    "[object Object]",
    "[object Array]",
    "[object Arguments]",
    "[object Function]",
    "[object Error]",
    "[object Boolean]",
    "[object Number]",
    "[object String]",
    "[object Date]",
    "[object RegExp]",
    "[object Null]",
];

/// `[object <tag>]` of a tag that the language gives.
fn tagged(builtin: &str) -> Value {
    thread_local! {
        static TEXTS: [crate::lstr::LStr; TAGGED.len()] = TAGGED.map(Into::into);
    }
    let at = TAGGED.iter().position(|t| &t[8..t.len() - 1] == builtin).unwrap_or(0);
    TEXTS.with(|texts| Value::Str(texts[at].clone()))
}

#[lumen_bind::module(name = "Object.prototype")]
pub(super) mod prototype {
    use super::*;

    #[op(atomic, hint(js(builtin)))]
    pub fn is_prototype_of(i: &mut Interp, this: This<Value>, v: Value) -> Result<bool, Value> {
        if !matches!(v, Value::Obj(_)) {
            return Ok(false);
        }
        let me = to_object_arg(i, this.0, "Object.prototype.isPrototypeOf")?;
        let mut cur = js_get_prototype_of(i, &v)?;
        loop {
            match &cur {
                Value::Obj(o) if Gc::ptr_eq(o, &me) => return Ok(true),
                Value::Obj(_) => {}
                _ => return Ok(false),
            }
            cur = js_get_prototype_of(i, &cur)?;
        }
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn property_is_enumerable(i: &mut Interp, this: This<Value>, key: Key) -> Result<bool, Value> {
        let key = key.0;
        let o = to_object_arg(i, this.0, "Object.prototype.propertyIsEnumerable")?;
        let ptr = Gc::as_ptr(&o) as usize;
        if i.is_namespace(ptr) {
            if let Some(found) = i.namespace_own_property(ptr, &key) {
                ab(found)?;
                return Ok(true);
            }
        }
        if let Some((target, handler)) = proxy_pair(i, &Value::Obj(o.clone())) {
            return match proxy_gopd_value(i, &target, &handler, &key)? {
                Value::Undefined => Ok(false),
                desc => {
                    let enumerable = ab(i.get_member(&desc, "enumerable"))?;
                    Ok(i.to_boolean(&enumerable))
                }
            };
        }
        if let Some(desc) = window_proxy_get_own_property(i, &Value::Obj(o.clone()), &key)? {
            return Ok(match desc {
                Value::Obj(desc) => matches!(desc.borrow().props.get("enumerable").map(|p| p.value()), Some(Value::Bool(true))),
                _ => false,
            });
        }
        let enumerable = o.borrow().props.get(&key).is_some_and(|p| p.enumerable());
        Ok(enumerable)
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn to_string(i: &mut Interp, this: This<Value>) -> Result<Value, Value> {
        let this = this.0;
        match this {
            Value::Undefined => return Ok(Value::str("[object Undefined]")),
            Value::Null => return Ok(tagged("Null")),
            _ => {}
        }
        // IsArray pierces proxies (a revoked proxy throws).
        let builtin = if json_is_array(i, &this)? { "Array" } else { builtin_tag(&this) };
        let tag = match well_known(i, "toStringTag") {
            Some((_, Value::Sym(symbol), _)) => {
                let symbol = symbol.clone();
                match this.as_obj().and_then(|o| i.find_symbol(o, &symbol, |p| p.value())) {
                    Some(found) => found.unwrap_or(Value::Undefined),
                    None => ab(i.get_member(&this, &symbol.key))?,
                }
            }
            _ => Value::Undefined,
        };
        Ok(match &tag {
            Value::Str(tag) => Value::from_string(["[object ", tag.as_str(), "]"].concat()),
            _ => tagged(builtin),
        })
    }

    #[op(name = "__defineGetter__", atomic, hint(js(builtin)))]
    pub fn define_getter(i: &mut Interp, this: This<Value>, key: Value, getter: Value) -> Result<(), Value> {
        define_accessor(i, this.0, key, getter, true)
    }

    #[op(name = "__defineSetter__", atomic, hint(js(builtin)))]
    pub fn define_setter(i: &mut Interp, this: This<Value>, key: Value, setter: Value) -> Result<(), Value> {
        define_accessor(i, this.0, key, setter, false)
    }

    #[op(name = "__lookupGetter__", atomic, hint(js(builtin)))]
    pub fn lookup_getter(i: &mut Interp, this: This<Value>, key: Value) -> Result<Value, Value> {
        lookup_accessor(i, this.0, key, true)
    }

    #[op(name = "__lookupSetter__", atomic, hint(js(builtin)))]
    pub fn lookup_setter(i: &mut Interp, this: This<Value>, key: Value) -> Result<Value, Value> {
        lookup_accessor(i, this.0, key, false)
    }
}

#[lumen_bind::module(name = "Object")]
pub(super) mod statics {
    use super::*;

    #[op(atomic, hint(js(builtin)))]
    pub fn get_own_property_names(i: &mut Interp, o: Value) -> Result<Value, Value> {
        let o = to_object_arg(i, o, "Object.getOwnPropertyNames")?;
        let keys = own_keys(i, &o, Wanted::Texts)?;
        Ok(i.make_array(keys))
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn get_own_property_symbols(i: &mut Interp, o: Value) -> Result<Value, Value> {
        let o = to_object_arg(i, o, "Object.getOwnPropertySymbols")?;
        let keys = own_keys(i, &o, Wanted::Symbols)?;
        Ok(i.make_array(keys))
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn set_prototype_of(i: &mut Interp, o: Value, proto: Value) -> Result<Value, Value> {
        if matches!(o, Value::Undefined | Value::Null) {
            return Err(i.make_error("TypeError", "Object.setPrototypeOf called on null or undefined"));
        }
        if !matches!(proto, Value::Obj(_) | Value::Null) {
            return Err(i.make_error("TypeError", "Object prototype may only be an Object or null"));
        }
        if !js_set_prototype_of(i, &o, &proto)? {
            return Err(i.make_error("TypeError", "could not set prototype"));
        }
        Ok(o)
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn create(i: &mut Interp, proto: Value, properties: Value) -> Result<Value, Value> {
        let proto = match proto {
            Value::Obj(o) => {
                i.materialize(&o);
                Some(o)
            }
            Value::Null => None,
            _ => return Err(i.make_error("TypeError", "Object.create proto must be object or null")),
        };
        let object = Value::Obj(Object::new(proto));
        // No script sees the object before every descriptor is read.
        if !matches!(properties, Value::Undefined) {
            object_define_properties(i, &object, properties, "Object.create")?;
        }
        Ok(object)
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn define_property(i: &mut Interp, o: Value, key: Value, attributes: Value) -> Result<Value, Value> {
        // Shortening an array can fail after it removed elements.
        if i.wants_script()
            && matches!(&key, Value::Str(key) if key.as_str() == "length")
            && (proxy_pair(i, &o).is_some() || o.as_obj().is_some_and(|o| o.borrow().exotic.is_array()))
        {
            leave_direct_call(i)?;
        }
        object_define_property(i, o, key, attributes)
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn get_own_property_descriptor(i: &mut Interp, o: Value, key: Value) -> Result<Value, Value> {
        let o = to_object_arg(i, o, "Object.getOwnPropertyDescriptor")?;
        let key = ab(i.to_property_key(&key))?;
        own_descriptor(i, &o, &key)
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn get_own_property_descriptors(i: &mut Interp, o: Value) -> Result<Value, Value> {
        let o = to_object_arg(i, o, "Object.getOwnPropertyDescriptors")?;
        i.materialize_lazy_globals(&o, None)?;
        let keys = own_keys(i, &o, Wanted::Any)?;
        let result = i.new_object();
        for key in keys {
            let key = ab(i.to_property_key(&key))?;
            let descriptor = own_descriptor(i, &o, &key)?;
            if !matches!(descriptor, Value::Undefined) {
                result.borrow_mut().props.insert(key.as_str(), Property::plain(descriptor));
            }
        }
        Ok(Value::Obj(result))
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn freeze(i: &mut Interp, o: Value) -> Result<Value, Value> {
        restrict(i, o, true)
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn seal(i: &mut Interp, o: Value) -> Result<Value, Value> {
        restrict(i, o, false)
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn prevent_extensions(i: &mut Interp, o: Value) -> Result<Value, Value> {
        if matches!(o, Value::Obj(_)) && !js_prevent_extensions(i, &o)? {
            return Err(i.make_error("TypeError", "could not prevent extensions"));
        }
        Ok(o)
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn is_extensible(i: &mut Interp, o: Value) -> Result<bool, Value> {
        Ok(matches!(o, Value::Obj(_)) && js_is_extensible(i, &o)?)
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn is_frozen(i: &mut Interp, o: Value) -> Result<bool, Value> {
        test_integrity_level(i, &o, true)
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn is_sealed(i: &mut Interp, o: Value) -> Result<bool, Value> {
        test_integrity_level(i, &o, false)
    }
}
