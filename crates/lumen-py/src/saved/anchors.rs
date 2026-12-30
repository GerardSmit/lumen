//! Objects that every interpreter of a host has before a script runs: builtin types, native modules and what they
//! are made of, and what the host has registered. A state holds their names only.

use std::collections::BTreeSet;

use lumen_common::fasthash::{FastMap, FastSet};

use crate::object::{Kind, NativeData, NativeOwner, Obj, Value, TF_IMMUTABLE};
use crate::vm::{dict_get_str, Interp};

#[derive(Default)]
pub(crate) struct Permanent(pub(crate) lumen_vm::saved::Permanent<Value>);

/// A native module as it was made, before any script could change it.
pub(crate) struct Module {
    name: String,
    module: Option<Obj>,
    dict: Obj,
    values: Vec<(String, Obj)>,
}

/// The standard streams and what they are made of, as they were made.
#[derive(Default)]
struct Streams(Vec<(String, Obj)>);

/// The types of native modules that scripts can change, as they were made.
#[derive(Default)]
struct Attributes(FastMap<usize, Attribute>);

struct Attribute {
    /// Those that a state can name.
    named: Vec<(String, Obj)>,
    all: Entries,
}

pub(crate) type Entries = Vec<(Value, Value, u64)>;

/// Note the standard stream `sys.__{attr}__`, its buffer and its raw file.
pub(crate) fn stream(it: &mut Interp, attr: &str, parts: [&Value; 3]) {
    let mut name = format!("sys.__{attr}__");
    for (part, value) in ["", ".buffer", ".raw"].into_iter().zip(parts) {
        name.push_str(part);
        if let Value::Obj(o) = value {
            it.native_state::<Streams>().0.push((name.clone(), o.clone()));
        }
    }
}

/// The attributes of a type that a state can name.
fn own_attributes(ty: &Obj) -> Vec<(String, Obj)> {
    let dict = ty.dict.borrow().clone();
    let Some(Kind::Dict(d)) = dict.as_ref().map(|d| &d.kind) else { return Vec::new() };
    let d = d.borrow();
    let named = d.iter().filter_map(|e| match (e.key.as_str(), &e.val) {
        (Some(key), Value::Obj(o))
            if matches!(
                o.kind,
                Kind::Native(_) | Kind::Property(_) | Kind::StaticMethod(_) | Kind::ClassMethod(_) | Kind::Opaque(_) | Kind::Instance
            ) && anchorable(o) =>
        {
            Some((key.to_owned(), o.clone()))
        }
        _ => None,
    });
    named.collect()
}

#[derive(Default)]
pub(crate) struct Born(pub(crate) Vec<Module>);

/// The types in Rust that were made after the core ones.
#[derive(Default)]
struct Made(Vec<Obj>);

pub(crate) fn made(it: &mut Interp, ty: &Obj) {
    it.native_state::<Made>().0.push(ty.clone());
}

/// The name of `o` if it is a function that compiled code calls the interpreter with.
pub(crate) fn service_name(o: &Obj) -> Option<String> {
    let Kind::Native(n) = &o.kind else { return None };
    let Value::Obj(known) = crate::ir::natives::named(n.name)? else { return None };
    matches!(&known.kind, Kind::Native(m) if same_native(n, m)).then(|| format!("service {}", n.name))
}

pub(crate) fn service(name: &str) -> Option<Obj> {
    match crate::ir::natives::named(name.strip_prefix("service ")?) {
        Some(Value::Obj(o)) => Some(o),
        _ => None,
    }
}

/// Note what the native module `name` holds now. The first time counts.
pub(crate) fn born(it: &mut Interp, name: &str, module: Option<&Obj>, dict: &Obj) {
    if it.native_state::<Born>().0.iter().any(|m| m.name == name) {
        return;
    }
    let mut values = Vec::new();
    if let Kind::Dict(d) = &dict.kind {
        for e in d.borrow().iter() {
            let (Some(key), Value::Obj(o)) = (e.key.as_str(), &e.val) else { continue };
            if anchorable(o) {
                values.push((key.to_owned(), o.clone()));
            }
        }
    }
    for (_, o) in &values {
        let Kind::Type(td) = &o.kind else { continue };
        if td.flags.get() & (TF_IMMUTABLE | crate::object::TF_HEAP) == 0 {
            let attributes = Attribute { named: own_attributes(o), all: o.dict.borrow().as_ref().map_or_else(Vec::new, super::entries) };
            it.native_state::<Attributes>().0.insert(address(o), attributes);
        }
    }
    it.native_state::<Born>().0.push(Module { name: name.to_owned(), module: module.cloned(), dict: dict.clone(), values });
}

