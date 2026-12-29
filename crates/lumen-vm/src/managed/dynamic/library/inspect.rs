//! Console inspection of tables and functions: bracketed, indented and wrapped at 80 columns, with
//! numeric arrays set in columns.
use super::*;
use alloc::{format, string::String};

const BREAK: usize = 80;
const MAX_DEPTH: usize = 2;
const MAX_ITEMS: usize = 100;
const COMPACT: usize = 3;

struct Inspect<'a> {
    ctx: &'a Context,
    seen: Vec<Value>,
    indent: usize,
    current: usize,
}

/// The inspected form of a table, a class or a function where the language prints values that way.
pub(super) fn inspect_if(ctx: &Context, v: &Value) -> Res<Option<String>> {
    if ctx.rules().has(Rules::INSPECTS_VALUES) { inspect(ctx, v) } else { Ok(None) }
}

/// The inspected form of a table, a class or a function; None for any other value.
pub(super) fn inspect(ctx: &Context, v: &Value) -> Res<Option<String>> {
    if v.table_kind().is_none() && v.with_function(|f| f.index).is_none() && v.tag() != abi::NATIVE { return Ok(None); }
    let mut walk = Inspect { ctx, seen: Vec::new(), indent: 0, current: 0 };
    walk.value(v, 0).map(Some)
}

