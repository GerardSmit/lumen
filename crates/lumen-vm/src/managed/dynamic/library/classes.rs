//! Class construction and the default procedures behind the field roles.
use super::*;

#[cfg_attr(not(feature = "aot-specialize"), inline(never))]
#[cfg_attr(feature = "aot-specialize", inline(always))]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    let subject = arg(args, 0);
    match id {
        I::FieldGet => {
            let name = arg(args, 1);
            match ctx.field_bare(&subject, &name)? {
                Some(v) => Ok(unhole(v)),
                None => ctx.missing_field(&subject, &name),
            }
        }
        I::FieldSet => {
            ctx.field_assign_bare(&subject, arg(args, 1), arg(args, 2))?;
            Ok(Value::NIL)
        }
        I::FieldDelete => ctx.field_erase(&subject, &arg(args, 1), true).map(Value::bool),
        I::FieldRemove => ctx.field_erase(&subject, &arg(args, 1), false).map(Value::bool),
        I::RawRemove => ctx.t_remove_own(&subject, &arg(args, 1)).map(Value::bool),
        I::ClassCreate => {
            let bases = snapshot(ctx, &arg(args, 1))?;
            let class = ctx.t_new_class(subject, &bases)?;
            let meta = arg(args, 2);
            if meta.table_kind() == Some(abi::CLASS) { class.with_table(|t| t.meta = meta); }
            Ok(class)
        }
        I::ClassMeta => {
            if let Some(meta) = opt(args, 1) {
                subject.with_table(|t| t.meta = meta.clone());
                ctx.t_changed();
            }
            Ok(ctx.t_holder(&subject, abi::CLASS))
        }
        I::ClassFlags | I::ObjectFlags => {
            let Some(flags) = subject.read_table(|t| t.flags) else { return ctx.raise(abi::TYPE) };
            if let Some(set) = opt(args, 1) {
                let bits = (ctx.to_int(set)? as u8) & (CLOSED | REFUSES | BOXED | SEALED | OWN_MEMBER);
                subject.with_table(|t| t.flags = (t.flags & !(CLOSED | REFUSES | BOXED | SEALED | OWN_MEMBER)) | bits);
                ctx.t_changed();
            }
            Ok(int_out(ctx, i64::from(flags & (CLOSED | REFUSES | BOXED | SEALED | OWN_MEMBER))))
        }
        I::SetClassName => {
            subject.with_table(|t| t.name = arg(args, 1));
            Ok(subject)
        }
        I::CellSet => {
            ctx.write_cell(&subject, arg(args, 1))?;
            Ok(Value::NIL)
        }
        I::Instantiate => {
            if subject.table_kind() != Some(abi::CLASS) { return ctx.raise(abi::TYPE); }
            ctx.construct_raw(&subject, args.iter().skip(1).cloned().collect(), None)?;
            Ok(ctx.take_pack().pop().unwrap_or_default())
        }
        I::Allocate => {
            if subject.table_kind() != Some(abi::CLASS) { return ctx.raise(abi::TYPE); }
            ctx.instantiate(&subject)
        }
        I::SuperGet => ctx.t_super(&arg(args, 1), &subject, &arg(args, 2)),
        I::Ignore => Ok(Value::NIL),
        I::CellGet => ctx.read_cell(&subject),
        #[cfg(feature = "aot-fiber")]
        I::FiberInfo => ctx.fiber_info(&subject),
        #[cfg(not(feature = "aot-fiber"))]
        I::FiberInfo => Ok(Value::NIL),
        I::FunctionBound => {
            let Some((receiver, target)) = subject.with_function(|f| (f.receiver.clone(), f.target.clone())) else { return ctx.raise(abi::TYPE) };
            if receiver.tag() == abi::HOLE || target.is_nil() { return Ok(Value::NIL); }
            ctx.new_list(abi::TUPLE, vec![receiver, target])
        }
        I::FunctionFields => {
            let existing = subject.with_function(|f| f.fields.clone()).ok_or(abi::TYPE);
            let Ok(fields) = existing else { return ctx.raise(abi::TYPE) };
            if !fields.is_nil() { return Ok(fields); }
            let created = ctx.new_table(Table::new(abi::OBJECT))?;
            let keep = created.clone();
            subject.change_function(|f| f.fields = keep);
            Ok(created)
        }
        I::FunctionParts => {
            let Some((index, upvalues)) = subject.with_function(|f| (f.index, f.upvalues.clone())) else { return ctx.raise(abi::TYPE) };
            let flags = ctx.state().module.functions.get(index as usize).map_or(0, |i| i.flags);
            let named = usize::from(flags & abi::NAMED_DEFAULTS_UPVALUE != 0);
            let positional = usize::from(flags & abi::DEFAULTS_UPVALUE != 0);
            let free = upvalues.len().saturating_sub(named + positional);
            let cells = if free == 0 { Value::NIL } else { ctx.new_list(abi::TUPLE, upvalues.iter().take(free).cloned().collect())? };
            let defaults = if positional == 1 { upvalues.get(free).cloned().unwrap_or(Value::NIL) } else { Value::NIL };
            let named = if named == 1 { upvalues.get(free + positional).cloned().unwrap_or(Value::NIL) } else { Value::NIL };
            ctx.new_list(abi::TUPLE, vec![cells, defaults, named])
        }
        _ => ctx.raise(UNSUPPORTED),
    }
}
