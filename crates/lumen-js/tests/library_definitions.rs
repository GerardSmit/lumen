//! The functions of `src/ir/definitions.js`, which a compiler puts in place of calls of the library, give what the
//! methods of the library give. Here the operations they are written with are functions.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::check;

const DEFINITIONS: &str = include_str!("../src/ir/definitions.js");

const OPERATIONS: &str = r#"{
    size: (list) => list.length,
    append(list, ...item) { if (item.length) list[list.length] = item[0]; else list.length += 1; },
    call: (f, self, ...args) => Reflect.apply(f, self, args),
    pairs: (map) => map.entries(),
    isList: Array.isArray, isInteger: Number.isInteger,
    listFrom: (items, f, self) => Array.from(items, f, self),
    sortValues: (list) => list.filter((item) => item !== undefined),
    sortPlaces: (count) => Array.from({ length: 2 * count }, (_, i) => i < count ? i : 0),
    sortDone(list, values, places, first, length) {
        const sorted = places === undefined ? [...values] : values.map((_, i) => values[places[first + i]]);
        while (sorted.length < length) sorted.push(undefined);
        if (list === undefined) return sorted;
        sorted.forEach((item, i) => { list[i] = item; });
        return list;
    },
    listReduce: (list, f) => list.reduce(f), listReduceRight: (list, f) => list.reduceRight(f),
}"#;

/// `cases` makes a text, which has to be empty. It has `same(name, on, ...args)`, which tells when a method and its
/// definition differ in what they give, throw, leave in the list or show to the function.
fn agree(cases: &str) {
    let source = format!(
        r#"(function () {{
        const defined = (function (__host) {{ {DEFINITIONS}
            return {{
                forEach: ListForEach, map: ListMap, filter: ListFilter, flatMap: ListFlatMap, some: ListSome, every: ListEvery,
                find: ListFind, findIndex: ListFindIndex, findLast: ListFindLast, findLastIndex: ListFindLastIndex,
                reduce: ListReduce, reduceRight: ListReduceRight, sort: ListSort, toSorted: ListSorted, from: ListFrom, forEachPair: MapForEach,
            }};
        }})({OPERATIONS});
        const shown = (x) => JSON.stringify(x, (_, v) => v === undefined ? 'nothing' : Object.is(v, -0) ? 'minus' : typeof v === 'number' && !isFinite(v) ? String(v)
            : Array.isArray(v) ? {{ list: v.length, items: {{ ...v }} }} : v);
        const wrong = [];
        function outcome(run, make, f, rest, compares) {{
            const on = make(), seen = [];
            const given = function (...args) {{
                if (!compares) seen.push([this === rest[0], args.slice(0, -1), args.at(-1) === on]);
                return f.apply(this, args);
            }};
            let result;
            try {{ result = run(on, given); }} catch (e) {{ result = ['thrown', e.name ?? e]; }}
            return shown([result === on ? 'itself' : result, on instanceof Map || on instanceof Set ? [...on] : on, seen]);
        }}
        function same(name, make, f, ...rest) {{
            const compares = name === 'sort' || name === 'toSorted';
            const a = outcome((on, g) => (name === 'from' ? Array.from(on, g, ...rest) : on[name === 'forEachPair' ? 'forEach' : name](g, ...rest)), make, f, rest, compares);
            const b = outcome((on, g) => (name === 'from' ? defined.from(on, g, ...rest) : defined[name].call(on, g, ...rest)), make, f, rest, compares);
            if (a !== b) wrong.push(name + ': ' + a + ' is not ' + b);
        }}
        {cases}
        return wrong.slice(0, 3).join('\n');
        }})()"#
    );
    check(&source, "");
}

const EACH: &str = "const each = ['forEach', 'map', 'filter', 'flatMap', 'some', 'every', 'find', 'findIndex', 'findLast', 'findLastIndex'];";