fn anchorable(o: &Obj) -> bool {
    match &o.kind {
        Kind::Str(_) | Kind::Int(_) | Kind::Float(_) | Kind::Complex(..) | Kind::Bytes(_) | Kind::Code(_) => false,
        Kind::Tuple(_) | Kind::FrozenSet(_) | Kind::Instance => o.cls.is_some(),
        _ => true,
    }
}

/// The native modules that there are, in the order they were made.
pub(crate) fn module_names(it: &mut Interp) -> Vec<String> {
    it.native_state::<Born>().0.iter().filter(|m| m.module.is_some()).map(|m| m.name.clone()).collect()
}

/// What tells two function objects of the same native apart.
fn same_native(a: &NativeData, b: &NativeData) -> bool {
    a.f as usize == b.f as usize
        && a.name == b.name
        && a.method == b.method
        && a.desc.map(|d| d as *const _) == b.desc.map(|d| d as *const _)
        && match (&a.owner, &b.owner) {
            (None, None) => true,
            (Some(NativeOwner::Module(a)), Some(NativeOwner::Module(b))) => a == b,
            (Some(NativeOwner::Class(a)), Some(NativeOwner::Class(b))) => Obj::ptr_eq(a, b),
            _ => false,
        }
}

#[derive(Default)]
pub(crate) struct Anchors {
    by_name: FastMap<String, Obj>,
    by_address: FastMap<usize, String>,
    natives: FastMap<(usize, &'static str), Vec<(String, Obj)>>,
    /// Those whose contents a state holds, to put into the ones that the new interpreter has.
    pub(crate) filled: Vec<(String, Obj)>,
    filled_known: FastSet<usize>,
    /// The attributes of native types that scripts have changed, and as they were made.
    pub(crate) changed: Vec<(Obj, Entries)>,
}

fn address(o: &Obj) -> usize {
    Obj::as_ptr(o) as usize
}

impl Anchors {
    pub(crate) fn get(&self, name: &str) -> Option<&Obj> {
        self.by_name.get(name)
    }

    pub(crate) fn name_of(&self, o: &Obj) -> Option<&str> {
        self.by_address.get(&address(o)).map(String::as_str)
    }

    /// The name of a native function that does the same as `o`.
    pub(crate) fn like(&self, o: &Obj) -> Option<(&str, &Obj)> {
        let Kind::Native(n) = &o.kind else { return None };
        let found = self.natives.get(&(n.f as usize, n.name))?;
        found
            .iter()
            .find(|(_, other)| matches!(&other.kind, Kind::Native(m) if same_native(n, m)))
            .map(|(name, other)| (name.as_str(), other))
    }

    fn add(&mut self, name: String, o: &Obj) {
        self.by_address.entry(address(o)).or_insert_with(|| name.clone());
        if let Kind::Native(n) = &o.kind {
            self.natives.entry((n.f as usize, n.name)).or_default().push((name.clone(), o.clone()));
        }
        self.by_name.entry(name).or_insert_with(|| o.clone());
    }

    fn fill(&mut self, name: &str, o: &Obj) {
        if self.filled_known.insert(address(o)) {
            self.filled.push((name.to_owned(), o.clone()));
        }
    }

    /// The attributes of a type that is not of a script: those it was made with, where scripts can change them.
    fn attributes(&mut self, made: &Attributes, name: &str, ty: &Obj) {
        let Kind::Type(td) = &ty.kind else { return };
        let kept = made.0.get(&address(ty));
        if kept.is_none() && td.flags.get() & TF_IMMUTABLE == 0 && td.flags.get() & crate::object::TF_HEAP != 0 {
            return;
        }
        if let (Some(kept), Some(dict)) = (kept, &*ty.dict.borrow()) {
            let dict_name = format!("{name}.__dict__");
            self.add(dict_name.clone(), dict);
            let now = super::entries(dict);
            let same = |((key, val, _), (key_then, val_then, _)): (&(Value, Value, u64), &(Value, Value, u64))| {
                key.as_str() == key_then.as_str() && val.is(val_then)
            };
            if (now.len() != kept.all.len() || !now.iter().zip(&kept.all).all(same)) && !self.filled_known.contains(&address(dict)) {
                self.fill(&dict_name, dict);
                self.changed.push((dict.clone(), kept.all.clone()));
            }
        }
        let now;
        let attributes = match kept {
            Some(kept) => &kept.named,
            None => {
                now = own_attributes(ty);
                &now
            }
        };
        for (key, o) in attributes {
            let name = format!("{name}.{key}");
            self.add(name.clone(), o);
            self.functions_in(&name, o);
        }
    }

