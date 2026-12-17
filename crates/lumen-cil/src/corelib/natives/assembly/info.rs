//! The managed AssemblyName constructor and formatter use these values from
//! the PE image and its metadata. The strings and arrays are managed copies.

use super::*;
use crate::objects::{obj_of, text_of};
use crate::types::Prim;
use cildec::tables::{AssemblyRow, ModuleRow};

fn image(rt: &mut CilCtx, handle: Addr) -> R<std::rc::Rc<Assembly>> {
    let id = qcall_id(rt, handle)?;
    Ok(rt.ts.universe.get(id).clone())
}

fn invalid_image(rt: &mut CilCtx) -> Value {
    rt.exc(RtExc::Other { type_name: "System.BadImageFormatException".into(), message: "Invalid assembly metadata.".into() })
}

fn manifest(rt: &mut CilCtx, asm: &Assembly) -> R<AssemblyRow> {
    asm.metadata().tables().row::<AssemblyRow>(1).map_err(|_| invalid_image(rt))
}

fn module_row(rt: &mut CilCtx, asm: &Assembly) -> R<ModuleRow> {
    asm.metadata().tables().row::<ModuleRow>(1).map_err(|_| invalid_image(rt))
}

fn path(asm: &Assembly) -> String {
    let Some(p) = asm.path.as_deref() else { return String::new() };
    std::path::absolute(p).unwrap_or_else(|_| p.to_owned()).to_string_lossy().into_owned()
}

fn out_string(rt: &mut CilCtx, out: Addr, s: &str) -> R<()> {
    let v = rt.new_string(s)?;
    set_out(out, &v);
    Ok(())
}

#[lumen_bind::module(name = "assembly_info")]
pub mod info {
    use super::*;

    #[op(rename(cil = "QCall!AssemblyNative_GetFullName"))]
    pub fn full_name(rt: &mut CilCtx, handle: Addr, out: Addr) -> Result<(), Value> {
        let asm = image(rt, handle)?;
        out_string(rt, out, &asm.display_name())
    }

    #[op(rename(cil = "QCall!AssemblyNative_GetSimpleName"))]
    pub fn simple_name(rt: &mut CilCtx, handle: Addr, out: Addr) -> Result<(), Value> {
        let asm = image(rt, handle)?;
        out_string(rt, out, &asm.name)
    }

    #[op(rename(cil = "QCall!AssemblyNative_GetLocation"))]
    pub fn location(rt: &mut CilCtx, handle: Addr, out: Addr) -> Result<(), Value> {
        let asm = image(rt, handle)?;
        out_string(rt, out, &path(&asm))
    }

    #[op(rename(cil = "QCall!AssemblyNative_GetCodeBase"))]
    pub fn codebase(rt: &mut CilCtx, handle: Addr, out: Addr) -> Result<i32, Value> {
        let asm = image(rt, handle)?;
        if asm.path.is_none() {
            set_out(out, &Value::Null);
            return Ok(0);
        }
        let url = lumen_common::file_url::file_url_of_local_path(&path(&asm));
        out_string(rt, out, &url)?;
        Ok(1)
    }

    #[op(rename(cil = "QCall!AssemblyNative_GetImageRuntimeVersion"))]
    pub fn image_version(rt: &mut CilCtx, handle: Addr, out: Addr) -> Result<(), Value> {
        let asm = image(rt, handle)?;
        out_string(rt, out, &asm.metadata().version_string())
    }

    #[op(rename(cil = "QCall!AssemblyNative_GetLocale"))]
    pub fn locale(rt: &mut CilCtx, handle: Addr, out: Addr) -> Result<(), Value> {
        let asm = image(rt, handle)?;
        let name = asm.str(manifest(rt, &asm)?.culture);
        if name.is_empty() {
            set_out(out, &Value::Null);
            return Ok(());
        }
        out_string(rt, out, name)
    }

    #[op(rename(cil = "QCall!AssemblyNative_GetVersion"))]
    pub fn version(rt: &mut CilCtx, handle: Addr, major: Addr, minor: Addr, build: Addr, revision: Addr) -> Result<(), Value> {
        let asm = image(rt, handle)?;
        let row = manifest(rt, &asm)?;
        for (addr, n) in [(major, row.major_version), (minor, row.minor_version), (build, row.build_number), (revision, row.revision_number)] {
            if addr.0 == 0 {
                return rt.null_ref();
            }
            // SAFETY: the managed caller supplies an out int for each component.
            unsafe { mem::write(addr.0, i32::from(n)) };
        }
        Ok(())
    }

    #[op(rename(cil = "QCall!AssemblyNative_GetPublicKey"))]
    pub fn public_key(rt: &mut CilCtx, handle: Addr, out: Addr) -> Result<(), Value> {
        let asm = image(rt, handle)?;
        let row = manifest(rt, &asm)?;
        let key = asm.metadata().blobs().get(row.public_key).map_err(|_| invalid_image(rt))?;
        let t = rt.ts.prim_type(Prim::U1);
        let t = rt.lift(t)?;
        let array = rt.new_array_of(t, key.len() as i64)?;
        if let Some(o) = obj_of(&array) {
            // SAFETY: destination is a newly allocated byte[key.len()].
            unsafe { mem::copy(o.body() as usize, key.as_ptr() as usize, key.len()) };
        }
        set_out(out, &array);
        Ok(())
    }

