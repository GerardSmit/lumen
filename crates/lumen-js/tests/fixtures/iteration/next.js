function* values() { yield 3; yield 5; yield 7; }
function read(source) {
    const seen = [];
    for (const value of source) seen.push(value);
    return seen.join();
}
let warm = 0;
for (let i = 0; i < 1200; i++) warm += read(values()).length;
let log = "", closed = 0;
function custom(fail) {
    let k = 0;
    return {
        [Symbol.iterator]() { return this; },
        next() {
            this.next = () => { throw "replaced"; };
            const n = k++;
            return {
                get done() { log += "d"; return n === 3; },
                get value() { log += "v"; if (fail) throw "!"; return 3 + 2 * n; }
            };
        },
        return() { closed++; return {}; }
    };
}
const first = read(custom(false)), trace = log;
log = "";
try { read(custom(true)); } catch (e) { log += e; }
const failure = log;
const [head] = custom(false);
[warm, first, trace, read([9, 10]), read(values()), failure, closed].join("|")
