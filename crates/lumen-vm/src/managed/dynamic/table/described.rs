//! What a program says about a property: the fields of a descriptor.
use super::*;

const NAMES: [&str; 6] = ["enumerable", "configurable", "value", "writable", "get", "set"];

/// The names of a descriptor's fields.
pub(in crate::managed::dynamic) struct Names {
    names: [Value; NAMES.len()],
    /// The library gives no object a member of these names.
    free: bool,
    /// The shape of the last descriptor, and which of its fields have these names.
    last: RefCell<Option<(Rc<Shape>, Places)>>,
}

/// The place among the fields of a shape for each of [`NAMES`] that it has.
type Places = [Option<u32>; NAMES.len()];

impl Names {
    fn places(&self, ctx: &Context, shape: &Rc<Shape>) -> Places {
        let mut last = self.last.borrow_mut();
        match &*last {
            Some((seen, places)) if Rc::ptr_eq(seen, shape) => *places,
            _ => {
                let places = self.names.each_ref().map(|name| shape.names.iter().position(|n| ctx.identical(n, name)).map(|at| at as u32));
                *last = Some((shape.clone(), places));
                places
            }
        }
    }
}

/// The fields that a descriptor has. One that holds NIL is there.
pub(super) struct Described {
    pub enumerable: Option<bool>,
    pub configurable: Option<bool>,
    pub writable: Option<bool>,
    pub value: Option<Value>,
    pub get: Option<Value>,
    pub set: Option<Value>,
}

impl Context {
    fn t_descriptor_names(&self) -> Res<&Names> {
        let known = &self.state().descriptors;
        if let Some(names) = known.get() { return Ok(names); }
        let mut names = [const { Value::NIL }; NAMES.len()];
        let mut free = true;
        for (name, text) in names.iter_mut().zip(NAMES) {
            *name = self.new_text(text)?;
            free &= self.t_method_in(abi::ON_OBJECT, name)?.is_none();
        }
        Ok(known.get_or_init(|| Names { names, free, last: RefCell::default() }))
    }

    pub(super) fn t_described(&self, descriptor: &Value) -> Res<Described> {
        let known = self.t_descriptor_names()?;
        let [enumerable, configurable, value, writable, get, set] = match self.t_described_plainly(descriptor, known) {
            Some(fields) => fields,
            None => {
                let mut fields = [const { None }; NAMES.len()];
                for (at, name) in known.names.iter().enumerate() {
                    fields[at] = self.lookup(descriptor, name)?;
                    // One that cannot be called ends it before the next is read.
                    if NAMES[at] == "get" { self.t_accessor_part(&fields[at])?; }
                }
                fields
            }
        };
        self.t_accessor_part(&get)?;
        self.t_accessor_part(&set)?;
        let flag = |v: Option<Value>| v.map(|v| self.truthy(&v)).transpose();
        Ok(Described { enumerable: flag(enumerable)?, configurable: flag(configurable)?, writable: flag(writable)?, value, get, set })
    }

    fn t_accessor_part(&self, part: &Option<Value>) -> Res<()> {
        match part {
            Some(v) if !v.is_nil() && !self.is_callable(v) => self.raise(abi::TYPE),
            _ => Ok(()),
        }
    }

    /// The fields of a descriptor that is an object with a few plain fields, and inherits none of these names.
    fn t_described_plainly(&self, descriptor: &Value, known: &Names) -> Option<[Option<Value>; NAMES.len()]> {
        let shape = self.t_listed(descriptor)?;
        if !known.free { return None; }
        let places = known.places(self, &shape);
        let fields = self.t_fields(descriptor, &shape, |own| places.map(|at| own.get(at? as usize).cloned()))?;
        let alone = descriptor.read_table(|t| {
            self.t_lacks_hook(t, Hook::GetMissing) && self.t_answers_nothing(t) && known.names.iter().zip(&fields).all(|(name, field)| {
                field.is_some() || self.t_none_added(t, self.text_hash(name), |me, k| self.t_same(me, k, name))
            })
        });
        (alone == Some(true)).then_some(fields)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed::dynamic::image::tests::{with_methods, with_names};

    const RULES: Rules = Rules::FIELDS_ARE_KEYS.with(Rules::PROTOTYPE_FIELD).with(Rules::TEXT_KEYS);

    #[test]
    fn a_descriptor_says_what_it_has_and_what_it_inherits() {
        with_names(RULES, &["value", "writable", "get", "other"], |ctx| {
            let ext = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            ctx.raw_set(&ctx.state().globals, ctx.new_text("\0builtin9").unwrap(), ext.clone()).unwrap();
            let on = ctx.new_object_with(abi::OBJECT, &Value::NIL).unwrap();
            let [value, writable, get, other] = [0, 1, 2, 3].map(|n| ctx.constant(n));
            ctx.set_field(&on, value, Value::NIL).unwrap();
            ctx.set_field(&on, other, Value::int(1)).unwrap();
            let plainly = |on: &Value| ctx.t_described_plainly(on, ctx.t_descriptor_names().unwrap()).is_some();
            assert!(plainly(&on));
            let told = ctx.t_described(&on).unwrap();
            assert!(told.value.unwrap().is_nil() && told.writable.is_none() && told.get.is_none());

            ctx.raw_set(&ext, writable.clone(), Value::int(1)).unwrap();
            assert!(!plainly(&on));
            assert_eq!(ctx.t_described(&on).unwrap().writable, Some(true));
            ctx.set_field(&on, writable, Value::bool(false)).unwrap();
            assert_eq!(ctx.t_described(&on).unwrap().writable, Some(false));
            assert!(ctx.t_remove_own(&ext, writable).unwrap());

            let parent = ctx.new_object_with(abi::OBJECT, &Value::NIL).unwrap();
            ctx.raw_set(&parent, get.clone(), Value::int(5)).unwrap();
            assert!(ctx.t_described(&on).unwrap().get.is_none());
            ctx.t_set_prototype(&on, parent).unwrap();
            assert!(ctx.t_described(&on).is_err());
            ctx.set_field(&on, get, Value::NIL).unwrap();
            assert!(ctx.t_described(&on).unwrap().get.unwrap().is_nil());
        });
    }

    #[test]
    fn a_descriptor_inherits_what_the_library_gives_every_object() {
        with_methods(RULES, &["get", "value"], &[(abi::ON_OBJECT, 0, Intrinsic::HasOwn as u32)], |ctx| {
            let on = ctx.new_object_with(abi::OBJECT, &Value::NIL).unwrap();
            ctx.raw_set(&on, ctx.constant(1).clone(), Value::int(3)).unwrap();
            assert!(ctx.t_described_plainly(&on, ctx.t_descriptor_names().unwrap()).is_none());
            assert!(ctx.t_described(&on).unwrap().get.is_some_and(|get| ctx.is_callable(&get)));
        });
    }
}
