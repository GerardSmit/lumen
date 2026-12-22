//! The Luau adapter: runs a script as `lumen-cli script.luau` does, with its output sent to the
//! client; expressions are compiled as Luau with the frame's variables as locals.

use std::rc::Rc;

use lumen_luau::lang::ProtoInfo;
use lumen_luau::{Runtime, Value};
use lumen_vm::bytecode::Proto;
use serde_json::Value as Json;

use crate::{Adapter, Output};

#[derive(Default)]
pub struct Luau {
    rt: Option<Runtime>,
    program: String,
    args: Vec<String>,
}

impl Luau {
    pub fn new() -> Luau {
        Luau::default()
    }
}

fn is_name(s: &str) -> bool {
    let mut c = s.chars();
    c.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && c.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

impl Adapter for Luau {
    type L = Runtime;

    fn launch(&mut self, args: &Json, out: Output) -> Result<(), String> {
        let program = args["program"].as_str().ok_or("launch: `program` is required")?;
        if let Some(cwd) = args["cwd"].as_str().filter(|s| !s.is_empty()) {
            std::env::set_current_dir(cwd).map_err(|e| format!("{cwd}: {e}"))?;
        }
        self.program = program.to_string();
        self.args = args["args"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a.as_str().map(String::from))
            .collect();
        let mut rt = Runtime::new();
        lumen_luau::cli::install_cli_extensions(&mut rt);
        rt.access = lumen_os::access::Access::full();
        rt.script_dir = std::path::Path::new(program).parent().map(|p| p.to_path_buf());
        rt.output = Box::new(move |b| out.write("stdout", b));
        lumen_luau::cli::set_arg_table(&mut rt, program, &self.args);
        self.rt = Some(rt);
        Ok(())
    }

    fn lang(&mut self) -> &mut Runtime {
        self.rt.as_mut().expect("launched")
    }

    fn run(&mut self) -> Result<i32, String> {
        let src = std::fs::read(&self.program).map_err(|e| format!("{}: {e}", self.program))?;
        let chunk = format!("@{}", self.program);
        let args: Vec<Value> = self.args.iter().map(Value::str).collect();
        let rt = self.lang();
        match rt.load(&src, &chunk).and_then(|f| rt.run_main(f, &args)) {
            Ok(_) => Ok(0),
            Err(e) => Err(lumen_luau::cli::error_report(rt, &e)),
        }
    }

    fn source(p: &Proto<Runtime>) -> Option<String> {
        let info: &ProtoInfo = &p.data;
        (!info.builtin && !info.src.starts_with('[')).then(|| info.src.to_string())
    }

    fn frame_name(p: &Proto<Runtime>) -> String {
        if p.data.main { "main chunk".into() } else { p.name.to_string() }
    }

    fn hidden(p: &Proto<Runtime>) -> bool {
        p.data.builtin
    }

    fn evaluate(rt: &mut Runtime, scope: &[(Rc<str>, Value)], expr: &str) -> Result<Value, String> {
        let names: Vec<&(Rc<str>, Value)> = scope.iter().filter(|(n, _)| is_name(n)).collect();
        let mut src = String::new();
        if !names.is_empty() {
            let list: Vec<&str> = names.iter().map(|(n, _)| &**n).collect();
            src = format!("local {} = ...\n", list.join(", "));
        }
        src += &format!("return ({expr})");
        let f = rt.load(src.as_bytes(), "=(eval)").map_err(|e| e.message())?;
        let args: Vec<Value> = names.iter().map(|(_, v)| v.clone()).collect();
        let mut out = Vec::new();
        rt.call_into(&f, &args, &mut out).map_err(|e| e.message())?;
        Ok(out.into_iter().next().unwrap_or_default())
    }

    fn truthy(v: &Value) -> bool {
        !matches!(v, Value::Nil | Value::Bool(false))
    }
}