    /// The functions that a property or a static or class method is made of.
    fn functions_in(&mut self, name: &str, o: &Obj) {
        let parts: Vec<(&str, &Value)> = match &o.kind {
            Kind::Property(p) => vec![("fget", &p.fget), ("fset", &p.fset), ("fdel", &p.fdel)],
            Kind::StaticMethod(f) | Kind::ClassMethod(f) => vec![("__func__", f)],
            _ => return,
        };
        for (part, value) in parts {
            if let Value::Obj(f) = value {
                if matches!(f.kind, Kind::Native(_)) {
                    self.add(format!("{name}.{part}"), f);
                }
            }
        }
    }

    /// Everything that this interpreter has by a name.
    pub(crate) fn of(it: &mut Interp) -> Anchors {
        super::opaque::make_types(it);
        make_lazy_types(it);
        let mut all = Anchors::default();
        for (name, value) in it.native_state::<Permanent>().0.to_vec() {
            if let Value::Obj(o) = value {
                all.add(format!("permanent '{name}'"), &o);
            }
        }
        let modules = it.modules.clone();
        all.add("sys.modules".into(), &modules);
        all.fill("sys.modules", &modules);
        all.add("the builtins".into(), &it.builtins.clone());
        all.add("the marker of no self".into(), &it.no_self.clone());
        let builtin_types: Vec<(String, Obj)> = it
            .types
            .all()
            .into_iter()
            .map(|(field, ty)| (format!("type {field}"), ty))
            .chain(it.exc_types.iter().map(|(name, ty)| (format!("exception {name}"), ty.clone())))
            .collect();
        for (name, ty) in &builtin_types {
            all.add(name.clone(), ty);
        }

        let mut containers = Vec::new();
        let born = std::mem::take(&mut it.native_state::<Born>().0);
        let made = std::mem::take(it.native_state::<Attributes>());
        let mut order: Vec<&Module> = born.iter().collect();
        order.sort_by(|a, b| a.name.cmp(&b.name));
        for m in order {
            if let Some(module) = &m.module {
                all.add(format!("module {}", m.name), module);
            }
            let dict_name = format!("{}.__dict__", m.name);
            all.add(dict_name.clone(), &m.dict);
            all.fill(&dict_name, &m.dict);
            for (key, o) in &m.values {
                let name = format!("{}.{key}", m.name);
                all.add(name.clone(), o);
                match &o.kind {
                    Kind::Type(_) => all.attributes(&made, &name, o),
                    Kind::Dict(_) | Kind::List(_) | Kind::Set(_) | Kind::ByteArray(_) => {
                        // The environment is that of the process which loads the state.
                        if key != "environ" {
                            containers.push((name, o.clone()));
                        }
                    }
                    Kind::Opaque(_) => {
                        if super::opaque::is_kept(o) {
                            containers.push((name, o.clone()));
                        }
                    }
                    _ => {}
                }
                if let (Some(cls), Kind::Tuple(_) | Kind::Instance) = (&*o.cls, &o.kind) {
                    all.add(format!("the type of {}.{key}", m.name), cls);
                }
            }
        }
        it.native_state::<Born>().0 = born;

        for (name, o) in late(it) {
            all.add(name.clone(), &o);
            if let Some(cls) = &*o.cls {
                all.add(format!("the type of {name}"), cls);
                all.attributes(&made, &format!("the type of {name}"), cls);
            }
        }
        for (function, value) in crate::codecs::builtin_error_handlers(it) {
            if let Value::Obj(o) = value {
                all.add(format!("error handler {function}"), &o);
            }
        }
        for (name, o, container) in extras(it) {
            all.add(name.clone(), &o);
            if container {
                containers.push((name, o));
            }
        }

        let mut natives: Vec<(String, Obj)> = Vec::new();
        for ty in &it.native_state::<Made>().0 {
            let dict = ty.dict.borrow().clone();
            let module = dict.and_then(|d| dict_get_str(&d, "__module__"));
            let module = module.as_ref().and_then(|m| m.as_str()).unwrap_or("builtins");
            let Kind::Type(td) = &ty.kind else { continue };
            natives.push((format!("class {module}.{}", td.name.borrow()), ty.clone()));
        }
        natives.sort_by(|a, b| a.0.cmp(&b.0));
        let twice: BTreeSet<String> = natives.windows(2).filter(|w| w[0].0 == w[1].0).map(|w| w[0].0.clone()).collect();
        for (name, ty) in natives {
            if !twice.contains(&name) {
                all.add(name.clone(), &ty);
                all.attributes(&made, &name, &ty);
            }
        }
        for (name, ty) in &builtin_types {
            all.attributes(&made, name, ty);
        }
        containers.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, o) in containers {
            all.fill(&name, &o);
        }
        *it.native_state::<Attributes>() = made;
        all
    }
}

