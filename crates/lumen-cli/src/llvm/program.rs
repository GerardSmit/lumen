//! Compiler inputs for a standalone module. No SDK selection or executable
//! image format is involved. A host links the result with its native imports.
use super::{compile_unit, Options};
use lumen_codegen::llvm::Module;
use serde::Deserialize;
use serde_json::json;
use lumen_bind::{freestanding::{Native, Argument}, Scalar};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Program {
    version: u32,
    start: Option<String>,
    exports: Vec<Export>,
    #[serde(default)]
    imports: Vec<Declaration>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Declaration {
    binding: String,
    symbol: String,
    params: Vec<String>,
    result: String,
    #[serde(default)]
    nounwind: bool,
}

#[cfg(feature = "js")]
#[derive(Clone, Default)]
pub(super) struct Graph {
    pub modules: lumen_js::precompiled::NumericModules,
    pub links: Vec<(PathBuf, String, PathBuf)>,
}

#[cfg(feature = "llvm-script")]
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Script { Default, Strict }

#[cfg(feature = "llvm-stream")]
#[derive(Clone, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Stream {
    out: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    err: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    integer: Option<String>,
}

#[cfg(feature = "llvm-stream")]
impl Stream {
    pub fn select(
        &self, imports: &BTreeMap<String, Native>, compiler: &mut lumen_vm::bytecode::jit::llvm::Compiler,
    ) -> Result<(), String> {
        fn resolve<'a>(
            imports: &'a BTreeMap<String, Native>, name: &'a str, param: Argument,
        ) -> Result<(&'a str, &'a str), String> {
            let item = imports.get(name).ok_or_else(|| format!("unknown stream binding {name}"))?;
            if item.result != Scalar::Void || item.may_unwind || item.args != [param] {
                return Err(format!("invalid stream binding {name}"));
            }
            Ok((name, &item.symbol))
        }
        let bytes = |name| resolve(imports, name, Argument::Bytes);
        compiler.select_stream(
            bytes(&self.out)?,
            self.err.as_deref().map(bytes).transpose()?,
            self.integer.as_deref().map(|name| resolve(imports, name, Argument::I64)).transpose()?,
        )
    }
}

pub(super) struct Context {
    #[cfg(feature = "llvm-stream")]
    pub stream: Option<Stream>,
    #[cfg(feature = "llvm-script")]
    pub script: Option<Script>,
    #[cfg(feature = "llvm-output")]
    pub output: Option<String>,
    #[cfg(feature = "js")]
    pub graphs: BTreeMap<u32, Graph>,
    #[cfg(feature = "cil")]
    pub assemblies: BTreeMap<u32, lumen_cil::runtime::LlvmAssembly>,
    #[cfg(feature = "llvm-managed")]
    pub managed: Option<bool>,
    #[cfg(feature = "llvm-managed")]
    pub guarded: bool,
    #[cfg(feature = "llvm-suspension")]
    pub resume: Option<u32>,
    #[cfg(feature = "llvm-suspension")]
    pub wake_input: Option<usize>,
    pub ordinal: u32,
    pub first: bool,
    pub imports: BTreeMap<String, Native>,
    modules: BTreeMap<PathBuf, u32>,
    visited: BTreeSet<u32>,
}

impl Context {
    fn identify(&mut self, path: &Path) -> Result<u32, String> {
        let canonical = path.canonicalize().map_err(|e| format!("{}: {e}", path.display()))?;
        let next = u32::try_from(self.modules.len()).map_err(|_| "too many modules")?;
        Ok(*self.modules.entry(canonical).or_insert(next))
    }

