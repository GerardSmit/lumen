//! Runtime dependencies of lowered code. The image contains native values,
//! but calls made inside services (for example, binding a method on read)
//! need not have a corresponding native value in the image.
use super::{abi::{area, Area}, ir, LibraryUses, Rules, Service};
use ir::{infer::Types, Arith, Compare, Const, Intrinsic as I, Op, Operand, Type};
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct Needs {
    pub(super) features: BTreeSet<&'static str>,
    pub(super) intrinsics: BTreeSet<u32>,
    named: bool,
    reads_fields: bool,
}

impl Needs {
    /// Follow edges through the dynamic dispatcher, including native values
    /// returned to callers. Direct Rust helper calls need no dispatch entry.
    pub(super) fn intrinsic(&mut self, id: I) {
        if !self.intrinsics.insert(id as u32) { return; }
        self.features.extend(id.runtime_feature());
        let children: &[I] = match id {
            I::Pairs => &[I::Next],
            I::IndexedPairs => &[I::IndexStep],
            I::Utf8Codes => &[I::Utf8Next],
            I::CoroutineWrap => &[I::CoroutineStep],
            I::ShareElement => &[I::CellGet, I::ShareStore],
            I::UniqueKey => &[I::ToSymbol],
            I::NameFunction | I::ToSymbol => &[I::SymbolDescription],
            I::GetFieldFor => &[I::ToKey],
            I::PatternSplit => &[I::RegexCompile, I::RegexSplit],
            I::PatternReplace | I::PatternReplaceAll | I::PatternMatch | I::PatternMatchAll
            | I::PatternSearch => &[I::RegexCompile],
            I::RegexGlobal | I::RegexIgnoreCase | I::RegexMultiline | I::RegexSticky
            | I::RegexUnicode | I::RegexDotAll | I::RegexHasIndices => &[I::RegexFlags],
            I::TextNormalizeForm => &[I::TextNormalize],
            I::IsEmpty => &[I::MapSize],
            I::Duplicate | I::MapMerged => &[I::ListCopy, I::MapCopy],
            I::MapHas | I::SetInsert | I::MapInsert | I::MapGetOrEmpty => &[I::TextContains],
            I::Sorted | I::ListSort | I::ListSorted | I::ListSortPaired | I::ListBisect
            | I::ListBinarySearch => &[I::SetIsSubset],
            _ => &[],
        };
        for &child in children { self.intrinsic(child); }
    }

    fn objects(&mut self) {
        // Arbitrary values can bind methods, run conversion hooks or be
        // displayed by library code. The representation can include symbols.
        self.features.extend(["aot-lib-objects", "aot-lib-basic", "aot-lib-display"]);
    }

    fn display(&mut self, ty: Type) {
        match ty {
            Type::Text | Type::Bool => {}
            Type::Int | Type::Num | Type::Int32 | Type::Float32 => {
                self.features.insert("aot-lib-numbers");
            }
            Type::Object(_) | Type::Any => self.objects(),
        }
    }

    fn constant(&mut self, value: &Const) {
        match value {
            Const::Nil | Const::Null | Const::Hole | Const::Text(_) | Const::Bool(_)
            | Const::Num(_) | Const::Int(_) | Const::Int32(_) | Const::Float32(_) => {}
            Const::Bytes(_) => {
                self.features.insert("aot-buffer");
                self.objects();
            }
            _ => self.objects(),
        }
    }

    fn service(&mut self, service: Service) {
        if service.feature() == "aot-fiber" { self.features.insert("aot-fiber"); }
        match service {
            // Operands determine the dependencies of these services.
            Service::Copy | Service::Clear | Service::Load | Service::Return | Service::Line
            | Service::Intrinsic | Service::Arith | Service::Compare | Service::Format
            | Service::Concat | Service::Convert | Service::Increment | Service::Neg
            | Service::Invert | Service::Test | Service::IsKind | Service::Len
            | Service::ForPrep | Service::ForLoop | Service::GetStatic | Service::SetStatic
            | Service::ArgCount | Service::Varargs | Service::Unset | Service::Fail => {}
            Service::GetField => {
                self.reads_fields = true;
                self.objects();
            }
            Service::Contains => {
                self.objects();
                self.intrinsic(I::TextContains);
            }
            // All remaining services can observe or construct nonprimitive
            // values, including the exception value seen by a catch handler.
            _ => self.objects(),
        }
    }

