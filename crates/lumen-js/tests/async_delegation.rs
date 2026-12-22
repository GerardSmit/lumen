//! `yield*` in async generators, and what surrounds the values they yield and return.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::{engines, run};

/// Run `body` as an async function that fills `log`, in every tier.
fn check(body: &str, expected: &str) {
    let source = format!("var log = []; (async () => {{ {body} }})().catch(e => log.push('failed ' + e));");
    for (name, mut engine) in engines() {
        run(&mut engine, &source);
        assert_eq!(run(&mut engine, "log.join()"), expected, "{name}");
    }
}

const OVER: &str = "
    const source = extra => ({ [Symbol.asyncIterator]() {
        let n = 0;
        return { async next(v) { log.push('next ' + v); return { value: n++, done: n > 2 }; }, ...extra };
    } });
    async function* over(x) {
        try { log.push('result ' + (yield* x)); } catch (e) { log.push(e.name + (e.message === 'sent' ? ' sent' : '')); yield 'handled'; }
        finally { log.push('finally'); }
    }
    const show = r => log.push(r.value + (r.done ? '.' : ''));";

#[test]
fn every_request_goes_to_the_iterator() {
    check(
        &format!(
            "{OVER}
             let g = over(source());
             show(await g.next(1)); show(await g.next(2)); show(await g.next(3));
             g = over(source({{ async throw(e) {{ return {{ value: e, done: false }}; }}, async return(v) {{ return {{ value: v + '!', done: true }}; }} }}));
             show(await g.next()); show(await g.throw('error')); show(await g.return(Promise.resolve('end')));"
        ),
        "next undefined,0,next 2,1,next 3,result 2,finally,undefined.,next undefined,0,error,finally,end!.",
    );
}

#[test]
fn an_iterator_without_throw_is_closed() {
    check(
        &format!(
            "{OVER}
             let g = over(source({{ async return() {{ log.push('closed'); return {{}}; }} }}));
             show(await g.next()); show(await g.throw(new Error('sent')));
             g = over(source({{ async return() {{ return 1; }} }}));
             show(await g.next()); show(await g.throw(new Error('sent')));
             g = over([5]);
             show(await g.next()); show(await g.throw(new Error('sent')));"
        ),
        "next undefined,0,closed,TypeError,handled,next undefined,0,TypeError,handled,5,TypeError,handled",
    );
}

#[test]
fn the_values_of_a_sync_iterator_are_awaited() {
    check(
        &format!(
            "{OVER}
             let g = over([Promise.resolve(1), 2]);
             show(await g.next()); show(await g.next()); show(await g.next());
             function* sync() {{ try {{ yield Promise.reject(new Error('sent')); }} finally {{ log.push('sync left'); }} }}
             g = over(sync());
             show(await g.next());
             let reads = 0;
             const once = {{ [Symbol.iterator]() {{ return {{ get next() {{ reads++; return () => ({{ done: true, value: 'last' }}); }} }}; }} }};
             show(await over(once).next());
             for await (const _ of once) {{}}
             log.push(reads);"
        ),
        "1,2,result undefined,finally,undefined.,sync left,Error sent,handled,result last,finally,undefined.,2",
    );
}

#[test]
fn a_returned_promise_is_awaited_before_the_function_is_left() {
    check(
        "async function* g() { try { return Promise.reject('late'); } catch (e) { return Promise.resolve(e); } finally { log.push('left'); } }
         const r = await g().next(); log.push(r.value, r.done);",
        "left,late,true",
    );
}

#[test]
fn resources_of_a_function_and_of_a_loop_are_disposed() {
    check(
        "const resource = name => ({ [Symbol.dispose]() { log.push(name); } });
         const f = () => { using a = resource('a'), b = resource('b'); log.push('body'); return 'value'; };
         log.push(f());
         await (async () => { await using c = { async [Symbol.asyncDispose]() { log.push('c'); } }; log.push('waits'); })();
         let n = 0; for (using d = resource('d'); n < 2; n++) log.push(n);",
        "body,b,a,value,waits,c,0,1,d",
    );
}
