//! Natives of numbers and booleans only (`FnDesc::raw`): native code calls them on plain words, with
//! what an ordinary call returns and throws.

use lumen_js::embed::Value;
use lumen_js::Engine;

#[lumen_bind::module(name = "words")]
pub mod words {
    use lumen_bind::{NativeError, NativeResult};

    #[op]
    pub fn scale(x: f64, n: i32, up: bool) -> NativeResult<i64> {
        match n {
            0 => Err(NativeError::value_error("scale by nothing")),
            _ => Ok(if up { x.ceil() } else { x.floor() } as i64 * i64::from(n)),
        }
    }

    #[op]
    pub fn pack(high: u32, low: u32) -> u64 {
        u64::from(high) << 32 | u64::from(low)
    }

    #[op]
    pub fn whole(n: u64) -> bool {
        n % 2 == 0
    }

    #[op]
    pub fn half(x: f32) -> f32 {
        x / 2.0
    }

    #[op]
    pub fn note(n: i64) {
        let _ = n;
    }

    /// A result type of an embedder that is a number to every language.
    pub struct Entity(u64);

    impl lumen_bind::RawRet for Entity {
        const RAW: lumen_bind::Raw = lumen_bind::Raw::U64;
        fn into_word(self) -> Result<u64, NativeError> {
            Ok(self.0)
        }
    }

    impl<H: lumen_bind::Host> lumen_bind::IntoRet<H> for Entity {
        const MAY_RUN: bool = false;
        fn into_ret(self, ctx: &mut H::Ctx) -> Result<H::Value, H::Error> {
            H::from_int(ctx, self.0.into())
        }
    }

    type Found<T> = NativeResult<T>;

    #[op]
    pub fn entity(index: u32) -> Found<Entity> {
        Ok(Entity(u64::from(index) + 1))
    }
}

const SCRIPT: &str = r#"(() => {
    const text = f => { try { return Object.is(f(), -0) ? "-0" : String(f()); } catch (e) { return `${e.name}: ${e.message} ${/words|scale|pack|whole|half|note/.test(e.stack)}`; } };
    const scale = (x, n, up, times) => { let r; for (let i = 0; i < times; i++) r = words.scale(x, n, up); return r; };
    const pack = (a, b, times) => { const f = words.pack; let r; for (let i = 0; i < times; i++) r = f(a, b); return r; };
    const whole = (n, times) => { let r; for (let i = 0; i < times; i++) r = words.whole(n); return r; };
    const half = (x, times) => { let r; for (let i = 0; i < times; i++) r = words.half(x); return r; };
    const note = (n, times) => { let r; for (let i = 0; i < times; i++) { words.note(n); r = words.note(n); } return r; };
    const entity = (n, times) => { let r = 0; for (let i = 0; i < times; i++) r += words.entity(i); return r; };
    const least = (n, times) => { let r; for (let i = 0; i < times; i++) r = words.scale(n); return r; };
    const hot = 30000, out = [];
    scale(2.5, 3, true, hot); pack(1, 2, hot); whole(4, hot); half(3, hot); note(1, hot);
    for (const [f, ...args] of [
        [scale, 2.5, 3, true], [scale, -2.5, -3, false], [scale, 0, -5, false], [scale, 1, 0, true],
        [scale, "2.5", 3, true], [scale, 1, 2 ** 31, true], [scale, 1, 1.5, true], [scale, undefined, 1, true],
        [scale, 1, NaN, true], [scale, 1e300, 1, true], [scale, 1, 1, 1], [scale, { valueOf: () => 7 }, 2, true], [scale, 1, 1n, true],
        [pack, 2 ** 20, 7], [pack, 2 ** 21 - 1, 2 ** 32 - 1], [pack, 2 ** 21, 0], [pack, -1, 7], [pack, 2 ** 32, 7],
        [whole, 2 ** 53 - 2], [whole, 2 ** 53], [whole, -2], [whole, -0], [whole, 0.5],
        [half, 0.1], [half, -0], [half, NaN], [half, null], [note, 5], [note, -(2 ** 53) + 1], [note, 2 ** 63], [entity, 0], [least, 1],
    ]) {
        const once = text(() => f(...args, 1)), often = text(() => f(...args, hot));
        if (once !== often && f !== entity) throw new Error(`${f.name}(${args.map(String)}): ${often} is not ${once}`);
        out.push(often);
    }
    // Another function under the same name, and the first again.
    const own = words.half;
    words.half = x => `mine ${x}`;
    out.push(half(3, hot));
    words.half = own;
    out.push(half(3, hot));
    return out.join("|");
})()"#;

#[test]
fn native_code_calls_them_as_the_interpreter_does() {
    let run = |hot: bool| {
        let mut engine = Engine::new();
        assert!(engine.define_module::<words::Module>().is_ok());
        #[cfg(feature = "jit")]
        engine.set_jit_mode(if hot { lumen_js::JitMode::Hot } else { lumen_js::JitMode::Disabled });
        let _ = hot;
        match engine.eval_value(SCRIPT).unwrap() {
            Ok(Value::Str(text)) => text.to_string(),
            Ok(_) => panic!("no text"),
            Err(e) => panic!("{}", engine.ctx().coerce_string(&e).map(|s| s.to_string()).unwrap_or_default()),
        }
    };
    let cold = run(false);
    assert_eq!(run(true), cold);
    let out: Vec<&str> = cold.split('|').collect();
    assert_eq!(out[..4], ["9", "9", "0", "RangeError: scale by nothing true"]);
    assert_eq!(out[14], "9007199254740991");
    assert!(out[15].starts_with("RangeError"), "{}", out[15]);
    assert_eq!(out[27], "undefined");
    assert_eq!(out[30], "450015000");
    assert_eq!(out[32..], ["mine 3", "1.5"]);
}