    fn operation(&mut self, op: &Op, types: &Types, pc: usize, rules: Rules) {
        // Only guarantees from inference can narrow a dependency. The
        // speculation hints in Types::expected are not valid here.
        let ty = |r| types.get(pc, r);
        let dynamic = |t| matches!(t, Type::Any | Type::Object(_));
        match op {
            Op::Const { value, .. } => self.constant(value),
            Op::NewFilled { fill, .. } => {
                self.constant(fill);
                self.objects();
            }
            Op::Literal { value, .. } => self.constant(value),
            Op::Library { id, args, .. } => match area(*id as u32) {
                Area::Output => {
                    for &r in args { self.display(ty(r)); }
                }
                Area::Math | Area::Bits if args.iter().any(|&r| dynamic(ty(r))) => {
                    self.objects();
                    if matches!(id, I::Min | I::Max) { self.intrinsic(I::SetIsSubset); }
                }
                _ => {}
            },
            Op::Attempt { id, kinds, .. } => {
                self.intrinsic(*id);
                if kinds.has(super::abi::ON_LIST) {
                    self.intrinsic(ir::attempted_as(*id, super::abi::ON_LIST));
                }
                self.objects();
            }
            Op::Format { src, spec, .. } => {
                self.display(ty(*src));
                if let Some(reg) = spec { self.display(ty(*reg)); }
            }
            Op::Convert { src, .. } => self.display(ty(*src)),
            Op::Concat { parts, .. } => {
                for &r in parts { self.display(ty(r)); }
            }
            Op::Binary { op, lhs, rhs, in_place, .. } => {
                let left = ty(*lhs);
                let right = match rhs {
                    Operand::Reg(r) => ty(*r),
                    Operand::Const(c) => {
                        self.constant(c);
                        ir::infer::const_type(c).unwrap_or_default()
                    }
                };
                if dynamic(left) || dynamic(right) { self.objects(); }
                match op {
                    Arith::Add => {
                        if *in_place && dynamic(left) && rules.has(Rules::ADD_LISTS) {
                            self.intrinsic(I::ListExtend);
                        }
                        if rules.has(Rules::ADD_FORMATS) && (left == Type::Text || right == Type::Text) {
                            self.display(left);
                            self.display(right);
                        }
                    }
                    Arith::Mul if rules.has(Rules::MUL_REPEATS)
                        && [left, right].into_iter().any(|t| t == Type::Text || dynamic(t)) => self.intrinsic(I::TextRepeat),
                    Arith::Mod if rules.has(Rules::PERCENT_FORMATS)
                        && (left == Type::Text || dynamic(left)) => self.intrinsic(I::TextFormatPercent),
                    Arith::Or if dynamic(left) && dynamic(right) => {
                        self.intrinsic(I::MapCopy);
                        self.intrinsic(I::MapUpdate);
                        self.intrinsic(I::SetUnion);
                    }
                    Arith::And if dynamic(left) && dynamic(right) => self.intrinsic(I::SetIntersection),
                    Arith::Xor if dynamic(left) && dynamic(right) => self.intrinsic(I::SetSymmetricDifference),
                    Arith::Sub if dynamic(left) && dynamic(right) => self.intrinsic(I::SetDifference),
                    _ => {}
                }
            }
            Op::Compare { op, lhs, rhs, .. } | Op::BranchCompare { op, lhs, rhs, .. } => {
                if dynamic(ty(*lhs)) || dynamic(ty(*rhs)) {
                    self.objects();
                    if matches!(op, Compare::Lt | Compare::Le | Compare::Gt | Compare::Ge) {
                        self.intrinsic(I::SetIsSubset);
                    }
                }
            }
            Op::CallList { names: Some(_), .. } => {
                self.objects();
                self.named = true;
            }
            Op::NewClass { .. } => {
                self.intrinsic(I::Bind);
                self.objects();
            }
            Op::Call { .. } | Op::TailCall { .. } | Op::CallList { .. } | Op::Construct { .. }
            | Op::ConstructList { .. } | Op::Enter { .. } | Op::Throw { .. }
            | Op::GetIndex { .. } | Op::GetField { .. } | Op::Method { .. }
            | Op::New { .. } | Op::NewList { .. } | Op::NewObject { .. }
            | Op::NewInstance { .. } | Op::NewCopy { .. } | Op::NewRepeated { .. }
            | Op::NewSized { .. } | Op::Closure { .. } => self.objects(),
            _ => {}
        }
    }
}