/// Make the native types that no module holds and that are otherwise only made on first use: a new interpreter has to
/// know them by name. Those whose instances can be saved are made by [`super::opaque::make_types`].
fn make_lazy_types(it: &mut Interp) {
    use crate::bind::type_object;
    use crate::builtins::{contextvarsm, picklem, posixm, structm, templatelib};

    templatelib::interpolation_type(it);
    type_object::<templatelib::Template>(it);
    type_object::<templatelib::TemplateIter>(it);
    type_object::<contextvarsm::Keys>(it);
    type_object::<contextvarsm::Values>(it);
    type_object::<contextvarsm::Items>(it);
    type_object::<picklem::_pickle::PicklerMemoProxy>(it);
    type_object::<picklem::_pickle::UnpicklerMemoProxy>(it);
    type_object::<structm::_struct::UnpackIterator>(it);
    type_object::<posixm::posix::ScandirIterator>(it);
    crate::bind::make_lazy_types(it);
    crate::builtins::decimalm::make_lazy_types(it);
    crate::builtins::typingm::make_lazy_types(it);
    crate::builtins::sysm::make_lazy_types(it);
    crate::builtins::unraisable::make_lazy_types(it);
    crate::builtins::testcapi::make_lazy_types(it);
}

/// What `sys` got after the module was made.
fn late(it: &mut Interp) -> Vec<(String, Obj)> {
    let mut out = it.native_state::<Streams>().0.clone();
    for (attr, value) in crate::builtins::sysm::originals(it) {
        if let Value::Obj(o) = value {
            out.push((format!("sys.{attr}"), o));
        }
    }
    out
}

/// Objects that native modules keep outside of their dicts.
fn extras(it: &mut Interp) -> Vec<(String, Obj, bool)> {
    let mut out = Vec::new();
    for (name, value) in crate::builtins::decimalm::kept_outside(it) {
        if let Value::Obj(o) = value {
            out.push((name.to_owned(), o, false));
        }
    }
    if let Some(dialects) = crate::builtins::csvm::dialects(it) {
        out.push(("_csv dialects".to_owned(), dialects, true));
    }
    if let Some(t) = it.simple_namespace.clone() {
        out.push(("types.SimpleNamespace".to_owned(), t, false));
    }
    out
}

