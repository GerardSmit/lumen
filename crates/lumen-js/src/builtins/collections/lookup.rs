//! Borrowed collection reads behind the native Map/Set lookup methods.
use crate::builtins::collection_data::CollectionKind;
use crate::interpreter::Interp;
use crate::value::{Gc, NativeFn, Value};

pub(crate) const MAP_GET: u8 = 0;
pub(crate) const MAP_HAS: u8 = 1;
pub(crate) const SET_HAS: u8 = 2;
pub(crate) const WEAK_MAP_GET: u8 = 3;
pub(crate) const WEAK_MAP_HAS: u8 = 4;
pub(crate) const WEAK_SET_HAS: u8 = 5;

/// The natives, by number.
pub(crate) static METHODS: [NativeFn; 6] = [
    method::<MAP_GET>,
    method::<MAP_HAS>,
    method::<SET_HAS>,
    method::<WEAK_MAP_GET>,
    method::<WEAK_MAP_HAS>,
    method::<WEAK_SET_HAS>,
];

/// Which of [`METHODS`] `f` is.
#[inline]
pub(crate) fn number(f: NativeFn) -> Option<u8> {
    METHODS.iter().position(|&m| m as usize == f as usize).map(|n| n as u8)
}

/// The collection a method reads, and whether it gives the value of the entry or whether there is one.
const fn reads(id: u8) -> (CollectionKind, bool) {
    match id {
        MAP_GET => (CollectionKind::Map, true),
        MAP_HAS => (CollectionKind::Map, false),
        SET_HAS => (CollectionKind::Set, false),
        WEAK_MAP_GET => (CollectionKind::WeakMap, true),
        WEAK_MAP_HAS => (CollectionKind::WeakMap, false),
        _ => (CollectionKind::WeakSet, false),
    }
}

#[inline]
pub(super) fn read(i: &Interp, this: &Value, key: &Value, id: u8) -> Option<Value> {
    let object = this.as_obj()?;
    let entries = i.map_data.get(&(Gc::as_ptr(object) as usize))?;
    let (kind, value) = reads(id);
    if entries.kind() != kind {
        return None;
    }
    Some(if value {
        entries.lookup(key).unwrap_or(Value::Undefined)
    } else {
        Value::Bool(entries.contains(key))
    })
}

fn method<const ID: u8>(i: &mut Interp, this: Value, args: &[Value]) -> Result<Value, Value> {
    read(i, &this, args.first().unwrap_or(&Value::Undefined), ID).ok_or_else(|| super::incompatible(i))
}

#[cfg(all(test, feature = "compiler"))]
mod tests {
    use crate::{Completion, Engine, bytecode::Tier};

    fn check(source: &str) {
        for tier in [Tier::Interp, Tier::Bytecode] {
            let mut engine = Engine::new();
            engine.set_tier(tier);
            engine.set_tier_threshold(0);
            let script = format!(
                "function assert(x) {{ if(!x) throw new Error('assertion'); }} function drive() {{ {source} }} drive(); 'passed'"
            );
            let result = engine.eval(&script, false).unwrap();
            match result {
                Completion::Value(v) => assert_eq!(v, "passed", "{tier:?}"),
                Completion::Throw { name, message } => panic!("{tier:?}: {name}: {message}"),
            }
        }
    }

    #[test]
    fn warmed_reads_preserve_keys_aliasing_and_live_mutations() {
        check(
            r#"
            const keys=[undefined,null,true,false,0,-0,NaN,Infinity,-2,1.5,1n,'key',Symbol('key'),{}];
            const m=new Map(), s=new Set();
            function get(c,k) {return c.get(k);}
            function has(c,k) {return c.has(k);}
            for(let i=0;i<1000;i++) {
                const k=keys[i%keys.length];
                m.set(k,m); s.add(k);
                assert(get(m,k)===m && has(m,k) && has(s,k));
                m.set(k,k); assert(Object.is(get(m,k),k));
                m.delete(k); s.delete(k);
                assert(get(m,k)===undefined && !has(m,k) && !has(s,k));
            }
            m.set(undefined,17); assert(m.get()===17 && m.has());
            m.set('x',m); m.clear(); assert(get(m,'x')===undefined);
            assert(get(new Map([[m,m]]),m)===m);
        "#,
        );
    }

    #[test]
    fn warmed_calls_observe_method_replacement_and_receiver_brands() {
        check(
            r#"
            const m=new Map([[1,2]]),s=new Set([1]);
            function get(c,k) {return c.get(k);}
            function has(c,k) {return c.has(k);}
            function throws(f) {let yes=false;try {f();}catch(e){yes=e instanceof TypeError;}assert(yes);}
            for(let i=0;i<1000;i++) assert(get(m,1)===2 && has(m,1) && has(s,1));
            m.get=function(k){return k+8;}; assert(get(m,1)===9); delete m.get;
            m.has=function(){return false;}; assert(!has(m,1)); delete m.has;
            s.has=function(){return false;}; assert(!has(s,1)); delete s.has;
            assert(get(m,1)===2 && has(m,1) && has(s,1));
            throws(()=>get(new Proxy(m,{}),1));
            throws(()=>get({get:Map.prototype.get},1));
            throws(()=>has({has:Set.prototype.has},1));
            s.get=Map.prototype.get; throws(()=>get(s,1));
            m.has=Set.prototype.has; throws(()=>has(m,1)); delete m.has;
            const weak=new WeakMap();weak.get=Map.prototype.get;throws(()=>get(weak,1));
        "#,
        );
    }

    #[test]
    fn foreign_methods_keep_their_error_realm_after_warmup() {
        check(
            r#"
            const m=new Map([[1,2]]);
            function get(c,k){return c.get(k);}
            for(let i=0;i<1000;i++) assert(get(m,1)===2);
            const realm=$262.createRealm();
            m.get=realm.global.Map.prototype.get;
            for(let i=0;i<300;i++) assert(get(m,1)===2);
            let threw=false;
            try {get({get:m.get},1);}catch(e){threw=e instanceof realm.global.TypeError;}
            assert(threw);
            delete m.get; assert(get(m,1)===2);
        "#,
        );
    }

    #[test]
    fn ordinary_properties_do_not_change_the_brand_after_warmup() {
        check(
            r#"
            const m=new Map([[1,2]]);
            function get(c,k){return c.get(k);}
            for(let i=0;i<1000;i++) assert(get(m,1)===2);
            m.__ck='Set';
            assert(get(m,1)===2);
            m.__ck='Map';assert(get(m,1)===2);
        "#,
        );
    }
}