pub(super) fn features(
    program: &ir::Module, types: &[Types], uses: &LibraryUses, natives: &BTreeSet<u32>,
    sets: &[Rules], big: bool, services: impl Iterator<Item = Service>,
) -> Needs {
    let mut needs = Needs::default();
    if uses.reflects || uses.indexed || !uses.globals.is_empty() || !program.exports.is_empty() {
        needs.objects();
    }
    for service in services { needs.service(service); }
    if program.suspends { needs.features.insert("aot-fiber"); }
    for (f, types) in program.functions.iter().zip(types) {
        if f.traits.generator || f.traits.asynchronous || f.traits.promise { needs.features.insert("aot-fiber"); }
        if f.only_named != 0 || f.traits.collects_named || f.frame_handler.is_some() {
            needs.objects();
        }
        for c in f.defaults.iter().flatten() { needs.constant(c); }
        for (pc, i) in f.code.iter().enumerate() {
            needs.operation(&i.op, types, pc, program.rules_at(f, pc));
        }
    }
    // Integer promotion is a policy, not an operation. Copying, loading
    // and displaying existing scalar values cannot overflow an integer.
    let promotes = sets.iter().any(|r| r.has(Rules::PROMOTE_INTEGERS))
        && program.functions.iter().flat_map(|f| &f.code).any(|i| !matches!(i.op,
            Op::Const { .. } | Op::Copy { .. } | Op::Release { .. } | Op::Clear { .. }
            | Op::Return { .. } | Op::Line { .. } | Op::Nop | Op::Jump { .. }
            | Op::Library { id: I::Print | I::Write | I::PrintWith | I::PrintTabs | I::PrintError, .. }));
    library(needs, uses, natives, sets, big || promotes)
}

/// The object namespace can expose additional native values after the
/// compiler has established that the program needs that namespace.
pub(super) fn library(
    mut needs: Needs, uses: &LibraryUses, natives: &BTreeSet<u32>,
    sets: &[Rules], big: bool,
) -> Needs {
    for &id in natives {
        let Some(id) = I::from_id(id) else { continue };
        needs.intrinsic(id);
        if !matches!(area(id as u32), Area::Output | Area::Math | Area::Bits | Area::Clock | Area::Nothing) {
            // Non-output intrinsics can themselves call user code, invoke
            // conversion hooks or format diagnostics on arbitrary values.
            needs.objects();
        }
        match id {
            I::Print | I::PrintJoined | I::PrintTabs | I::Write if needs.named => needs.intrinsic(I::PrintWith),
            I::ToInteger if sets.iter().any(|r| r.has(Rules::PROMOTE_INTEGERS)) => {
                needs.intrinsic(I::IntegerParse);
                needs.intrinsic(I::IntegerFromFloat);
            }
            I::Min | I::Max if !uses.globals.is_empty() || uses.reflects || uses.indexed
                || needs.features.contains("aot-lib-objects") => needs.intrinsic(I::SetIsSubset),
            I::DivMod if sets.iter().any(|r| r.has(Rules::PERCENT_FORMATS)) => needs.intrinsic(I::TextFormatPercent),
            _ => {}
        }
    }
    if big {
        needs.features.insert("aot-bigint");
    }
    if needs.features.contains("aot-fiber") {
        needs.objects();
        // Closing a generator and assimilating thenables can enter the
        // dispatcher without an explicit intrinsic in the module.
        for id in [I::IteratorReturn, I::PromiseResolver, I::PromiseRejecter, I::CallWithReceiver] {
            needs.intrinsic(id);
        }
    }
    if needs.features.contains("aot-lib-objects") {
        if sets.iter().any(|r| r.has(Rules::BINDS_METHODS)) {
            needs.intrinsic(I::Bind);
        }
        if needs.reads_fields && needs.features.contains("aot-buffer") { needs.intrinsic(I::Length); }
    }
    needs
}

#[cfg(test)]
mod tests {
    use super::*;
    use ir::Builder;