/// Make what the name `name` needs, where it is made on first use.
pub(crate) fn make(it: &mut Interp, name: &str) {
    if name.starts_with("types.SimpleNamespace") {
        it.ensure_simple_namespace();
    }
    let attr = name.strip_prefix("the type of ").unwrap_or(name).strip_prefix("sys.");
    let attr = attr.and_then(|a| a.split('.').next());
    if let Some(attr) = attr {
        crate::builtins::sysm::original(it, attr);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeSet;
    use std::rc::Rc;

    use super::*;

    struct Capture(Rc<RefCell<String>>);

    impl crate::Output for Capture {
        fn write_stdout(&mut self, bytes: &[u8]) {
            self.0.borrow_mut().push_str(&String::from_utf8_lossy(bytes));
        }

        fn write_stderr(&mut self, bytes: &[u8]) {
            self.write_stdout(bytes);
        }
    }

    /// Modules that cannot be imported, for reasons that have nothing to do with saving.
    const NOT_IMPORTABLE: &[&str] = &[
        // There is no `site` module.
        "_pyrepl.readline",
        "_pyrepl.simple_interact",
        // Sockets cannot send file descriptors.
        "multiprocessing.popen_forkserver",
        // Their DeprecationWarning fails in `_py_warnings`, where the module of a filter is a `str`.
        "sre_compile",
        "sre_constants",
        "sre_parse",
        // `_ssl` has no `HAS_PSK`.
        "ssl",
    ];

    /// Every module of the standard library that can be imported, but for those that run something when they are.
    const MODULES: &str = "__future__ _ast_unparse _collections_abc _colorize _compat_pickle _opcode_metadata _osx_support _py_abc \
        _py_warnings _pydatetime _pydecimal _pylong _pyrepl _pyrepl._module_completer _pyrepl._threading_handler \
        _pyrepl.base_eventqueue _pyrepl.commands _pyrepl.completing_reader _pyrepl.console _pyrepl.fancy_termios \
        _pyrepl.historical_reader _pyrepl.input _pyrepl.keymap _pyrepl.main _pyrepl.pager _pyrepl.reader \
        _pyrepl.readline _pyrepl.simple_interact _pyrepl.terminfo _pyrepl.trace _pyrepl.types _pyrepl.unix_console \
        _pyrepl.unix_eventqueue _pyrepl.utils _pyrepl.windows_eventqueue _sitebuiltins _strptime _threading_local \
        _weakrefset abc annotationlib argparse array ast asyncio asyncio.base_events asyncio.base_futures \
        asyncio.base_subprocess asyncio.base_tasks asyncio.constants asyncio.coroutines asyncio.events \
        asyncio.exceptions asyncio.format_helpers asyncio.futures asyncio.graph asyncio.locks asyncio.log \
        asyncio.mixins asyncio.protocols asyncio.queues asyncio.runners asyncio.selector_events asyncio.sslproto \
        asyncio.staggered asyncio.streams asyncio.subprocess asyncio.taskgroups asyncio.tasks asyncio.threads \
        asyncio.timeouts asyncio.transports asyncio.trsock asyncio.unix_events atexit base64 binascii bisect bz2 \
        calendar cmath code codecs codeop collections collections.abc compression compression._common \
        compression._common._streams compression.bz2 compression.gzip compression.lzma compression.zlib concurrent \
        concurrent.futures concurrent.futures._base concurrent.futures.thread contextlib contextvars copy copyreg \
        csv dataclasses datetime dbm dbm.dumb decimal dis email email._encoded_words email._header_value_parser \
        email._parseaddr email._policybase email.base64mime email.charset email.contentmanager email.encoders \
        email.errors email.feedparser email.generator email.header email.headerregistry email.iterators \
        email.message email.parser email.policy email.quoprimime email.utils encodings encodings.aliases \
        encodings.ascii encodings.base64_codec encodings.cp437 encodings.hex_codec encodings.latin_1 \
        encodings.quopri_codec encodings.raw_unicode_escape encodings.rot_13 encodings.unicode_escape \
        encodings.utf_16 encodings.utf_16_be encodings.utf_16_le encodings.utf_32 encodings.utf_32_be \
        encodings.utf_32_le encodings.utf_8 encodings.utf_8_sig encodings.uu_codec encodings.zlib_codec enum errno \
        fcntl fnmatch fractions functools gc genericpath gettext glob graphlib grp gzip hashlib heapq hmac html \
        html.entities http http.client http.server importlib importlib._abc importlib._bootstrap \
        importlib._bootstrap_external importlib.abc importlib.machinery importlib.readers importlib.resources \
        importlib.resources._adapters importlib.resources._common importlib.resources._functional \
        importlib.resources._itertools importlib.resources.abc importlib.resources.readers \
        importlib.resources.simple importlib.simple importlib.util inspect io ipaddress itertools json json.decoder \
        json.encoder json.scanner json.tool keyword linecache locale logging lzma marshal math mimetypes mmap \
        multiprocessing multiprocessing.connection multiprocessing.context multiprocessing.dummy \
        multiprocessing.dummy.connection multiprocessing.forkserver multiprocessing.heap multiprocessing.managers \
        multiprocessing.pool multiprocessing.popen_fork multiprocessing.popen_forkserver \
        multiprocessing.popen_spawn_posix multiprocessing.process multiprocessing.queues multiprocessing.reduction \
        multiprocessing.resource_sharer multiprocessing.resource_tracker multiprocessing.shared_memory \
        multiprocessing.spawn multiprocessing.synchronize multiprocessing.util ntpath numbers opcode operator os \
        os.path pathlib pathlib._local pathlib._os pathlib.types pickle pkgutil platform plistlib posix posixpath \
        pty pwd pydoc pyexpat queue quopri random re re._casefix re._compiler re._constants re._parser readline \
        reprlib resource rlcompleter runpy secrets select selectors shutil signal socket socketserver sre_compile \
        sre_constants sre_parse ssl stat statistics string string.templatelib struct subprocess sys sysconfig syslog \
        tarfile tempfile termios textwrap threading time token tokenize traceback tty types typing unicodedata \
        urllib urllib.error urllib.parse urllib.request urllib.response uuid warnings weakref xml xml.dom \
        xml.dom.NodeFilter xml.dom.domreg xml.dom.expatbuilder xml.dom.minicompat xml.dom.minidom xml.dom.pulldom \
        xml.dom.xmlbuilder xml.etree xml.etree.ElementInclude xml.etree.ElementPath xml.etree.ElementTree \
        xml.etree.cElementTree xml.parsers xml.parsers.expat xml.sax xml.sax._exceptions xml.sax.expatreader \
        xml.sax.handler xml.sax.saxutils xml.sax.xmlreader xmlrpc xmlrpc.client xmlrpc.server zipfile zipfile._path \
        zipfile._path.glob zlib zoneinfo zoneinfo._common zoneinfo._tzpath zoneinfo._zoneinfo";

    /// The functions and types of the interpreter that can be reached and have no name.
    fn unnamed(it: &mut Interp) -> BTreeSet<String> {
        let anchors = Anchors::of(it);
        let mut stack: Vec<Obj> = anchors.filled.iter().map(|(_, o)| o.clone()).collect();
        let mut seen: FastSet<usize> = stack.iter().map(address).collect();
        let mut found = BTreeSet::new();
        while let Some(o) = stack.pop() {
            crate::heap::traverse(&o, &mut |child: &Obj| {
                if anchors.name_of(child).is_some() || anchors.like(child).is_some() || service_name(child).is_some() {
                    return;
                }
                if !seen.insert(address(child)) {
                    return;
                }
                match &child.kind {
                    Kind::Native(n) => {
                        let owner = o.dict.borrow().as_ref().and_then(|d| dict_get_str(d, "__name__"));
                        let owner = owner.as_ref().and_then(Value::as_str).unwrap_or("?").to_owned();
                        found.insert(format!("function {} (in {owner})", n.name));
                    }
                    Kind::Type(td) if td.flags.get() & crate::object::TF_HEAP == 0 => {
                        found.insert(format!("type {}", td.name.borrow()));
                    }
                    _ => stack.push(child.clone()),
                }
            });
        }
        found
    }

    /// What is wrong with saving an interpreter that has imported `modules`.
    fn save_after(modules: &[&str]) -> Vec<String> {
        let what = modules.join(" ");
        let mut first = Interp::new();
        let imports: String = modules.iter().map(|module| format!("import {module}\n")).collect();
        let out = Rc::new(RefCell::new(String::new()));
        first.set_output(Box::new(Capture(out.clone())));
        if first.run_source(&imports, "test.py") != 0 {
            first.flush_out();
            let out = out.borrow();
            return vec![format!("{what}: the import failed: {}", out.lines().last().unwrap_or_default())];
        }
        let state = first.save_state(&[]);
        let mut failures: Vec<String> = unnamed(&mut first).into_iter().map(|found| format!("{what}: no name for {found}")).collect();
        match state {
            Err(why) => failures.push(format!("{what}: {why}")),
            Ok(state) => {
                if let Err(why) = Interp::new().restore_state(&state) {
                    failures.push(format!("{what}: {why}"));
                }
            }
        }
        failures
    }

    /// As [`save_after`], and if that fails, one module after the other to tell which it is.
    fn check(group: &[&str]) -> Vec<String> {
        let together = save_after(group);
        if together.is_empty() {
            return together;
        }
        let alone: Vec<String> = group.iter().flat_map(|module| save_after(std::slice::from_ref(module))).collect();
        if alone.is_empty() {
            together
        } else {
            alone
        }
    }

    #[test]
    fn every_module_can_be_saved() {
        let modules: Vec<&str> = MODULES.split_whitespace().filter(|m| !NOT_IMPORTABLE.contains(m)).collect();
        let groups: Vec<&[&str]> = modules.chunks(24).collect();
        let next = std::sync::atomic::AtomicUsize::new(0);
        let failures = std::sync::Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..std::thread::available_parallelism().map_or(1, |n| n.get().min(8)) {
                let work = || {
                    while let Some(group) = groups.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                        let found = check(group);
                        failures.lock().expect("no panic").extend(found);
                    }
                };
                std::thread::Builder::new().stack_size(64 << 20).spawn_scoped(scope, work).expect("a thread");
            }
        });
        let mut failures = failures.into_inner().expect("no panic");
        failures.sort();
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