fn identifier(key: &str) -> bool {
    let mut chars = key.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

fn quote(s: &str) -> String {
    let q = if !s.contains('\'') { '\'' } else if !s.contains('"') { '"' } else if !s.contains('`') { '`' } else { '\'' };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(q);
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\\' => out.push_str("\\\\"),
            c if c == q => { out.push('\\'); out.push(c); }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\x{:02X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(q);
    out
}

fn width(s: &str) -> usize { s.chars().count() }

fn pad(s: &str, to: usize, start: bool) -> String {
    let fill = to.saturating_sub(width(s));
    let mut out = String::with_capacity(s.len() + fill);
    if start { out.extend(core::iter::repeat(' ').take(fill)); }
    out.push_str(s);
    if !start { out.extend(core::iter::repeat(' ').take(fill)); }
    out
}

impl Inspect<'_> {
    fn text(&self, v: &Value) -> Option<String> {
        self.ctx.text_of(v).map(|t| String::from_utf8_lossy(t.bytes()).into_owned())
    }

    fn field(&self, v: &Value, name: &str) -> Res<Option<Value>> {
        let key = self.ctx.new_text(name)?;
        Ok(self.ctx.lookup(v, &key)?.filter(|f| !f.is_nil()))
    }

    fn class_name(&self, class: &Value) -> Res<Option<String>> {
        if let Some(name) = class.with_table(|t| (t.kind == abi::CLASS).then(|| t.name.clone())).flatten() {
            return Ok(self.text(&name).filter(|n| !n.is_empty()));
        }
        let named = function_name(self.ctx, class)?;
        Ok(self.text(&named).filter(|n| !n.is_empty()))
    }

    fn constructor_name(&self, v: &Value) -> Res<Option<String>> {
        let Some(class) = self.field(v, "constructor")? else { return Ok(None) };
        self.class_name(&class)
    }

    fn value(&mut self, v: &Value, depth: usize) -> Res<String> {
        let ctx = self.ctx;
        if let Some(t) = self.text(v) {
            if super::super::text::is_symbol(v) { return ctx.display(v, false); }
            return Ok(quote(&t));
        }
        if v.table_kind().is_none() {
            if v.tag() == abi::NATIVE || v.with_function(|f| f.index).is_some() {
                let name = function_name(ctx, v)?;
                return Ok(match self.text(&name).filter(|n| !n.is_empty()) {
                    Some(n) => format!("[Function: {n}]"),
                    None => String::from("[Function (anonymous)]"),
                });
            }
            let mut shown = ctx.display(v, false)?;
            #[cfg(feature = "aot-bigint")]
            if ctx.is_big(v) { shown.push('n'); }
            if v.tag() == abi::NUM && v.as_num().is_some_and(|n| n == 0.0 && n.is_sign_negative()) { shown = String::from("-0"); }
            return Ok(shown);
        }
        if self.seen.iter().any(|s| s.same(v)) { return Ok(String::from("[Circular *1]")); }
        let kind = v.table_kind().unwrap_or(abi::OBJECT);
        if kind == abi::CLASS { return self.class(v); }
        if let Some(done) = self.special(v)? { return Ok(done); }
        let label = if kind == abi::OBJECT { self.constructor_name(v)?.filter(|n| n != "Object") } else { None };
        if depth > MAX_DEPTH {
            return Ok(match kind {
                abi::LIST => String::from("[Array]"),
                abi::MAP => String::from("[Map]"),
                abi::SET => String::from("[Set]"),
                _ => format!("[{}]", label.as_deref().unwrap_or("Object")),
            });
        }
        ctx.push(&mut self.seen, v.clone())?;
        self.current = depth;
        let result = self.entries(v, kind, label, depth);
        self.seen.pop();
        result
    }

    fn class(&self, v: &Value) -> Res<String> {
        let name = self.class_name(v)?;
        let base = v.read_table(|t| t.proto.clone()).filter(|p| p.table_kind().is_some());
        let parent = match base {
            Some(p) => self.constructor_name(&p)?,
            None => None,
        };
        Ok(match (name, parent) {
            (Some(n), Some(p)) => format!("[class {n} extends {p}]"),
            (Some(n), None) => format!("[class {n}]"),
            (None, _) => String::from("[class (anonymous)]"),
        })
    }

    fn special(&mut self, v: &Value) -> Res<Option<String>> {
        let ctx = self.ctx;
        if v.table_kind() != Some(abi::OBJECT) { return Ok(None); }
        if let Some((iso, time)) = self.field(v, "toISOString")?.zip(self.field(v, "getTime")?) {
            if ctx.is_callable(&iso) && ctx.is_callable(&time) {
                let time = ctx.call_value(&time, vec![v.clone()])?;
                if time.as_num().is_some_and(f64::is_nan) { return ctx.display(v, false).map(Some); }
                let made = ctx.call_value(&iso, vec![v.clone()])?;
                return Ok(self.text(&made));
            }
        }
        if self.field(v, "message")?.is_some_and(|m| self.text(&m).is_some()) && self.field(v, "name")?.is_some() {
            return ctx.display(v, false).map(Some);
        }
        Ok(None)
    }

    fn child(&mut self, v: &Value, depth: usize) -> Res<String> {
        self.indent += 2;
        let shown = self.value(v, depth + 1);
        self.indent -= 2;
        shown
    }

    fn entries(&mut self, v: &Value, kind: u32, label: Option<String>, depth: usize) -> Res<String> {
        let ctx = self.ctx;
        let mut output: Vec<String> = Vec::new();
        let mut items: Vec<Value> = Vec::new();
        let (open, close);
        let mut array = false;
        match kind {
            abi::LIST => {
                array = true;
                items = snapshot_holes(ctx, v)?;
                let mut holes = 0usize;
                let mut shown = 0usize;
                for item in &items {
                    if shown >= MAX_ITEMS { break; }
                    if item.tag() == abi::HOLE { holes += 1; shown += 1; continue; }
                    if holes > 0 {
                        output.push(format!("<{holes} empty item{}>", if holes > 1 { "s" } else { "" }));
                        holes = 0;
                    }
                    output.push(self.child(item, depth)?);
                    shown += 1;
                }
                if holes > 0 { output.push(format!("<{holes} empty item{}>", if holes > 1 { "s" } else { "" })); }
                if items.len() > MAX_ITEMS {
                    let more = items.len() - MAX_ITEMS;
                    output.push(format!("... {more} more item{}", if more > 1 { "s" } else { "" }));
                }
                open = String::from("[");
                close = "]";
            }
            abi::MAP => {
                for (k, val) in super::maps::pairs(ctx, v)? {
                    let key = self.child(&k, depth)?;
                    let value = self.child(&val, depth)?;
                    output.push(format!("{key} => {value}"));
                }
                open = format!("Map({}) {{", output.len());
                close = "}";
            }
            abi::SET => {
                for item in snapshot(ctx, v)? { output.push(self.child(&item, depth)?); }
                open = format!("Set({}) {{", output.len());
                close = "}";
            }
            _ => {
                for (k, val) in super::maps::pairs(ctx, v)? {
                    let Some(key) = self.text(&k) else { continue };
                    if key.starts_with('\0') || key.starts_with('%') { continue; }
                    let shown = self.child(&val, depth)?;
                    output.push(format!("{}: {shown}", if identifier(&key) { key } else { quote(&key) }));
                }
                open = match &label { Some(l) => format!("{l} {{"), None => String::from("{") };
                close = "}";
            }
        }
        if output.is_empty() {
            return Ok(match kind {
                abi::LIST => String::from("[]"),
                _ => format!("{open}{close}"),
            });
        }
        let entries = output.len();
        if array && entries > 6 { output = self.group(output, &items, items.len() > MAX_ITEMS); }
        if self.current.saturating_sub(depth) < COMPACT && entries == output.len() {
            let start = output.len() + self.indent + open.len() + 10;
            if self.fits(&output, start) {
                let joined = output.join(", ");
                if !joined.contains('\n') { return Ok(format!("{open} {joined} {close}")); }
            }
        }
        let indentation = format!("\n{}", " ".repeat(self.indent));
        let separator = format!(",{indentation}  ");
        Ok(format!("{open}{indentation}  {}{indentation}{close}", output.join(&separator)))
    }

    fn numeric(&self, x: &Value) -> bool {
        if matches!(x.tag(), abi::INT | abi::INT32 | abi::NUM | abi::FLOAT32) { return true; }
        #[cfg(feature = "aot-bigint")]
        if self.ctx.is_big(x) { return true; }
        false
    }

    fn fits(&self, output: &[String], start: usize) -> bool {
        let mut total = output.len() + start;
        if total + output.len() > BREAK { return false; }
        for s in output {
            total += width(s);
            if total > BREAK { return false; }
        }
        true
    }

    fn group(&self, output: Vec<String>, values: &[Value], more: bool) -> Vec<String> {
        let count = if more { output.len() - 1 } else { output.len() };
        let lens: Vec<usize> = output.iter().take(count).map(|s| width(s)).collect();
        let total: usize = lens.iter().map(|l| l + 2).sum();
        let max = lens.iter().copied().max().unwrap_or(0);
        let actual = max + 2;
        if !(actual * 3 + self.indent < BREAK && (total as f64 / actual as f64 > 5.0 || max <= 6)) { return output; }
        let bias = libm::sqrt((actual as f64 - total as f64 / output.len() as f64).max(0.0));
        let biased = (actual as f64 - 3.0 - bias).max(1.0);
        let columns = libm::floor(libm::sqrt(2.5 * biased * count as f64) / biased + 0.5)
            .min(libm::floor(((BREAK - self.indent) / actual) as f64))
            .min((COMPACT * 4) as f64)
            .min(15.0) as usize;
        if columns <= 1 { return output; }
        let mut widest = Vec::with_capacity(columns);
        for c in 0..columns {
            let mut line = 0;
            let mut j = c;
            while j < count {
                line = line.max(lens[j]);
                j += columns;
            }
            widest.push(line + 2);
        }
        let numeric = (0..output.len()).all(|i| values.get(i).is_some_and(|x| self.numeric(x)));
        let mut rows = Vec::new();
        let mut i = 0;
        while i < count {
            let end = (i + columns).min(count);
            let mut row = String::new();
            for j in i..end - 1 {
                row.push_str(&pad(&format!("{}, ", output[j]), widest[j - i], numeric));
            }
            let last = end - 1;
            if numeric { row.push_str(&pad(&output[last], widest[last - i] - 2, true)); } else { row.push_str(&output[last]); }
            rows.push(row);
            i += columns;
        }
        if more { rows.push(output[count].clone()); }
        rows
    }
}
