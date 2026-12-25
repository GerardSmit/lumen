//! Lexical this through the engine boundary in every tier, including delayed TDZ reads.
use lumen_js::{bytecode::Tier, Completion, Engine};

fn check(source: &str) {
    for tier in [Tier::Interp, Tier::Bytecode] {
        let mut engine = Engine::new();
        engine.set_tier(tier);
        engine.set_tier_threshold(0);
        let script = format!(
            "function assert(x) {{ if (!x) throw new Error('assertion'); }}\n{source}\n'passed'"
        );
        match engine.eval(&script, false).unwrap() {
            Completion::Value(v) => assert_eq!(v, "passed", "{tier:?}"),
            Completion::Throw { name, message } => panic!("{tier:?}: {name}: {message}"),
        }
    }
}

#[test]
fn lexical_receiver_ignores_call_bind_and_apply() {
    check(
        r#"
        function make() { return (v) => { this.x=v; return this; }; }
        const a={}, b={};
        const f=make.call(a), g=make.call(b);
        for(let i=0;i<300;i++) {
            assert(f.call(b,i)===a && a.x===i);
            assert(g.apply(a,[i+1])===b && b.x===i+1);
            assert(f.bind(b)(i)===a);
        }
        function strict() { 'use strict'; return () => this; }
        assert(strict.call(undefined)()===undefined);
        assert(strict.call(null)()===null);
        assert(strict.call(7)()===7);
    "#,
    );
}

#[test]
fn nested_arrows_forward_this_through_captured_activations() {
    check(
        r#"
        function make() { return (x) => () => [this,x]; }
        const a={}, b={}; const f=make.call(a), g=make.call(b);
        for(let i=0;i<300;i++) {
            const left=f(i), right=g(i+1);
            const l=left(), r=right();
            assert(l[0]===a && l[1]===i && r[0]===b && r[1]===i+1);
        }
    "#,
    );
}

#[test]
fn derived_this_is_checked_at_each_read_not_at_entry() {
    check(
        r#"
        class Base {}
        class Derived extends Base {
            constructor() {
                const read = (yes) => yes ? this : 17;
                const make = (x) => () => [this,x];
                const nested = make(9);
                assert(read(false)===17);
                for(let i=0;i<100;i++) {
                    try { read(true); assert(false); } catch(e) { assert(e instanceof ReferenceError); }
                    try { nested(); assert(false); } catch(e) { assert(e instanceof ReferenceError); }
                }
                super();
                assert(read(true)===this && nested()[0]===this && nested()[1]===9);
            }
        }
        new Derived();
    "#,
    );
}

#[test]
fn receiver_read_precedes_assignment_rhs() {
    check(
        r#"
        let ran=false;
        class Base {}
        class Derived extends Base {
            constructor() {
                const assign=() => { this.x=(ran=true); };
                try { assign(); assert(false); } catch(e) { assert(e instanceof ReferenceError); }
                assert(!ran);
                super(); assign(); assert(this.x && ran);
            }
        }
        new Derived();
    "#,
    );
}

#[test]
fn parent_constructors_run_on_the_object_with_the_arguments_in_order() {
    check(
        r#"
        const log=[], note=(x)=>{ log.push(x); return x; };
        class Base {
            constructor(a,b=5) { this.a=a; this.b=b; this.n=arguments.length; this.t=new.target; }
        }
        class Plain extends Base { constructor(a) { super(note(a),note(2)); this.c=3; } }
        class Few extends Base { constructor() { super(1); } }
        class Many extends Base { constructor() { super(1,2,3,4,5,6,7,8,9,10); } }
        class Field extends Plain { d=this.a+1; }
        class Brand extends Plain { #m() { return this.a; } get m() { return this.#m(); } }
        class Swap extends Base { constructor(o) { super(1); return o; } }
        class Over extends Swap { constructor(o) { super(o); this.e=6; } }
        for(let i=0;i<50;i++) {
            log.length=0;
            const p=new Plain(i);
            assert(p.a===i && p.b===2 && p.c===3 && p.n===2 && p.t===Plain && log.join()===i+',2');
            const f=new Few(); assert(f.a===1 && f.b===5 && f.n===1 && f.t===Few);
            const m=new Many(); assert(m.b===2 && m.n===10);
            assert(new Field(i).d===i+1 && new Brand(i).m===i);
            const o={}, v=new Over(o); assert(v===o && o.e===6 && o.a===undefined);
        }
        class Twice extends Base { constructor() { super(1); super(2); } }
        let failed=0;
        try { new Twice(); } catch(e) { failed+=e instanceof ReferenceError; }
        class Thrower { constructor() { throw new RangeError('x'); } }
        class Child extends Thrower { constructor() { try { super(); } catch(e) { failed+=e instanceof RangeError; } super(); } }
        try { new Child(); } catch(e) { failed+=e instanceof RangeError; }
        assert(failed===3);
        class List extends Array { constructor(n) { super(n); this.push(1); } }
        assert(new List(2).length===3);
        // The parent is the prototype the class has now.
        class Other { constructor(a) { this.other=a; } }
        Object.setPrototypeOf(Few,Other);
        const g=new Few(); assert(g.other===1 && g.a===undefined);
    "#,
    );
}

#[test]
fn accessors_of_prototypes_see_changes_and_throw() {
    check(
        r#"
        class A { constructor(v) { this.v=v; } get x() { return this.v; } set x(v) { this.v=v*2; } }
        class B extends A { get y() { return this; } }
        const a=new A(1), b=new B(2);
        for(let i=0;i<50;i++) {
            a.x=i; b.x=i+1;
            assert(a.x===i*2 && b.x===i*2+2 && b.y===b);
        }
        const read=(o)=>o.x, write=(o,v)=>{ o.x=v; };
        for(let i=0;i<50;i++) { write(b,i); assert(read(b)===i*2); }
        Object.defineProperty(B.prototype,'x',{ get() { return 'new'; }, set(v) { this.w=v; }, configurable:true });
        write(b,7); assert(read(b)==='new' && b.w===7 && read(a)===98);
        const frozen=Object.freeze(new A(4)); assert(read(frozen)===4);
        Object.defineProperty(b,'x',{ value:'own', writable:true }); write(b,1); assert(read(b)===1 && b.w===7);
        class T { get x() { throw new RangeError('g'); } set x(v) { throw new TypeError('s'); } }
        const t=new T(); let seen='';
        for(let i=0;i<20;i++) {
            try { read(t); } catch(e) { seen+=e.message; }
            try { write(t,i); } catch(e) { seen+=e.message; }
        }
        assert(seen==='gs'.repeat(20));
        const proxied=Object.create(new Proxy({},{ get:(o,k)=>k, set:(o,k,v,r)=>{ seen=k+v; return true; } }));
        write(proxied,3); assert(read(proxied)==='x' && seen==='x3');
    "#,
    );
}