#[test]
fn methods_give_what_their_definitions_give() {
    agree(&format!(
        "{EACH}
        const lists = [() => [], () => [1], () => [3, 1, 2, 5, 4], () => [1, , undefined, null, 'x', ,], () => Array(3)];
        const tests = [(x) => x > 2, (x) => x === undefined, () => true, () => 0, (x) => [x, [x]], () => [1, , 2], (x, i) => i, () => {{ throw 'stop'; }}];
        for (const name of each) for (const make of lists) for (const f of tests) {{ same(name, make, f); same(name, make, f, {{}}); }}
        for (const name of ['reduce', 'reduceRight']) for (const make of lists)
            for (const f of [(a, b) => a + '-' + b, () => undefined, () => {{ throw 'stop'; }}]) {{ same(name, make, f); same(name, make, f, 7); same(name, make, f, undefined); }}"
    ));
}

#[test]
fn functions_that_change_the_list_see_the_same() {
    agree(&format!(
        "{EACH}
        let on;
        const make = () => on = [1, 2, 3, 4];
        const changes = [() => on.push(9), () => {{ on.length = 2; }}, () => on.shift(), () => {{ on[3] = 'new'; }}, () => {{ delete on[2]; }}, () => on.splice(0)];
        for (const change of changes) {{
            for (const name of each) for (const result of [true, false]) same(name, make, () => {{ change(); return result; }});
            for (const name of ['reduce', 'reduceRight']) for (const first of [[], [0]]) same(name, make, (a, b) => {{ change(); return a + '-' + b; }}, ...first);
        }}"
    ));
}

#[test]
fn lists_of_every_length_are_sorted_alike() {
    agree(
        "for (const name of ['sort', 'toSorted']) for (let n = 0; n < 70; n++) {
            // Elements that compare as equal differ in the last digit.
            const make = () => Array.from({ length: n }, (_, i) => (i * 13 + 7) % 11 * 10 + i % 10);
            const absent = () => { const list = make(); if (n > 2) { list[1] = undefined; list[n - 2] = undefined; } return list; };
            const order = (a, b) => Math.floor(a / 10) - Math.floor(b / 10);
            for (const from of [make, absent, () => make().sort((a, b) => a - b), () => make().sort((a, b) => b - a)]) same(name, from, order);
            same(name, make, () => NaN);
            same(name, make, (a, b) => String(order(a, b)));
            same(name, make, () => { throw 'stop'; });
        }",
    );
}

#[test]
fn a_function_that_contradicts_itself_loses_no_element() {
    agree(
        "for (let n = 0; n < 70; n++) for (let kind = 0; kind < 3; kind++) {
            const all = Array.from({ length: n }, (_, i) => i), list = [...all];
            let state = n;
            defined.sort.call(list, () => {
                state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
                return [-1, 1, (state >>> 16) % 3 - 1][kind];
            });
            if (shown(list.sort((a, b) => a - b)) !== shown(all)) wrong.push(n + ' elements, ' + kind);
        }",
    );
}

#[test]
fn a_long_list_that_is_in_order_is_compared_at_the_seams_only() {
    agree(
        "let calls = 0;
        defined.sort.call(Array.from({ length: 1024 }, (_, i) => i), (a, b) => { calls++; return a - b; });
        // Runs shorter than eight are merged: 512 with 1, 256 with 2 and 128 with 4 each.
        if (calls !== 3 * 512 + 127) wrong.push(calls);",
    );
}

#[test]
fn maps_sets_and_lists_from_something_else_give_the_same() {
    agree(
        "let on;
        for (const make of [() => on = new Map([[1, 'a'], ['k', undefined], [NaN, 3]]), () => on = new Map(), () => on = new Set([1, 'b', undefined])]) {
            same('forEachPair', make, () => {});
            same('forEachPair', make, () => {}, {});
            same('forEachPair', make, () => { on.delete(1); });
            same('forEachPair', make, () => { throw 'stop'; });
        }
        const sources = [
            { length: 3 }, { length: 2, 0: 'a' }, { length: '2' }, { length: -1 }, { length: 1.5 }, {}, { length: NaN }, [1, , 3], 'text', new Set([1, 2]), 5, null, undefined,
        ];
        for (const source of sources) {
            const run = (from) => { try { return from(source, (x, i) => [x, i]); } catch (e) { return e.name; } };
            const [a, b] = [run((...args) => Array.from(...args)), run((...args) => defined.from(...args))].map(shown);
            if (a !== b) wrong.push(a + ' is not ' + b);
        }",
    );
}