    fn output(arg: Option<Const>) -> BTreeSet<&'static str> {
        let mut b = Builder::new("display", 1);
        let dst = b.reg();
        if let Some(c) = arg { b.constant(0, c); }
        b.expect(0, Type::Text);
        b.library(dst, I::PrintTabs, [0]);
        b.ret([]);
        let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
        let mut types = ir::infer::module(&m);
        ir::expect::module(&m, &mut types);
        features(&m, &types, &LibraryUses::default(), &BTreeSet::from([I::PrintTabs as u32]),
            &[Rules::default()], false, [Service::Intrinsic, Service::Return].into_iter()).features
    }

    #[test]
    fn managed_display_uses_proofs_not_annotations() {
        assert_eq!(output(Some(Const::text("value"))), BTreeSet::from(["aot-lib-output"]));
        assert_eq!(output(Some(Const::Bool(true))), BTreeSet::from(["aot-lib-output"]));
        assert_eq!(output(Some(Const::Int(17))), BTreeSet::from(["aot-lib-output", "aot-lib-numbers"]));
        let unknown = output(None);
        assert!(unknown.contains("aot-lib-display") && unknown.contains("aot-lib-objects"));
    }

    #[test]
    fn implicit_service_dependencies_are_preserved() {
        let mut needs = Needs::default();
        needs.intrinsic(I::BoundModule);
        assert!(needs.features.contains("aot-bind"));
        needs.service(Service::Contains);
        assert!(needs.features.contains("aot-lib-text"));
        assert!(needs.features.contains("aot-lib-objects"));
        let mut needs = Needs::default();
        needs.service(Service::Catch);
        assert!(needs.features.contains("aot-lib-objects"));
        let mut needs = Needs::default();
        needs.constant(&Const::List(vec![Const::Int(1)]));
        assert!(needs.features.contains("aot-lib-objects"));
    }

    #[test]
    fn math_and_clock_entries_do_not_select_whole_areas() {
        let natives = BTreeSet::from([I::PrintTabs as u32, I::Sin as u32, I::ClockMonotonic as u32]);
        let needs = library(Needs::default(), &LibraryUses::default(), &natives, &[Rules::default()], false);
        assert_eq!(needs.intrinsics, natives);
        assert_eq!(needs.features, BTreeSet::from(["aot-lib-output", "aot-lib-math", "aot-lib-clock"]));
    }

    #[test]
    fn delegated_ids_and_returned_natives_are_closed_transitively() {
        let mut needs = Needs::default();
        for id in [I::UniqueKey, I::Utf8Codes, I::UniqueKey] { needs.intrinsic(id); }
        assert_eq!(needs.intrinsics, BTreeSet::from([
            I::UniqueKey, I::ToSymbol, I::SymbolDescription, I::Utf8Codes, I::Utf8Next,
        ].map(|id| id as u32)));
        assert!(needs.features.contains("aot-lib-text"));
        assert!(needs.features.contains("aot-lib-codec"));
    }

    #[test]
    fn indirect_and_rule_dependent_dispatch_entries() {
        let natives = BTreeSet::from([I::Print as u32, I::ToInteger as u32]);
        let plain = library(Needs::default(), &LibraryUses::default(), &natives, &[Rules::default()], false);
        assert_eq!(plain.intrinsics, natives);
        let named = library(Needs { named: true, ..Default::default() }, &LibraryUses::default(),
            &natives, &[Rules::PROMOTE_INTEGERS], false);
        for id in [I::PrintWith, I::IntegerParse, I::IntegerFromFloat] {
            assert!(named.intrinsics.contains(&(id as u32)));
        }
        assert!(named.features.contains("aot-bigint"));
    }

    #[test]
    fn dynamic_arithmetic_keeps_implicit_map_and_text_operations() {
        let mut needs = Needs::default();
        let types = Types::default();
        let binary = |op| Op::Binary { dst: 2, op, lhs: 0, rhs: Operand::Reg(1), in_place: false };
        needs.operation(&binary(Arith::Or), &types, 0, Rules::default());
        needs.operation(&binary(Arith::Mod), &types, 0, Rules::PERCENT_FORMATS);
        assert!(needs.features.contains("aot-lib-maps"));
        assert!(needs.features.contains("aot-lib-text"));
        assert_eq!(needs.intrinsics, BTreeSet::from([
            I::MapCopy, I::MapUpdate, I::SetUnion, I::TextFormatPercent,
        ].map(|id| id as u32)));
        for (op, id) in [(Arith::And, I::SetIntersection), (Arith::Xor, I::SetSymmetricDifference),
            (Arith::Sub, I::SetDifference)] {
            let mut needs = Needs::default();
            needs.operation(&binary(op), &types, 0, Rules::default());
            assert_eq!(needs.intrinsics, BTreeSet::from([id as u32]));
        }
    }
}
