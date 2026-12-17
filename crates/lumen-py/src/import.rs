//! Module system: file imports, packages, relative imports, `sys.modules`, and the program entry.

#[cfg(feature = "aot-control")]
mod control;
#[cfg(feature = "aot-stream")]
mod output;
#[cfg(feature = "aot-dynamic")]
mod dynamic;

use crate::dict::PyDict;
use crate::object::*;
use crate::platform::{parent_dir, FoundModule};
use crate::vm::*;
use lumen_common::limits::StopFlags;
use std::cell::RefCell;
use std::rc::Rc;

/// The encoding a `coding[:=]` comment line declares (`^[ \t\f]*#.*?coding[:=][ \t]*([-\w.]+)`).
fn coding_cookie(line: &[u8]) -> Option<String> {
    let rest = line
        .iter()
        .position(|&b| !matches!(b, b' ' | b'\t' | b'\x0c'))
        .map(|i| &line[i..])?;
    if rest.first() != Some(&b'#') {
        return None;
    }
    let at = rest
        .windows(7)
        .position(|w| w.starts_with(b"coding") && matches!(w[6], b':' | b'='))?;
    let tail = &rest[at + 7..];
    let tail = &tail[tail
        .iter()
        .position(|&b| b != b' ' && b != b'\t')
        .unwrap_or(tail.len())..];
    let n = tail
        .iter()
        .take_while(|&&b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        .count();
    (n > 0).then(|| String::from_utf8_lossy(&tail[..n]).into_owned())
}

/// The tokenizer's `get_normal_name`: UTF-8 and Latin-1 aliases spelled one way.
fn normal_encoding_name(enc: &str) -> String {
    let low: String = enc
        .chars()
        .take(12)
        .map(|c| {
            if c == '_' {
                '-'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect();
    let is = |name: &str| low == name || low.starts_with(&format!("{name}-"));
    if is("utf-8") {
        "utf-8".to_string()
    } else if is("latin-1") || is("iso-8859-1") || is("iso-latin-1") {
        "iso-8859-1".to_string()
    } else {
        enc.to_string()
    }
}

/// `^[ \t\f]*(?:[#\r\n]|$)`: only a comment or nothing.
fn is_blank_or_comment(line: &[u8]) -> bool {
    match line.iter().find(|&&b| !matches!(b, b' ' | b'\t' | b'\x0c')) {
        None => true,
        Some(b) => matches!(b, b'#' | b'\r'),
    }
}

/// What a natively imported module's `__spec__` is made with, once importlib is installed.
#[derive(Default)]
struct ImportlibHooks {
    spec_from_file: Option<Value>,
    spec_from_loader: Option<Value>,
    builtin_importer: Option<Value>,
    init_module_attrs: Option<Value>,
}

#[cfg(feature = "llvm")]
fn plain_declaration(f: &crate::ast::FunctionDef, resumable: bool) -> Result<(), String> {
    use crate::ast::ExprKind;
    if (f.is_async && !resumable) || !f.decorators.is_empty()
        || !f.type_params.is_empty() || f.args.vararg.is_some() || f.args.kwarg.is_some()
        || !f.args.defaults.is_empty() || !f.args.kwonlyargs.is_empty()
    {
        return Err(format!("{} is not a unique, plain Python function", f.name));
    }
    for annotation in f.args.posonlyargs.iter().chain(&f.args.args)
        .filter_map(|a| a.annotation.as_ref()).chain(f.returns.iter())
    {
        if !matches!(&annotation.kind, ExprKind::Name { id, .. } if &**id == "float") {
            return Err("closed Python annotations must be float".into());
        }
    }
    Ok(())
}

/// Translate a program for the dynamic tier: every register a tagged word, every operation a
/// shared service. Code the tier cannot express is an error naming the operation.
#[cfg(feature = "aot-dynamic")]
pub fn compile_dynamic(compiler: &mut lumen_vm::bytecode::jit::llvm::Compiler, source: &str, path: &str) -> Result<(), String> {
    dynamic::compile(compiler, source, path)
}

impl Interp {
    pub fn new_module(&mut self, name: &str) -> Obj {
        let d = Object::new(Kind::Dict(RefCell::new(PyDict::new())));
        dict_set_str(&d, "__name__", Value::str(name));
        dict_set_str(&d, "__doc__", Value::None);
        dict_set_str(&d, "__package__", Value::None);
        dict_set_str(&d, "__spec__", Value::None);
        dict_set_str(&d, "__loader__", Value::None);
        Object::with_dict(Kind::Module, d)
    }

    pub fn module_dict(&self, m: &Obj) -> Obj {
        match m.dict.borrow().as_ref() {
            Some(d) => d.clone(),
            None => Object::new(Kind::Dict(RefCell::new(PyDict::new()))),
        }
    }

    pub fn register_module(&mut self, name: &str, m: &Obj) {
        dict_set_str(&self.modules.clone(), name, Value::Obj(m.clone()));
    }

    /// A `SyntaxError` (or the `IndentationError` / `TabError` its message calls for) at
    /// `line`, 0-based column `col` (`None`: unknown) of `src`.
    pub fn syntax_error(
        &mut self,
        msg: &str,
        file: &str,
        line: u32,
        col: Option<u32>,
        src: &str,
    ) -> Obj {
        let text = src
            .split_inclusive('\n')
            .nth((line as usize).wrapping_sub(1))
            .map(|l| match l.ends_with('\n') {
                true => l.to_string(),
                false => format!("{l}\n"),
            });
        let text = text.map_or(Value::None, Value::string);
        let col = col.or((line > 0).then_some(0));
        let offset = col.map_or(Value::None, |c| Value::Int(c as i64 + 1));
        let end_offset = col.map_or(Value::None, |c| Value::Int(c as i64 + 2));
        let detail = Value::tuple(vec![
            Value::str(file),
            Value::Int(line as i64),
            offset,
            text,
            Value::Int(line as i64),
            end_offset,
        ]);
        let cls = Value::Obj(self.exc_type(syntax_error_kind(msg)));
        match self.call(&cls, vec![Value::str(msg), detail], Vec::new()) {
            Ok(Value::Obj(e)) => e,
            Ok(_) => self.new_exc_str("SyntaxError", msg),
            Err(e) => e,
        }
    }

    /// Source bytes as text, as CPython's tokenizer decodes them (PEP 263): a UTF-8 BOM, else a
    /// `coding` cookie on the first or second line, else UTF-8.
    pub fn decode_source(&mut self, data: &[u8], filename: &str) -> R<String> {
        let (bom, body) = match data.strip_prefix(b"\xef\xbb\xbf") {
            Some(rest) => (true, rest),
            None => (false, data),
        };
        let mut lines = body.split(|&b| b == b'\n');
        let first = lines.next().unwrap_or_default();
        let mut cookie = coding_cookie(first).map(|c| (c, 1));
        if cookie.is_none() && is_blank_or_comment(first) {
            cookie = lines.next().and_then(coding_cookie).map(|c| (c, 2));
        }
        let enc = cookie.map_or_else(|| "utf-8".to_string(), |(c, _)| normal_encoding_name(&c));
        if bom && enc != "utf-8" {
            return Err(self.syntax_error(
                &format!("encoding problem: {enc} with BOM"),
                filename,
                0,
                None,
                "",
            ));
        }
        match self.decode_bytes(body, &enc, "strict") {
            Ok(s) => Ok(s),
            Err(e) if self.exc_is(&e, "LookupError") => {
                Err(self.syntax_error(&format!("unknown encoding: {enc}"), filename, 0, None, ""))
            }
            Err(e) => {
                // CPython's tokenizer reports the line holding the bad bytes, decoding only those.
                let field = |n: &str| e.dict.borrow().as_ref().and_then(|d| dict_get_str(d, n));
                let (start, end) = match (field("start"), field("end")) {
                    (Some(Value::Int(a)), Some(Value::Int(b))) => (a as usize, b as usize),
                    _ => (0, 0),
                };
                let e = match start < end && end <= body.len() {
                    true => self
                        .decode_bytes(&body[start..end], &enc, "strict")
                        .err()
                        .unwrap_or(e),
                    false => e,
                };
                let msg = self.str_of(&Value::Obj(e)).unwrap_or_default();
                let line = body[..start.min(body.len())]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count() as u32
                    + 1;
                Err(self.syntax_error(&format!("(unicode error) {msg}"), filename, line, None, ""))
            }
        }
    }

    pub fn compile_source(&mut self, src: &str, filename: &str) -> R<Rc<crate::bytecode::Code>> {
        self.compile_source_mode(src, filename, false)
    }

    pub fn compile_source_mode(
        &mut self,
        src: &str,
        filename: &str,
        interactive: bool,
    ) -> R<Rc<crate::bytecode::Code>> {
        let parsed = crate::limits::with_literal_digit_limit(self.int_max_str_digits, || {
            crate::parser::parse(src, filename)
        });
        let module = match parsed {
            Ok(m) => m,
            Err(e) => return Err(self.syntax_error(&e.msg, filename, e.line, Some(e.col), src)),
        };
        self.compile_parsed_source(&module, src, filename, interactive)
    }

    fn compile_parsed_source(
        &mut self, module: &crate::ast::Module, src: &str, filename: &str, interactive: bool,
    ) -> R<Rc<crate::bytecode::Code>> {
        let mut warnings = Vec::new();
        let compiled = crate::compile::compile_module(module, filename, interactive, &mut warnings);
        self.emit_syntax_warnings(&warnings, filename, src)?;
        match compiled {
            Ok(c) => Ok(c),
            Err(e) => Err(self.syntax_error(&e.msg, filename, e.line, None, src)),
        }
    }

    /// `_PyErr_EmitSyntaxWarning` for each warning; one that the filters turn into an error is
    /// raised as a `SyntaxError` at its location.
    pub fn emit_syntax_warnings(&mut self, warnings: &[crate::compile::CompileWarning], filename: &str, src: &str) -> R<()> {
        for w in warnings {
            match crate::builtins::warningsm::warn_explicit_category(self, "SyntaxWarning", &w.msg, filename, w.line) {
                Ok(()) => {}
                Err(e) if self.exc_is(&e, "SyntaxWarning") => {
                    // CPython reads the line back from the file, so code compiled from a string has no text.
                    let text = if filename.starts_with('<') { "" } else { src };
                    return Err(self.syntax_error(&w.msg, filename, w.line, Some(w.col), text));
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn sys_dict(&self) -> Option<Obj> {
        self.sys_module.as_ref().map(|m| self.module_dict(m))
    }

    pub fn set_argv(&mut self, argv: &[String]) {
        self.argv = argv.to_vec();
        if let Some(d) = self.sys_dict() {
            dict_set_str(
                &d,
                "argv",
                Value::list(argv.iter().map(|a| Value::str(a)).collect()),
            );
        }
    }

    /// Sets `sys.path`; the first entry is also where top-level imports resolve first.
    pub fn set_path(&mut self, dirs: &[String]) {
        self.script_dir = dirs.first().cloned().unwrap_or_else(|| ".".into());
        self.path_set = true;
        if let Some(d) = self.sys_dict() {
            let mut entries: Vec<Value> = dirs.iter().map(|a| Value::str(a)).collect();
            entries.push(Value::str(crate::frozen::FROZEN_DIR));
            dict_set_str(&d, "path", Value::list(entries));
        }
    }

    /// Runs the file as `__main__`, returning its exit status. `sys.path` defaults to the file's
    /// directory unless [`Interp::set_path`] was called.
    pub fn run_file(&mut self, path: &str) -> i32 {
        let read = self.platform.borrow_mut().read_file(path);
        let src = match read {
            Ok(b) => match self.decode_source(&b, path) {
                Ok(s) => s,
                Err(e) => {
                    self.flush_out();
                    return self.report_uncaught(&e);
                }
            },
            Err(e) => {
                self.write_stderr(&format!("lumen-py: can't open file '{}': {}\n", path, e));
                return 2;
            }
        };
        if !self.path_set {
            let abs = self.platform.borrow_mut().canonicalize(path);
            self.set_path(&[parent_dir(&abs)]);
        }
        // CPython runs the script under its absolute path (`__file__`, tracebacks), joined to
        // the working directory without resolving links.
        let cwd = self.platform.borrow_mut().getcwd();
        let filename = match cwd {
            Ok(cwd) if !path.starts_with('/') && !std::path::Path::new(path).is_absolute() => format!("{}/{}", cwd.trim_end_matches('/'), path),
            _ => path.to_string(),
        };
        if self.argv.is_empty() {
            self.set_argv(&[path.to_string()]);
        }
        self.run_source(&src, &filename)
    }

    /// Runs `src` as the `__main__` module and returns its exit status (`SystemExit` codes
    /// included; uncaught exceptions are reported on stderr and give 1).
    pub fn run_source(&mut self, src: &str, filename: &str) -> i32 {
        self.run_main_code(filename, |it| it.compile_source(src, filename))
    }

    /// Runs a bytecode image (AOT-BC) as the `__main__` module, under the filename it was
    /// compiled from.
    pub fn run_image(&mut self, image: &[u8]) -> i32 {
        let filename = match lumen_common::aot::vm_image::parse(image) {
            Ok(img) => img.entry.to_owned(),
            Err(e) => {
                self.write_stderr(&format!("lumen-py: {e}\n"));
                return 2;
            }
        };
        if !self.path_set {
            let dir = parent_dir(&filename);
            self.set_path(&[dir]);
        }
        self.run_main_code(&filename, |it| crate::image::decode(it, image).map(|(c, _)| c).map_err(|e| it.value_error(&e)))
    }

    /// Compiles the file at `path` to a bytecode image (AOT-BC); the module runs under the
    /// path's absolute form, as [`Interp::run_file`] runs it.
    pub fn compile_image(&mut self, path: &str) -> Result<Vec<u8>, String> {
        let (filename, code) = self.compile_file_code(path)?;
        crate::image::encode(self, &code, &filename)
    }

    fn compile_file_code(&mut self, path: &str) -> Result<(String, Rc<crate::bytecode::Code>), String> {
        let bytes = self.platform.borrow_mut().read_file(path).map_err(|e| format!("{path}: {e}"))?;
        let src = self.decode_source(&bytes, path).map_err(|e| self.exc_message(&e))?;
        let filename = self.platform.borrow_mut().canonicalize(path);
        let code = self.compile_source(&src, &filename).map_err(|e| self.format_exception(&e))?;
        Ok((filename, code))
    }

    #[cfg(feature = "aot-suspension")]
    fn lower_resume(
        &self, codes: &[&Rc<crate::bytecode::Code>], cleanups: &std::collections::BTreeSet<String>,
        compiler: &mut lumen_vm::bytecode::jit::llvm::Compiler,
    ) -> Result<(), String> {
        use crate::bytecode::{CO_GENERATOR, CO_COROUTINE};
        use crate::shared::{ext, CodeSlot};
        use lumen_vm::bytecode::{Op, jit::llvm::{ManagedOp, ResumeBody, ResumeOp}};
        use lumen_vm::aot_abi as abi;
        let mut bodies = Vec::new();
        for &code in codes {
            let mode = match code.flags {
                CO_GENERATOR => abi::GENERATOR,
                CO_COROUTINE => abi::COROUTINE,
                _ => return Err("expected a Python generator or async def".into()),
            };
            let p = CodeSlot::proto(code).ok_or("missing Python resume body")?;
            if code.kwonly != 0 || !code.freevars.is_empty() || !code.cellvars.is_empty() {
                return Err("Python suspension needs plain positional parameters".into());
            }
            let mut plan = ResumeBody::new(p, 0..usize::from(p.nparams), mode);
            plan.unconditional_cleanup = cleanups.contains(&*code.qualname);
            // Both await and yield from end in the same initial None and
            // send/backedge pair. Prove the whole protocol before skipping it.
            let continuation = |at: usize, dst: usize| -> Result<usize, String> {
                let initial = p.insn(at).ok_or("missing initial send")?;
                let pc = at + usize::from(initial.len);
                let send = p.insn(pc).ok_or("missing yield-from send")?;
                let next = pc + usize::from(send.len);
                let back = p.insn(next).ok_or("missing send loop")?;
                if !ManagedOp::literal(&initial).and_then(|k| p.consts.get(k)).is_some_and(Value::is_none)
                    || initial.a() != dst + 1 || send.opcode() != ext::YIELD_FROM
                    || send.a() != dst || send.b() != dst + 1
                    || back.op() != Some(Op::JumpBack) || back.target(next) != Some(pc)
                    || send.aux as usize != next + usize::from(back.len) {
                    return Err("unexpected await or yield-from continuation".into());
                }
                Ok(send.aux as usize)
            };
            for (pc, i) in p.insns() {
                let (dst, src) = (i.a(), i.b());
                let next = pc + usize::from(i.len);
                let op = match i.opcode() {
                    ext::YIELD if mode == abi::GENERATOR => {
                        // A bare yield discards the scalar send immediately.
                        // A general DISCARD could run finalizers, so only kill
                        // this known result, at its own continuation.
                        if p.insn(next).is_some_and(|op| op.opcode() == ext::DISCARD && op.a() == dst) {
                            plan.ops.insert(next, ResumeOp::Metadata { dst });
                        }
                        ResumeOp::Pause { dst, src, reason: abi::YIELDED, next }
                    }
                    ext::GET_AWAITABLE if mode == abi::COROUTINE =>
                        ResumeOp::Pause { src, dst, reason: abi::WAITING, next: continuation(next, dst)? },
                    #[cfg(feature = "aot-delegation")]
                    _ if i.op() == Some(Op::GetGlobal) && mode == abi::GENERATOR => {
                        let name = p.consts[i.k()].as_str().ok_or("missing generator binding")?;
                        let target = codes.iter().position(|g| g.qualname.as_ref() == name)
                            .ok_or("unresolved Python generator")?;
                        let (call, after) = plan.scalar_call(pc, dst)?;
                        let it = p.insn(after).ok_or("missing yield-from iterator")?;
                        if it.opcode() != ext::GET_YIELD_FROM_ITER || it.b() != dst {
                            return Err("expected immediate yield from of a fresh generator".into());
                        }
                        let exit = continuation(after + usize::from(it.len), it.a())?;
                        plan.delegate(call, target, dst + 1, it.a(), exit);
                        continue;
                    }
                    _ => continue,
                };
                plan.ops.insert(pc, op);
            }
            bodies.push(plan);
        }
        let root = bodies.iter().position(|p| compiler.wants_function(&p.proto.name))
            .ok_or("missing Python resume entry")?;
        #[cfg(feature = "aot-delegation")]
        return compiler.add_resume_graph(&bodies, root);
        #[cfg(not(feature = "aot-delegation"))]
        compiler.add_resumable(bodies.swap_remove(root))
    }

    /// Translate the module and nested code objects, without running imports.
    #[cfg(feature = "llvm")]
    pub fn compile_llvm(&mut self, path: &str, compiler: &mut lumen_vm::bytecode::jit::llvm::Compiler) -> Result<(), String> {
        use crate::shared::CodeSlot;
        #[cfg(feature = "aot-suspension")]
        let resumable = compiler.resume_mode().is_some();
        #[cfg(not(feature = "aot-suspension"))]
        let resumable = false;
        #[cfg(feature = "aot-lowering")]
        let managed = compiler.managed();
        #[cfg(not(feature = "aot-lowering"))]
        let managed = false;
        if compiler.closed_numeric() || resumable || managed {
            use crate::ast::StmtKind;
            #[cfg(feature = "aot-suspension")]
            use crate::ast::ExprKind;
            use lumen_vm::bytecode::{Op, jit::llvm::{NumericBody, NumericTarget}};
            let bytes = self.platform.borrow_mut().read_file(path).map_err(|e| format!("{path}: {e}"))?;
            let src = self.decode_source(&bytes, path).map_err(|e| self.exc_message(&e))?;
            let tree = crate::limits::with_literal_digit_limit(self.int_max_str_digits, || {
                crate::parser::parse(&src, path)
            }).map_err(|e| e.to_string())?;
            #[cfg(feature = "aot-stream")]
            if compiler.stream() {
                // Check the entire module, including syntactically invalid
                // statements that follow an unconditional exit.
                let module = self.compile_parsed_source(&tree, &src, path, false).map_err(|e| self.exc_message(&e))?;
                return output::compile(self, compiler, &tree, &module);
            }
            #[cfg(feature = "aot-suspension")]
            let (tree, cleanups) = {
                let mut tree = tree;
                let mut cleanups = std::collections::BTreeSet::new();
                // Reading an argument has no side effects. An unconditional
                // finally return consumes normal send, throw and GeneratorExit.
                // Never erase handlers in the general bytecode path.
                if resumable {
                    for stmt in &mut tree.body {
                        let StmtKind::FunctionDef(f) = &mut stmt.kind else { continue };
                        let [outer] = f.body.as_slice() else { continue };
                        let StmtKind::Try { body, handlers, orelse, finalbody, is_star: false } = &outer.kind
                            else { continue };
                        if f.is_async || !handlers.is_empty() || !orelse.is_empty() { continue; }
                        let ([pause], [end]) = (body.as_slice(), finalbody.as_slice()) else { continue };
                        let StmtKind::Expr(value) = &pause.kind else { continue };
                        let ExprKind::Yield(Some(arg)) = &value.kind else { continue };
                        let ExprKind::Name { id, .. } = &arg.kind else { continue };
                        if f.args.posonlyargs.iter().chain(&f.args.args).any(|p| &p.arg == id)
                            && matches!(&end.kind, StmtKind::Return(Some(_)))
                        {
                            cleanups.insert(f.name.to_string());
                            f.body = vec![pause.clone(), end.clone()];
                        }
                    }
                }
                (tree, cleanups)
            };
            let mut names = std::collections::BTreeSet::new();
            #[cfg(feature = "aot-builtins")]
            let mut math = std::collections::BTreeMap::<&str, &str>::new();
            #[cfg(feature = "aot-control")]
            let mut class = None;
            for statement in &tree.body {
                #[cfg(feature = "aot-builtins")]
                if !managed && !resumable {
                    if let StmtKind::ImportFrom { module: Some(module), level: 0, names: imports } = &statement.kind {
                        if module.as_ref() != "math" {
                            return Err("only a fixed Python math import is available".into());
                        }
                        // Lumen resolves its built-in math module before file
                        // imports. Only total functions with a float result
                        // are safe without a Python error continuation.
                        for import in imports {
                            let op = match import.name.as_ref() {
                                "fabs" => "abs",
                                "atan" | "atan2" | "copysign" => import.name.as_ref(),
                                _ => return Err(format!("unsupported closed Python math import {}", import.name)),
                            };
                            let local = import.asname.as_ref().unwrap_or(&import.name).as_ref();
                            if local == "float" || math.insert(local, op).is_some() {
                                return Err(format!("ambiguous Python math binding {local}"));
                            }
                        }
                        continue;
                    }
                }
                #[cfg(feature = "aot-control")]
                if managed && !resumable {
                    if let StmtKind::ClassDef(c) = &statement.kind {
                        if class.replace(c.as_ref()).is_some() { return Err("multiple Python classes".into()); }
                        continue;
                    }
                }
                let StmtKind::FunctionDef(f) = &statement.kind else {
                    return Err("closed Python module contains an executable top-level statement".into());
                };
                if !names.insert(f.name.as_ref()) { return Err(format!("duplicate Python function {}", f.name)); }
                plain_declaration(f, resumable)?;
            }
            #[cfg(feature = "aot-control")]
            if class.is_some_and(|c| names.len() != 1 || names.contains(c.name.as_ref())
                || matches!(c.name.as_ref(), "float" | "len" | "__build_class__"))
            {
                return Err("ambiguous Python class binding".into());
            }
            #[cfg(feature = "aot-builtins")]
            if names.iter().any(|name| math.contains_key(name)) {
                return Err("shadowed Python math binding".into());
            }
            if names.contains("float") {
                return Err("shadowed Python float binding".into());
            }
            let module = self.compile_parsed_source(&tree, &src, path, false).map_err(|e| self.format_exception(&e))?;
            let mut graph = Vec::new();
            #[cfg(feature = "aot-suspension")]
            let mut suspension = Vec::new();
            for value in &module.consts {
                let Value::Obj(o) = value else { continue };
                let Kind::Code(code) = &o.kind else { continue };
                // Deferred annotation thunks are not declarations in the module.
                if !names.contains(code.qualname.as_ref()) {
                    continue;
                }
                let p = CodeSlot::proto(code).ok_or_else(|| CodeSlot::why(code))?;
                #[cfg(feature = "aot-suspension")]
                if resumable {
                    suspension.push(code);
                    continue;
                }
                #[cfg(feature = "aot-lowering")]
                if managed {
                    use crate::shared::ext;
                    use lumen_vm::bytecode::jit::llvm::ManagedOp as M;
                    use lumen_vm::aot_abi::{CODE_POINTS, FROM_END};
                    if !compiler.wants_function(&p.name) { continue; }
                    #[cfg(feature = "aot-control")]
                    if let Some(c) = class {
                        self.lower_instance(&module, c, code, compiler)?;
                        continue;
                    }
                    #[cfg(feature = "aot-control")]
                    if p.insns().any(|(_, i)| i.op() == Some(Op::PushHandler)) {
                        let f = tree.body.iter().find_map(|s| match &s.kind {
                            StmtKind::FunctionDef(f) if f.name == code.qualname => Some(f),
                            _ => None,
                        }).ok_or("missing Python handler declaration")?;
                        if names.contains("ValueError") { return Err("shadowed Python ValueError".into()); }
                        let proof = control::caught(f)?;
                        compiler.add_caught_return(self, p, Default::default(), proof)?;
                        continue;
                    }
                    let length = p.insns().any(|(_, i)| i.op() == Some(Op::GetGlobal)
                        && p.consts.get(i.k()).and_then(Value::as_str) == Some("len"));
                    if length && names.contains("len") { return Err("shadowed Python len binding".into()); }
                    #[cfg(feature = "aot-control")]
                    if compiler.wants_function(&p.name) && p.insns().any(|(_, i)| i.opcode() == ext::MAKE_FUNCTION) {
                        self.lower_closure(code, compiler)?;
                        continue;
                    }
                    compiler.add_managed(self, p, 0..usize::from(p.nparams), None, |_, i| {
                        let (a, b, c) = (i.a(), i.b(), i.c());
                        if let Some(key) = M::literal(i).and_then(|k| p.consts.get(k)?.as_str()) {
                            let bytes = key.as_bytes().to_vec();
                            return Ok(Some(if length { M::Text { dst: a, mode: CODE_POINTS, bytes } }
                                else { M::Key { dst: a, bytes } }));
                        }
                        Ok(match i.opcode() {
                            _ if length && i.op() == Some(Op::GetGlobal)
                                && p.consts.get(i.k()).and_then(Value::as_str) == Some("len") =>
                                Some(M::LengthFunction { dst: a }),
                            _ if length && i.op() == Some(Op::Call) => M::length_call(i, false),
                            ext::BUILD_LIST => Some(M::Dense { dst: a, first: Some(a), count: b, policy: FROM_END, integer_only: true }),
                            ext::BUILD_MAP => Some(M::Dictionary { dst: a, first: Some(a), capacity: b }),
                            // Numeric operands are immutable. In-place addition
                            // cannot invoke user code once both are exact floats.
                            ext::INPLACE_BASE => Some(M::Arithmetic { dst: a, left: b, right: c, op: Op::Add }),
                            _ => None,
                        })
                    })?;
                    continue;
                }
                let mut body = NumericBody::new(p, 0..usize::from(p.nparams));
                for (pc, i) in p.insns().filter(|(_, i)| i.op() == Some(Op::GetGlobal)) {
                    let name = p.consts[i.k()].as_str().ok_or("missing global name")?;
                    #[cfg(feature = "aot-builtins")]
                    if let Some(&op) = math.get(name) {
                        body.bind(pc, i.a(), compiler.math_target(op)?);
                        continue;
                    }
                    let target = if name == "abs" && !names.contains("abs") {
                        NumericTarget::Absolute
                    } else {
                        NumericTarget::Function(name.into())
                    };
                    body.bind(pc, i.a(), target);
                }
                graph.push(body);
            }
            #[cfg(feature = "aot-suspension")]
            if resumable && suspension.len() == names.len() {
                return self.lower_resume(&suspension, &cleanups, compiler);
            }
            if managed && !resumable { return Ok(()); }
            if graph.len() != names.len() {
                return Err("closed Python binding has no unique bytecode body".into());
            }
            compiler.add_numeric(self, &graph)?;
            return Ok(());
        }
        let (_, module) = self.compile_file_code(path)?;
        let mut pending = vec![module];
        while let Some(code) = pending.pop() {
            if let Some(p) = CodeSlot::proto(&code) {
                compiler.add_with_fields(self, p, 0..usize::from(p.nparams), 0, |i, fields| {
                    fields.keyed(i, |k| p.consts.get(k)?.as_str())
                })?;
            } else {
                compiler.skipped.push((code.qualname.to_string(), CodeSlot::why(&code)));
            }
            for value in code.consts.iter().rev() {
                if let Value::Obj(o) = value {
                    if let Kind::Code(child) = &o.kind {
                        pending.push(child.clone());
                    }
                }
            }
        }
        Ok(())
    }

    fn run_main_code(&mut self, filename: &str, code: impl FnOnce(&mut Self) -> R<Rc<crate::bytecode::Code>>) -> i32 {
        if self.argv.is_empty() {
            self.set_argv(&[filename.to_string()]);
        }
        let main = self.new_module("__main__");
        let globals = self.module_dict(&main);
        dict_set_str(&globals, "__file__", Value::str(filename));
        dict_set_str(&globals, "__builtins__", Value::Obj(self.builtins.clone()));
        self.register_module("__main__", &main);
        self.main_globals = Some(globals.clone());
        self.interrupted = false;
        let stop = StopFlags::from_handle(&self.interrupt);
        let outcome = lumen_common::bigint::interruptible(&stop, || {
            match code(self) {
                Ok(code) => self.run_code(code, globals.clone(), globals),
                Err(e) => Err(e),
            }
        });
        let result = match outcome {
            Some(r) => r,
            None => Err(self.interrupt_exc()),
        };
        let result = match result {
            Ok(_) if self.interrupt.is_interrupted() => Err(self.interrupt_exc()),
            r => r.map_err(|e| self.supersede_by_interrupt(e)),
        };
        let code = match result {
            Ok(_) => 0,
            Err(e) => {
                if self.is_exc_instance(&e, "KeyboardInterrupt") {
                    self.interrupted = true;
                    self.interrupt.clear();
                }
                self.flush_out();
                self.report_uncaught(&e)
            }
        };
        self.run_exit_hooks();
        code
    }

    pub(crate) fn run_exit_hooks(&mut self) {
        self.wait_for_thread_shutdown();
        self.run_atexit();
        crate::builtins::iom::flush_std_streams(self);
        self.flush_out();
    }

    fn sys_path(&mut self) -> Vec<String> {
        if let Some(sys) = self.sys_module.clone() {
            let d = self.module_dict(&sys);
            if let Some(p) = dict_get_str(&d, "path") {
                if let Some(l) = list_of(&p) {
                    return l
                        .borrow()
                        .iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect();
                }
            }
        }
        vec![self.script_dir.clone()]
    }

    fn module_not_found(&mut self, name: &str, msg: String) -> Obj {
        let e = self.new_exc_str("ModuleNotFoundError", &msg);
        self.set_exc_attr(&e, "name", Value::str(name));
        e
    }

    pub fn import_module(&mut self, full: &str) -> R<Obj> {
        match dict_get_str(&self.modules, full) {
            Some(Value::Obj(m)) => return Ok(m),
            Some(Value::None) => {
                return Err(self.module_not_found(
                    full,
                    format!("import of {full} halted; None in sys.modules"),
                ))
            }
            _ => {}
        }
        if let Some(m) = crate::builtins::modules::builtin_module(self, full) {
            self.register_module(full, &m);
            self.set_builtin_spec(&m, full)?;
            return Ok(m);
        }
        let (parent_name, leaf) = match full.rfind('.') {
            Some(i) => (Some(&full[..i]), &full[i + 1..]),
            None => (None, full),
        };
        let (dirs, parent_mod) = match parent_name {
            Some(p) => {
                let pm = self.import_module(p)?;
                // Importing the parent may itself register the child (`collections.abc` is
                // `_collections_abc` since 3.14).
                if let Some(Value::Obj(m)) = dict_get_str(&self.modules, full) {
                    return Ok(m);
                }
                let pd = self.module_dict(&pm);
                let path = match dict_get_str(&pd, "__path__") {
                    Some(v) => v,
                    None => {
                        return Err(self.module_not_found(
                            full,
                            format!("No module named '{}'; '{}' is not a package", full, p),
                        ))
                    }
                };
                let dirs: Vec<String> = match list_of(&path) {
                    Some(l) => l
                        .borrow()
                        .iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect(),
                    None => Vec::new(),
                };
                (dirs, Some(pm))
            }
            None => (self.sys_path(), None),
        };
        let found = self.platform.borrow_mut().find_module(&dirs, leaf);
        let Some(FoundModule {
            filename: file_s,
            source,
            is_package: is_pkg,
        }) = found
        else {
            return Err(self.module_not_found(full, format!("No module named '{}'", full)));
        };
        let src = self.decode_source(&source, &file_s)?;
        let m = self.new_module(full);
        let g = self.module_dict(&m);
        dict_set_str(&g, "__file__", Value::str(&file_s));
        dict_set_str(&g, "__builtins__", Value::Obj(self.builtins.clone()));
        if is_pkg {
            dict_set_str(&g, "__package__", Value::str(full));
            dict_set_str(
                &g,
                "__path__",
                Value::list(vec![Value::str(&parent_dir(&file_s))]),
            );
        } else {
            dict_set_str(&g, "__package__", Value::str(parent_name.unwrap_or("")));
        }
        self.register_module(full, &m);
        self.set_module_spec(&m, full, &file_s)?;
        let code = match self.compile_source(&src, &file_s) {
            Ok(c) => c,
            Err(e) => {
                dict_del_str(&self.modules.clone(), full);
                return Err(e);
            }
        };
        if let Err(e) = self.run_code(code, g.clone(), g) {
            dict_del_str(&self.modules.clone(), full);
            return Err(e);
        }
        if full == "importlib" {
            self.install_importlib()?;
        }
        if let Some(pm) = parent_mod {
            let pd = self.module_dict(&pm);
            dict_set_str(&pd, leaf, Value::Obj(m.clone()));
        }
        Ok(m)
    }

    /// CPython installs importlib's finders at startup (`_bootstrap._install` and
    /// `_bootstrap_external._install`); here it happens when `importlib` is first imported, and
    /// the modules imported so far get their `__spec__` and `__loader__` then.
    fn install_importlib(&mut self) -> R<()> {
        let bootstrap = Value::Obj(self.import_module("importlib._bootstrap")?);
        let external = Value::Obj(self.import_module("importlib._bootstrap_external")?);
        let Some(sys) = self.sys_module.clone() else {
            return Ok(());
        };
        let meta_path = self.get_attr_str(&Value::Obj(sys), "meta_path")?;
        for name in ["BuiltinImporter", "FrozenImporter"] {
            let finder = self.get_attr_str(&bootstrap, name)?;
            self.call_method(&meta_path, "append", vec![finder])?;
        }
        let install = self.get_attr_str(&external, "_install")?;
        self.call(&install, vec![bootstrap.clone()], Vec::new())?;
        let hooks = ImportlibHooks {
            spec_from_file: Some(self.get_attr_str(&external, "spec_from_file_location")?),
            spec_from_loader: Some(self.get_attr_str(&bootstrap, "spec_from_loader")?),
            builtin_importer: Some(self.get_attr_str(&bootstrap, "BuiltinImporter")?),
            init_module_attrs: Some(self.get_attr_str(&bootstrap, "_init_module_attrs")?),
        };
        *self.native_state::<ImportlibHooks>() = hooks;
        let loaded: Vec<(Value, Value)> = match &self.modules.kind {
            Kind::Dict(d) => d
                .borrow()
                .iter()
                .map(|e| (e.key.clone(), e.val.clone()))
                .collect(),
            _ => Vec::new(),
        };
        for (name, m) in loaded {
            let (Some(name), Value::Obj(m)) = (name.as_str(), m) else {
                continue;
            };
            if name == "__main__" || !matches!(m.kind, Kind::Module) {
                continue;
            }
            let d = self.module_dict(&m);
            let has_spec = dict_get_str(&d, "__spec__").is_some_and(|s| !s.is_none());
            let file = dict_get_str(&d, "__file__").and_then(|f| f.as_str().map(str::to_string));
            if let (false, Some(file)) = (has_spec, file) {
                self.set_module_spec(&m, name, &file)?;
            }
        }
        Ok(())
    }

    /// `__spec__` and `__loader__` of a source module, once importlib is installed.
    fn set_module_spec(&mut self, m: &Obj, name: &str, file: &str) -> R<()> {
        let Some(spec_fn) = self.native_state::<ImportlibHooks>().spec_from_file.clone() else {
            return Ok(());
        };
        let spec = self.call(
            &spec_fn,
            vec![Value::str(name), Value::str(file)],
            Vec::new(),
        )?;
        self.init_module_attrs(m, spec)
    }

    /// `BuiltinImporter.find_spec`'s spec for a native module, once importlib is installed.
    fn set_builtin_spec(&mut self, m: &Obj, name: &str) -> R<()> {
        let hooks = self.native_state::<ImportlibHooks>();
        let (Some(spec_fn), Some(importer)) = (
            hooks.spec_from_loader.clone(),
            hooks.builtin_importer.clone(),
        ) else {
            return Ok(());
        };
        let d = self.module_dict(m);
        if dict_get_str(&d, "__spec__").is_some_and(|s| !s.is_none()) {
            return Ok(());
        }
        let origin = self.str_obj("origin");
        let spec = self.call(
            &spec_fn,
            vec![Value::str(name), importer],
            vec![(origin, Value::str("built-in"))],
        )?;
        self.init_module_attrs(m, spec)
    }

    fn init_module_attrs(&mut self, m: &Obj, spec: Value) -> R<()> {
        let Some(init) = self
            .native_state::<ImportlibHooks>()
            .init_module_attrs
            .clone()
        else {
            return Ok(());
        };
        if spec.is_none() {
            return Ok(());
        }
        self.call(&init, vec![spec, Value::Obj(m.clone())], Vec::new())?;
        Ok(())
    }

    fn resolve_relative(&mut self, name: &str, level: usize) -> R<String> {
        let globals = self.cur_globals();
        let g = match globals {
            Some(g) => g,
            None => {
                return Err(self.new_exc_str(
                    "ImportError",
                    "attempted relative import with no known parent package",
                ))
            }
        };
        let pkg = match dict_get_str(&g, "__package__") {
            Some(Value::Obj(o)) if matches!(o.kind, Kind::Str(_)) => {
                o.as_str_kind().unwrap_or("").to_string()
            }
            _ => {
                let n = dict_get_str(&g, "__name__")
                    .and_then(|v| v.as_str().map(|s| s.to_string()))
                    .unwrap_or_default();
                if dict_get_str(&g, "__path__").is_some() {
                    n
                } else {
                    n.rsplit_once('.')
                        .map(|(a, _)| a.to_string())
                        .unwrap_or_default()
                }
            }
        };
        if pkg.is_empty() {
            return Err(self.new_exc_str(
                "ImportError",
                "attempted relative import with no known parent package",
            ));
        }
        let mut base: &str = &pkg;
        for _ in 1..level {
            match base.rfind('.') {
                Some(i) => base = &base[..i],
                None => {
                    return Err(self.new_exc_str(
                        "ImportError",
                        "attempted relative import beyond top-level package",
                    ))
                }
            }
        }
        Ok(if name.is_empty() {
            base.to_string()
        } else {
            format!("{}.{}", base, name)
        })
    }

    pub fn import_name(&mut self, name: &str, level: usize, fromlist: &Value) -> R<Value> {
        let full = if level > 0 {
            self.resolve_relative(name, level)?
        } else {
            name.to_string()
        };
        let mut prefix = String::new();
        let mut top: Option<Obj> = None;
        for (i, part) in full.split('.').enumerate() {
            if i > 0 {
                prefix.push('.');
            }
            prefix.push_str(part);
            let m = self.import_module(&prefix)?;
            if i == 0 {
                top = Some(m);
            }
        }
        let leaf = self.import_module(&full)?;
        let has_from = !fromlist.is_none();
        if has_from {
            let ld = self.module_dict(&leaf);
            if dict_get_str(&ld, "__path__").is_some() {
                let names = self.iterate_to_vec(fromlist)?;
                for n in names {
                    if let Some(s) = n.as_str() {
                        if s == "*" || dict_get_str(&ld, s).is_some() {
                            continue;
                        }
                        let sub = format!("{}.{}", full, s);
                        if let Err(e) = self.import_module(&sub) {
                            if !(self.exc_is(&e, "ModuleNotFoundError")
                                && self.exc_name_is(&e, &sub))
                            {
                                return Err(e);
                            }
                        }
                    }
                }
            }
            return Ok(Value::Obj(leaf));
        }
        if level > 0 {
            return Ok(Value::Obj(leaf));
        }
        Ok(Value::Obj(top.unwrap_or(leaf)))
    }

    fn exc_name_is(&mut self, e: &Obj, name: &str) -> bool {
        match e
            .dict
            .borrow()
            .as_ref()
            .and_then(|d| dict_get_str(d, "name"))
        {
            Some(v) => v.as_str() == Some(name),
            None => false,
        }
    }

    pub fn import_from(&mut self, m: &Value, name: &Obj) -> R<Value> {
        match self.get_attr(m, name) {
            Ok(v) => Ok(v),
            Err(e) => {
                if !self.exc_is(&e, "AttributeError") {
                    return Err(e);
                }
                let nm = name.as_str_kind().unwrap_or("").to_string();
                let (modname, file) = match m {
                    Value::Obj(o) if matches!(o.kind, Kind::Module) => {
                        let d = self.module_dict(o);
                        (
                            dict_get_str(&d, "__name__")
                                .and_then(|v| v.as_str().map(|s| s.to_string())),
                            dict_get_str(&d, "__file__")
                                .and_then(|v| v.as_str().map(|s| s.to_string())),
                        )
                    }
                    _ => (None, None),
                };
                if let Some(mn) = &modname {
                    if let Some(v) = dict_get_str(&self.modules, &format!("{}.{}", mn, nm)) {
                        return Ok(v);
                    }
                }
                let mn = modname.unwrap_or_else(|| "<unknown module name>".into());
                let msg = match file {
                    Some(f) => format!("cannot import name '{}' from '{}' ({})", nm, mn, f),
                    None => format!(
                        "cannot import name '{}' from '{}' (unknown location)",
                        nm, mn
                    ),
                };
                let err = self.new_exc_str("ImportError", &msg);
                self.set_exc_attr(&err, "name", Value::str(&mn));
                Err(err)
            }
        }
    }

    pub fn import_star(&mut self, m: &Value, ns: &Obj) -> R<()> {
        let d = match m {
            Value::Obj(o) if matches!(o.kind, Kind::Module) => self.module_dict(o),
            _ => return Err(self.type_error("import * requires a module")),
        };
        let names: Vec<Value> = match dict_get_str(&d, "__all__") {
            Some(all) => self.iterate_to_vec(&all)?,
            None => match &d.kind {
                Kind::Dict(p) => p
                    .borrow()
                    .keys()
                    .into_iter()
                    .filter(|k| k.as_str().map(|s| !s.starts_with('_')).unwrap_or(false))
                    .collect(),
                _ => Vec::new(),
            },
        };
        for n in names {
            let no = match &n {
                Value::Obj(o) if matches!(o.kind, Kind::Str(_)) => o.clone(),
                _ => return Err(self.type_error("Item in __all__ must be str")),
            };
            let v = self.get_attr(m, &no)?;
            dict_set_name(ns, &no, v);
        }
        Ok(())
    }
}

/// The `SyntaxError` subclass CPython raises for a tokenizer / parser message.
pub fn syntax_error_kind(msg: &str) -> &'static str {
    if msg.starts_with("inconsistent use of tabs") {
        "TabError"
    } else if msg.contains("indent") {
        "IndentationError"
    } else {
        "SyntaxError"
    }
}