    #[op(rename(cil = "QCall!AssemblyNative_GetFlags"))]
    pub fn flags(rt: &mut CilCtx, handle: Addr) -> Result<i32, Value> {
        let asm = image(rt, handle)?;
        Ok(manifest(rt, &asm)?.flags as i32)
    }

    #[op(rename(cil = "QCall!AssemblyNative_GetHashAlgorithm"))]
    pub fn hash_algorithm(rt: &mut CilCtx, handle: Addr) -> Result<i32, Value> {
        let asm = image(rt, handle)?;
        Ok(manifest(rt, &asm)?.hash_alg_id as i32)
    }

    #[op(rename(cil = "System.Reflection.RuntimeAssembly::GetIsCollectible"))]
    pub fn is_collectible(rt: &mut CilCtx, token: Addr) -> Result<bool, Value> {
        let id = native_id(rt, token.0)?;
        Ok(rt.collectible_assembly(id))
    }

    #[op(rename(cil = "System.Reflection.RuntimeAssembly::GetIsDynamic"))]
    pub fn is_dynamic(rt: &mut CilCtx, token: Addr) -> Result<bool, Value> {
        native_id(rt, token.0)?;
        // All supported assemblies originate from loaded PE images.
        Ok(false)
    }

    #[op(rename(cil = "System.Reflection.RuntimeAssembly::GetTokenInternal"))]
    pub fn metadata_token(rt: &mut CilCtx, assembly: Value) -> Result<i32, Value> {
        object_assembly(rt, &assembly)?;
        Ok(0x2000_0001) // The Assembly table has one row.
    }

    #[op(rename(cil = "override System.Reflection.RuntimeAssembly::GetModule/1"))]
    pub fn get_module(rt: &mut CilCtx, assembly: Value, name: Value) -> Result<Value, Value> {
        let id = object_assembly(rt, &assembly)?;
        let Some(name) = text_of(&name) else {
            return Err(rt.exc(RtExc::Other { type_name: "System.ArgumentNullException".into(), message: "A module name is required.".into() }));
        };
        if name.is_empty() {
            return Err(rt.exc(RtExc::Other { type_name: "System.ArgumentException".into(), message: "The module name is empty.".into() }));
        }
        let asm = rt.ts.universe.get(id).clone();
        if asm.str(module_row(rt, &asm)?.name).eq_ignore_ascii_case(&name) {
            module_for(rt, id)
        } else {
            Ok(Value::Null)
        }
    }

    #[op(rename(cil = "QCall!RuntimeModule_GetScopeName"))]
    pub fn scope_name(rt: &mut CilCtx, handle: Addr, out: Addr) -> Result<(), Value> {
        let asm = image(rt, handle)?;
        let name = asm.str(module_row(rt, &asm)?.name);
        out_string(rt, out, name)
    }

    #[op(rename(cil = "QCall!RuntimeModule_GetFullyQualifiedName"))]
    pub fn module_location(rt: &mut CilCtx, handle: Addr, out: Addr) -> Result<(), Value> {
        let asm = image(rt, handle)?;
        if asm.path.is_some() {
            out_string(rt, out, &path(&asm))
        } else {
            out_string(rt, out, "<Unknown>")
        }
    }

    #[op(rename(cil = "override System.Reflection.RuntimeModule::get_ModuleVersionId()"))]
    pub fn module_version(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let id = rt.assemblies.modules.iter().find(|(_, v)| v.identity() == this.identity()).map(|(&id, _)| id);
        let Some(id) = id else { return rt.bad_program("unknown manifest module") };
        let asm = rt.ts.universe.get(id).clone();
        let row = module_row(rt, &asm)?;
        let guid = asm.metadata().guids().get(row.mvid).map_err(|_| invalid_image(rt))?;
        // GUID metadata bytes are already in the managed Guid field order.
        Ok(rt.vt.plain_result(guid.as_bytes()))
    }

    #[op(rename(cil = "QCall!ModuleHandle_GetMDStreamVersion"))]
    pub fn stream_version(rt: &mut CilCtx, handle: Addr) -> Result<i32, Value> {
        let asm = image(rt, handle)?;
        let tables = asm.metadata().tables();
        Ok((i32::from(tables.major_version()) << 16) | i32::from(tables.minor_version()))
    }

    #[op(rename(cil = "QCall!ModuleHandle_GetToken"))]
    pub fn module_token(rt: &mut CilCtx, handle: Addr) -> Result<i32, Value> {
        qcall_id(rt, handle)?;
        Ok(1) // Module table, row 1 in the manifest module.
    }

    #[op(rename(cil = "QCall!ModuleHandle_GetPEKind"))]
    pub fn pe_kind(rt: &mut CilCtx, handle: Addr, kind: Addr, machine: Addr) -> Result<(), Value> {
        if kind.0 == 0 || machine.0 == 0 {
            return rt.null_ref();
        }
        let asm = image(rt, handle)?;
        let pe = asm.image();
        let flags = pe.cli_header().map_err(|_| invalid_image(rt))?.flags;
        // PortableExecutableKinds has its own bit assignments.
        let mut bits = i32::from(flags.il_only());
        if pe.is_pe32_plus() {
            bits |= 4;
        }
        if flags.prefers_32bit() {
            bits |= 16;
        } else if flags.requires_32bit() {
            bits |= 2;
        }
        // SAFETY: the caller passes two distinct out int locations.
        unsafe {
            mem::write(kind.0, bits);
            mem::write(machine.0, i32::from(pe.machine()));
        }
        Ok(())
    }
}

pub(super) fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<info::Module>(table);
}
