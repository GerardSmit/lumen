//! The optional host traits for Python: script callbacks ([`lumen_bind::Callback`]), typed host
//! state (`&State<T>`, installed with [`Interp::put_state`]) and `#[op(async)]`, whose call
//! returns an awaitable.

use super::{Interp, Obj, Py, PyCx, PyHost, Value, R};
use crate::object::Kind;
use lumen_bind::{CallHost, Data, Host, IntoRet, Slot, SpawnHost, State, StateHost, This};
use std::any::TypeId;

impl CallHost for PyHost {
    fn check_callable(cx: &PyCx<'_>, v: &Value, at: Slot) -> Result<(), Obj> {
        if cx.it().is_callable(v) {
            Ok(())
        } else {
            Err(cx.arg_error(at, "callable", v))
        }
    }

    fn call_value(it: &mut Interp, f: &Value, args: Vec<Value>) -> R<Value> {
        it.call(f, args, Vec::new())
    }

    fn number(it: &mut Interp, v: &Value) -> R<f64> {
        it.float_arg(v)
    }

    fn truth(it: &mut Interp, v: &Value) -> R<bool> {
        it.truthy(v)
    }

    fn to_data(it: &mut Interp, v: &Value) -> R<Data> {
        Ok(match v {
            Value::None => Data::None,
            Value::Bool(b) => Data::Bool(*b),
            Value::Int(i) => Data::Int(*i),
            Value::Float(f) => Data::Float(*f),
            _ => {
                if let Some(s) = v.as_str() {
                    return Ok(Data::Str(s.to_owned()));
                }
                if let Value::Obj(o) = v {
                    if let Kind::Bytes(b) = &o.kind {
                        return Ok(Data::Bytes(b.to_vec()));
                    }
                }
                let items: Option<Vec<Value>> = match v.tuple_items() {
                    Some(t) => Some(t.to_vec()),
                    None => crate::object::list_of(v).map(|l| l.borrow().clone()),
                };
                match items {
                    Some(items) => {
                        let mut out = Vec::with_capacity(items.len());
                        for item in &items {
                            out.push(Self::to_data(it, item)?);
                        }
                        Data::List(out)
                    }
                    None => {
                        let t = it.type_name_of(v);
                        return Err(it.type_error(&format!(
                            "callback result of type '{t}' has no neutral value"
                        )));
                    }
                }
            }
        })
    }
}

impl Interp {
    /// Install the host state `&State<T>` / `&mut State<T>` parameters receive.
    pub fn put_state<T: 'static>(&mut self, value: T) {
        self.native_state.insert(TypeId::of::<T>(), Box::new(value));
    }
}

impl StateHost for PyHost {
    fn with_state<T: 'static, X>(cx: &PyCx<'_>, f: impl FnOnce(&mut State<T>) -> X) -> R<X> {
        let it = cx.it();
        match it.native_state.get_mut(&TypeId::of::<T>()).and_then(|b| b.downcast_mut::<T>()) {
            Some(t) => Ok(f(State::from_mut(t))),
            None => {
                let msg = format!("no host state of type {} is installed", std::any::type_name::<T>());
                Err(it.new_exc_str("RuntimeError", &msg))
            }
        }
    }
}

/// The work of an `#[op(async)]` runs when called (the interpreter has no worker threads); its
/// result, or its error, is delivered by awaiting the returned object.
impl SpawnHost for PyHost {
    fn spawn_blocking<X: IntoRet<Self> + Send + 'static>(
        cx: &PyCx<'_>,
        work: impl FnOnce() -> X + Send + 'static,
    ) -> R<Value> {
        let r = work();
        PyHost::with_ctx(cx, |it| {
            let r = r.into_ret(it);
            Ok(Py::new(it, Ready(Some(r))).into_value())
        })
    }

    fn async_ret(cx: &PyCx<'_>, r: R<Value>) -> R<Value> {
        match r {
            Ok(v) => Ok(v),
            Err(e) => PyHost::with_ctx(cx, |it| Ok(Py::new(it, Ready(Some(Err(e)))).into_value())),
        }
    }
}

#[lumen_bind::class(module = "builtins", name = "native_awaitable", hint(py(final)))]
pub struct Ready(Option<R<Value>>);

#[lumen_bind::methods]
impl Ready {
    #[proto(await)]
    fn await_(slf: This<Value>) -> Value {
        slf.0
    }

    #[proto(iter)]
    fn iter(slf: This<Value>) -> Value {
        slf.0
    }

    #[proto(next)]
    fn next(&mut self, it: &mut Interp) -> R<Value> {
        let cls = it.exc_type("StopIteration");
        match self.0.take() {
            Some(Ok(v)) => Err(it.new_exc(&cls, vec![v])),
            Some(Err(e)) => Err(e),
            None => Err(it.new_exc(&cls, Vec::new())),
        }
    }
}

pub(crate) fn make_lazy_types(it: &mut Interp) {
    super::type_object::<Ready>(it);
}