    #[cfg(feature = "js")]
    pub fn dependency(&mut self, path: &Path) -> Result<(u32, bool), String> {
        let id = self.identify(path)?;
        Ok((id, if id == self.ordinal { self.first } else { self.visited.insert(id) }))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Export {
    source: PathBuf,
    #[cfg(feature = "llvm-stream")]
    stream: Option<Stream>,
    #[cfg(feature = "llvm-script")]
    script: Option<Script>,
    #[cfg(feature = "llvm-output")]
    output: Option<String>,
    entry: String,
    symbol: String,
    #[serde(default)]
    params: Vec<String>,
    #[serde(default)]
    fields: Vec<String>,
    records: Option<usize>,
    #[serde(default)]
    closed: bool,
    #[cfg(feature = "llvm-managed")]
    #[serde(default)]
    managed: bool,
    #[cfg(feature = "llvm-managed")]
    #[serde(default)]
    observe: bool,
    #[cfg(feature = "llvm-managed")]
    #[serde(default)]
    guarded: bool,
    #[cfg(feature = "llvm-suspension")]
    resume: Option<String>,
    depth: Option<u32>,
}

fn identifier(name: &str) -> bool {
    name.starts_with(|ch: char| ch.is_ascii_alphabetic() || ch == '_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

type Output = (Module, String, Option<Vec<u8>>);

pub(super) fn compile(
    file: &Path,
    inputs: &mut Vec<PathBuf>,
    spec: lumen_aot::build::Spec,
    options: Options<'_>,
) -> Result<Output, String> {
    let source = std::fs::read(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let program: Program = serde_json::from_slice(&source)
        .map_err(|e| format!("{}: {e}", file.display()))?;
    let root = file.parent().unwrap_or(Path::new("."));
    if program.version != 1 || program.exports.is_empty() {
        return Err("expected a version 1 module with at least one export".into());
    }
    let mut names = BTreeSet::new();
    let mut ordered = vec![];
    let mut ctx = Context {
        #[cfg(feature = "llvm-stream")]
        stream: None,
        #[cfg(feature = "llvm-script")]
        script: None,
        #[cfg(feature = "llvm-output")]
        output: None,
        ordinal: 0, first: false, imports: BTreeMap::new(),
        modules: BTreeMap::new(), visited: BTreeSet::new(),
        #[cfg(feature = "js")]
        graphs: BTreeMap::new(),
        #[cfg(feature = "cil")]
        assemblies: BTreeMap::new(),
        #[cfg(feature = "llvm-managed")]
        managed: None,
        #[cfg(feature = "llvm-managed")]
        guarded: false,
        #[cfg(feature = "llvm-suspension")]
        resume: None,
        #[cfg(feature = "llvm-suspension")]
        wake_input: None,
    };
    let mut signatures = vec![];
    for item in &program.imports {
        let valid = identifier(&item.binding);
        #[cfg(feature = "llvm-script")]
        let valid = valid || program.exports.iter().all(|e| e.script.is_some())
            && item.binding.split_once('.').is_some_and(|(ns, key)| identifier(ns) && identifier(key));
        if !valid || !names.insert(&item.symbol) || item.symbol.starts_with("lumen_state_") {
            return Err(format!("invalid native import {}", item.binding));
        }
        let bytes = item.params == ["bytes"] && item.result == "u32";
        #[cfg(feature = "llvm-script")]
        let literal = item.nounwind && item.params.len() >= 2
            && item.params.last().is_some_and(|p| p == "bytes?")
            && item.params[..item.params.len() - 1].iter().all(|p| p == "f64")
            && program.exports.iter().all(|e| e.script.is_some());
        let (args, ret) = match item.result.as_str() {
            #[cfg(feature = "llvm-script")]
            "u32" if literal => {
                let mut args = vec![Argument::Scalar(Scalar::F64); item.params.len() - 1];
                args.push(Argument::Bytes);
                (args, Scalar::U32)
            }
            "u32" if bytes && item.nounwind => (vec![Argument::Bytes], Scalar::U32),
            "f64" if item.params.iter().all(|ty| ty == "f64") =>
                (vec![Argument::Scalar(Scalar::F64); item.params.len()], Scalar::F64),
            #[cfg(feature = "llvm-output")]
            "void" if item.nounwind && item.params == ["i32"] =>
                (vec![Argument::Scalar(Scalar::I32)], Scalar::Void),
            #[cfg(feature = "llvm-stream")]
            "void" if item.nounwind && item.params == ["bytes"] => (vec![Argument::Bytes], Scalar::Void),
            #[cfg(any(feature = "llvm-output", feature = "llvm-stream"))]
            "void" if item.nounwind && item.params == ["i64"] => (vec![Argument::I64], Scalar::Void),
            _ => return Err(format!("{}: unsupported native signature or unwind contract", item.binding)),
        };
        let bytes = args.contains(&Argument::Bytes);
        let mut native = Native::new(&item.symbol, args, ret)?;
        native.may_unwind = !item.nounwind;
        signatures.push(json!({"binding": item.binding, "symbol": item.symbol,
            "declaration": native.declaration(), "unwind": native.may_unwind,
            "callback": false, "may_poll": false, "ownership": if bytes { "borrowed" } else { "value" }}));
        if ctx.imports.insert(item.binding.clone(), native).is_some() {
            return Err(format!("duplicate native binding {}", item.binding));
        }
    }
    let mut entries = vec![];
    let mut result: Option<Module> = None;
    for export in &program.exports {
        let name = &export.symbol;
        if !identifier(name) || name.starts_with("lumen_state_") || name.starts_with("lumen_init_") || !names.insert(name) {
            return Err(format!("invalid or duplicate public symbol {name:?}"));
        }
        #[cfg(feature = "llvm-stream")]
        {
            if export.stream.is_some() && (!export.closed || !export.params.is_empty()
                || export.depth.is_some() || !identifier(&export.entry)
                || !matches!(export.source.extension().and_then(|s| s.to_str()), Some("py" | "pas")))
            {
                return Err(format!("expected a closed stream script without parameters for {name}"));
            }
            ctx.stream.clone_from(&export.stream);
        }
        #[cfg(feature = "llvm-output")]
        {
            if let Some(binding) = &export.output {
                if !export.closed || !export.params.is_empty() || export.depth.is_some()
                    || !matches!(export.source.extension().and_then(|s| s.to_str()), Some("gd" | "dll"))
                    || !ctx.imports.get(binding).is_some_and(|import| import.result == Scalar::Void)
                {
                    return Err(format!("expected a closed output procedure and one integer binding for {name}"));
                }
            }
            ctx.output.clone_from(&export.output);
        }
        #[cfg(feature = "llvm-script")]
        {
            if export.script.is_some() && (!export.closed || !export.params.is_empty()
                || export.depth.is_some() || !identifier(&export.entry)
                || !matches!(export.source.extension().and_then(|s| s.to_str()), Some("js" | "ts")))
            {
                return Err(format!("expected a closed js or ts script without parameters for {name}"));
            }
            ctx.script = export.script;
        }
        #[cfg(feature = "llvm-managed")]
        {
            if export.managed && (export.closed || !export.fields.is_empty()) || export.observe && !export.managed {
                return Err(format!("invalid managed options for {name}"));
            }
            #[cfg(feature = "llvm-output")]
            if export.guarded && export.output.is_some() {
                return Err("a guarded export cannot be an output procedure".into());
            }
            #[cfg(feature = "llvm-stream")]
            if export.guarded && export.stream.is_some() {
                return Err("a guarded export cannot be a stream script".into());
            }
            if export.guarded && (!export.closed || export.managed || export.depth.is_some()) {
                return Err(format!("invalid guarded options for {name}"));
            }
            ctx.managed = export.managed.then_some(export.observe);
            ctx.guarded = export.guarded;
            #[cfg(feature = "llvm-suspension")]
            {
                use lumen_vm::aot_abi as abi;
                ctx.resume = match export.resume.as_deref() {
                    None => None,
                    Some(_) if !export.managed || export.observe =>
                        return Err("resumable exports need the managed ABI without observers".into()),
                    Some("generator") => Some(abi::GENERATOR),
                    Some("coroutine") => Some(abi::COROUTINE),
                    Some("promise") => Some(abi::PROMISE),
                    Some("task") => Some(abi::TASK),
                    Some(_) => return Err(format!("invalid suspension mode for {name}")),
                };
            }
        }
        let count = export.records.unwrap_or(1);
        #[cfg(feature = "llvm-suspension")]
        let types = {
            let mut types = export.params.clone();
            ctx.wake_input = types.iter().position(|t| t == "awaitable");
            if let Some(i) = ctx.wake_input {
                if ctx.resume.is_none() { return Err("awaitable requires a resumable export".into()); }
                // Opaque host completion token in a double lane. The LLVM
                // adapter proves it reaches only the await site.
                types[i] = "f64".into();
            }
            types
        };
        #[cfg(not(feature = "llvm-suspension"))]
        let types = &export.params;
        if (export.depth.is_some() && !export.closed)
            || (export.records.is_some() && export.fields.is_empty())
            || (!export.fields.is_empty() && (export.closed || count == 0))
            || export.fields.iter().any(|k| !identifier(k))
            || types.iter().any(|s| !matches!(s.as_str(), "f64" | "f32" | "i32" | "i64"))
        {
            return Err(format!("invalid standalone options for {name}"));
        }
        let params = types.join(",");
        let fields = export.fields.join(",");
        let unit_options = Options {
            program: false,
            dynamic: None,
            function: Some(&export.entry),
            params: (!params.is_empty()).then_some(&params),
            record: (!fields.is_empty()).then_some((&fields, count)),
            closed: export.closed,
            depth: export.depth,
            ..options
        };
        let path = root.join(&export.source);
        ctx.ordinal = ctx.identify(&path)?;
        ctx.first = export.closed && ctx.visited.insert(ctx.ordinal);
        let mut unit = compile_unit(path.clone(), unit_options, false, spec.clone(), inputs, Some(&mut ctx))
            .map_err(|e| format!("{} (export {name}): {e}", path.display()))?;
        ordered.extend(unit.initializers.into_iter().map(|init| (init, false)));
        let (old, args, ret) = unit.abi.ok_or_else(|| format!("{name}: no C ABI"))?;
        unit.module.name_export(&old, name)?;
        let requirements = unit.module.imports();
        #[cfg(feature = "llvm-output")]
        if let Some(binding) = &ctx.output {
            if !args.is_empty() || ret != "void" || !requirements.contains(&ctx.imports[binding].symbol) {
                return Err(format!("{name}: expected an output procedure with a live integer call"));
            }
        }
        #[cfg(feature = "llvm-managed")]
        if ctx.managed.is_some() && args.first().is_none_or(|a| a != "LumenContext*") {
            return Err(format!("frontend has no managed export for {name}"));
        }
        #[cfg(feature = "llvm-managed")]
        if ctx.guarded && (ret != "I32" || args.last().is_none_or(|a| a != "F64*")) {
            return Err(format!("frontend has no guarded export for {name}"));
        }
        #[cfg(feature = "llvm-suspension")]
        if ctx.resume.is_some() && (ret != "I32" || args.last().is_none_or(|a| a != "LumenHandle**")
            || !requirements.iter().any(|n| n == "lumen_v1_frame_new")) {
            return Err(format!("frontend has no resumable export for {name}"));
        }
        entries.push(json!({
            "symbol": name, "source": export.source, "entry": export.entry,
            "params": args, "result": ret, "requires": requirements,
            "depth": export.depth, "max_generated_frames": unit.max_frames,
        }));
        #[cfg(feature = "llvm-stream")]
        if let Some(stream) = &ctx.stream {
            if !args.is_empty() || ret != "I32" || requirements.is_empty() {
                return Err(format!("{name}: expected a stream script with a live call and status"));
            }
            entries.last_mut().unwrap()["stream"] = json!(stream);
        }
        #[cfg(feature = "llvm-output")]
        if let Some(binding) = &ctx.output {
            entries.last_mut().unwrap()["output"] = json!(binding);
        }
        #[cfg(feature = "llvm-script")]
        if let Some(script) = export.script {
            entries.last_mut().unwrap()["script"] = json!(match script {
                Script::Default => "default",
                Script::Strict => "strict",
            });
        }
        #[cfg(feature = "llvm-suspension")]
        if let Some(mode) = &export.resume {
            let entry = entries.last_mut().unwrap();
            entry["resume"] = json!(mode);
            entry["awaitable"] = json!(ctx.wake_input);
        }
        if let Some(module) = &mut result {
            module.link_export(unit.module)?;
        } else {
            result = Some(unit.module);
        }
    }
    let mut module = result.ok_or("no standalone exports")?;
    module.seal_state();
    let start = program.start.as_deref().or_else(|| (!ordered.is_empty()).then_some("lumen_start"));
    if let Some(start) = start {
        if !identifier(start) || names.contains(&start.to_owned()) {
            return Err(format!("invalid or duplicate start symbol {start}"));
        }
        module.define_start(start, &ordered)?;
    }
    let used = module.imports();
    signatures.retain(|d| used.iter().any(|symbol| symbol == d["symbol"].as_str().unwrap_or_default()));
    let report = json!({
        "version": 1, "start": start, "exports": entries, "target": module.target(),
        "imports": used, "native": signatures,
        "initialization_order": ordered.iter().map(|(name, _)| name).collect::<Vec<_>>(),
        "stack_bound_excludes": ["native imports", "compiler builtins", "interrupts", "SDK callbacks"], "llvm": module.llvm_version(),
        "calling_convention": "C", "line_tables": options.console,
    });
    #[cfg(feature = "llvm-managed")]
    let report = if program.exports.iter().any(|e| e.managed) {
        let mut report = report;
        report["managed"] = managed_requirements(&used);
        #[cfg(feature = "llvm-suspension")]
        if program.exports.iter().any(|e| e.resume.as_deref() == Some("promise")) {
            // The queue is a host checkpoint dependency, even when the
            // generated step uses only the general frame operations.
            let features = report["managed"]["features"].as_array_mut().unwrap();
            if !features.iter().any(|v| v == "aot-jobs") { features.push(json!("aot-jobs")); }
        }
        report
    } else {
        report
    };
    let mut data = serde_json::to_vec_pretty(&report).map_err(|e| e.to_string())?;
    data.push(b'\n');
    Ok((module, format!("{} exports", entries.len()), Some(data)))
}

/// Derive link requirements from surviving imports. The service table
/// also checks the VM's actual Rust wrappers at compile time.
#[cfg(feature = "llvm-managed")]
fn managed_requirements(imports: &[String]) -> serde_json::Value {
    use lumen_vm::aot_abi::{self as abi, Helper};
    let mut services = vec![];
    let mut features = BTreeSet::new();
    for &helper in Helper::ALL {
        let d = helper.descriptor();
        if imports.iter().any(|name| name == d.name) {
            features.insert(d.feature);
            services.push(json!({
                "id": helper as u32, "symbol": d.name, "declaration": d.declaration(),
                "effects": d.effects.names().collect::<Vec<_>>(),
                "arguments": d.args.iter().map(|t| format!("{t:?}")).collect::<Vec<_>>(),
                "result": format!("{:?}", d.result),
            }));
        }
    }
    json!({
        "abi": abi::VERSION, "features": features, "services": services,
        "statuses": {"OK": abi::OK, "EXCEPTION": abi::EXCEPTION, "RESOURCE": abi::RESOURCE,
                     "UNSUPPORTED": abi::UNSUPPORTED, "INVALID": abi::INVALID, "LIVE": abi::LIVE,
                     "SUSPENDED": abi::SUSPENDED},
        "errors": {"BOUNDS": abi::BOUNDS, "ALLOCATION": abi::ALLOCATION, "TYPE": abi::TYPE,
                   "ENCODING": abi::ENCODING, "MISSING": abi::MISSING,
                   "THROWN_NUMBER": abi::THROWN_NUMBER, "THROWN_OBJECT": abi::THROWN_OBJECT,
                   "SIGNATURE": abi::SIGNATURE, "METHOD": abi::METHOD, "CALL_DEPTH": abi::CALL_DEPTH,
                   "FRAME_LIMIT": abi::FRAME_LIMIT, "JOB_LIMIT": abi::JOB_LIMIT,
                   "UNHANDLED": abi::UNHANDLED, "FRAME_STATE": abi::FRAME_STATE},
        "suspension": {"GENERATOR": abi::GENERATOR, "COROUTINE": abi::COROUTINE,
                       "TASK": abi::TASK, "PROMISE": abi::PROMISE,
                       "NEXT": abi::NEXT, "THROW": abi::THROW, "CLOSE": abi::CLOSE,
                       "YIELDED": abi::YIELDED, "WAITING": abi::WAITING, "READY_JOB": abi::READY_JOB},
        "signatures": {"CALL_0": abi::call_signature(0), "CALL_1": abi::call_signature(1),
                       "CALL_2": abi::call_signature(2)},
        "indexing": {"ZERO_BASED": abi::ZERO_BASED, "ONE_BASED": abi::ONE_BASED, "FROM_END": abi::FROM_END},
        "units": {"BYTES": abi::BYTES, "UTF16": abi::UTF16, "CODE_POINTS": abi::CODE_POINTS},
    })
}
