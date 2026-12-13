//! The Python adapter: runs a script as `lumen-py script.py` does, on the shared loop, with its
//! output sent to the client; expressions are evaluated with `eval` over the frame's variables.

use std::rc::Rc;

use lumen_py::object::Value;
use lumen_py::vm::{dict_get_str, dict_set_str};
use lumen_py::Interp;
use lumen_vm::bytecode::Proto;
use serde_json::Value as Json;

use crate::{Adapter, Output};

#[derive(Default)]
pub struct Python {
    it: Option<Interp>,
    program: String,
    args: Vec<String>,
}

impl Python {
    pub fn new() -> Python {
        Python::default()
    }
}

struct Sink(Output);

impl lumen_py::Output for Sink {
    fn write_stdout(&mut self, bytes: &[u8]) {
        self.0.write("stdout", bytes);
    }

    fn write_stderr(&mut self, bytes: &[u8]) {
        self.0.write("stderr", bytes);
    }
}

impl Adapter for Python {
    type L = Interp;

    fn launch(&mut self, args: &Json, out: Output) -> Result<(), String> {
        let program = args["program"].as_str().ok_or("launch: `program` is required")?;
        if let Some(cwd) = args["cwd"].as_str().filter(|s| !s.is_empty()) {
            std::env::set_current_dir(cwd).map_err(|e| format!("{cwd}: {e}"))?;
        }
        // The debugger works on the shared loop only.
        std::env::set_var("LUMEN_PY_LOOP", "shared");
        if !lumen_py::shared::enabled() {
            return Err("the shared loop was already turned off in this process".into());
        }
        self.program = program.to_string();
        self.args = args["args"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a.as_str().map(String::from))
            .collect();
        let mut it = Interp::new();
        it.set_output(Box::new(Sink(out)));
        let mut argv = vec![self.program.clone()];
        argv.extend(self.args.iter().cloned());
        it.set_argv(&argv);
        self.it = Some(it);
        Ok(())
    }

    fn lang(&mut self) -> &mut Interp {
        self.it.as_mut().expect("launched")
    }

    fn run(&mut self) -> Result<i32, String> {
        let program = self.program.clone();
        let it = self.lang();
        lumen_py::shared::set_debugged(true);
        let code = it.run_file(&program);
        lumen_py::shared::set_debugged(false);
        Ok(code)
    }

    fn source(p: &Proto<Interp>) -> Option<String> {
        let code = p.data.code.upgrade()?;
        let f = code.filename.to_string();
        (!f.starts_with('<')).then_some(f)
    }

    fn evaluate(it: &mut Interp, scope: &[(Rc<str>, Value)], expr: &str) -> Result<Value, String> {
        let globals = it.new_dict();
        dict_set_str(&globals, "__builtins__", Value::Obj(it.builtins.clone()));
        for (n, v) in scope {
            if !matches!(v, Value::Unbound) {
                dict_set_str(&globals, n, v.clone());
            }
        }
        let eval = dict_get_str(&it.builtins, "eval").ok_or("no eval")?;
        it.call(&eval, vec![Value::str(expr), Value::Obj(globals)], Vec::new()).map_err(|e| it.exc_message(&e))
    }

    fn truthy(v: &Value) -> bool {
        match v {
            Value::None | Value::Unbound | Value::Bool(false) | Value::Int(0) => false,
            Value::Float(f) => *f != 0.0,
            _ => true,
        }
    }
}
