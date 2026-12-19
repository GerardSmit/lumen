//! The bodies of a script's classes through Lumen IR: the compiler declares and resolves the
//! classes and the analyzer checks them as always, and the functions come from the shared
//! frontend and encoder.

use super::*;

impl Compiler<'_> {
    /// Every function of every class of the script.
    pub(super) fn compile_bodies_ir(&mut self, main: usize) {
        let classes: Vec<Gc<Obj>> = self.classes.iter().map(|c| c.obj.clone()).collect();
        let syntax = self.classes[main].ast.clone();
        let path = self.path.clone();
        let script = crate::ir::Script { ast: &syntax, path: &path, classes: &classes };
        let compiled = match crate::ir::compile_bytecode(self.rt, script) {
            Ok(c) => c,
            Err(e) => {
                let (line, msg) = match e.strip_prefix("line ").and_then(|r| r.split_once(": ")) {
                    Some((n, m)) => (n.parse().unwrap_or(1), m.to_string()),
                    None => (1, e),
                };
                self.error(line, msg);
                return;
            }
        };
        for (id, functions) in compiled.classes.into_iter().enumerate() {
            let vars: Vec<ast::VarDecl> = self.classes[id].ast.members.iter().filter_map(|m| match m { Member::Var(v) => Some(v.clone()), _ => None }).collect();
            let obj = classes[id].clone();
            let mut accessors = Vec::new();
            for (property, is_set, func) in functions.accessors {
                if let Some(v) = vars.iter().find(|v| v.name == property) {
                    let mut info = self.accessor_info(id, v, is_set);
                    info.func = func;
                    accessors.push(info);
                }
            }
            let mut o = obj.borrow_mut();
            let ObjKind::Class(k) = &mut o.kind else { continue };
            k.init = functions.init;
            if let Some(f) = functions.static_init {
                k.constants.insert("@static_init".into(), f);
            }
            for (name, func) in functions.methods {
                if let Some(m) = k.methods.get(&name).cloned() {
                    let mut m = (*m).clone();
                    m.func = func;
                    k.methods.insert(name, Rc::new(m));
                }
            }
            for info in accessors {
                k.methods.insert(info.name.clone(), Rc::new(info));
            }
        }
    }
}
