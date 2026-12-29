//! An immediate read through a captured cell need not materialize the cell
//! reference in a temporary. The running closure already owns it.
use super::{Lower, Node, Op, Service};

/// The intermediate register must disappear on success. A distinct destination
/// would leave the cell itself observable after the second instruction.
fn pair(first: &Op, second: &Op) -> Option<(u32, u32, bool)> {
    let Op::GetCapture { dst: temp, index } = first else { return None };
    let Op::GetCell { dst, cell, unset } = second else { return None };
    (temp == cell && dst == cell).then_some((*dst as u32, *index as u32, *unset))
}

impl Lower<'_, '_, '_> {
    pub(super) fn captured_cell_pair(&mut self, rest: &[(Node, usize)]) -> Result<bool, String> {
        let Some(&((state, next), out)) = rest.first() else { return Ok(false) };
        if next != self.pc + 1 || self.state != self.out || state != self.state || out != state || self.cold()
            || self.blocks.contains_key(&(state, next)) || self.loops.iter().any(|&(head, _)| head == next)
            || self.build.ir.rules_at(self.f, next) != self.rules {
            return Ok(false);
        }
        let Some((dst, index, unset)) = pair(&self.f.code[self.pc].op, &self.f.code[next].op) else {
            return Ok(false);
        };
        self.spellings.remove(&dst);
        let slow = self.b.create_block();
        let word = self.captured_cell(index, slow);
        // Keep the original destination's ownership facts until its single write.
        // Leave an allowed HOLE unchanged for a later source-level check.
        self.read_slot(dst, word, None, (!unset).then_some(slow))?;
        self.or(slow, |l| {
            // Preserve both original operations on a failed guard. In particular
            // an exception in GetCell must leave the capture in the destination.
            l.call(Service::GetUpvalue, dst, index, 0, 0)?;
            l.pc = next;
            let place = l.f.code[next].at;
            l.b.set_source(place.line, place.column);
            l.call(Service::GetCell, dst, dst, u32::from(unset), 0)
        })?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::jit::llvm::Compiler;
    use crate::ir::{Builder, Const, Module};
    use lumen_llvm::Optimization;

    #[test]
    fn captured_cell_requires_an_overwritten_intermediate() {
        let capture = Op::GetCapture { dst: 3, index: 7 };
        for unset in [false, true] {
            let read = |dst, cell| Op::GetCell { dst, cell, unset };
            assert_eq!(pair(&capture, &read(3, 3)), Some((3, 7, unset)));
            assert_eq!(pair(&capture, &read(4, 3)), None);
            assert_eq!(pair(&capture, &read(3, 4)), None);
            assert_eq!(pair(&capture, &read(4, 4)), None);
            assert_eq!(pair(&Op::GetCapturedCell { dst: 3, index: 7 }, &read(3, 3)), None);
            assert_eq!(pair(&capture, &Op::SetCell { src: 3, cell: 3 }), None);
        }
    }

    /// Build a small independent program. The optional store publishes the
    /// intermediate cell, so both reads must materialize their results.
    fn lowered(unset: bool, publish: bool) -> String {
        let mut b = Builder::new("captured", 0);
        b.function().captures = 1;
        let dst = b.reg();
        // The register owns a value already, so that a copy into it has to release one.
        b.get_global(dst, "earlier");
        b.emit(Op::GetCapture { dst, index: 0 });
        if publish { b.emit(Op::SetGlobal { name: Const::text("published"), src: dst }); }
        b.emit(Op::GetCell { dst, cell: dst, unset });
        b.ret([dst]);
        let program = Module { functions: vec![b.finish().unwrap()], init: vec![0], ..Module::default() };
        let mut c = Compiler::for_function(Optimization::None, "program", None).unwrap();
        c.add_program(program).unwrap();
        let module = c.finish().unwrap();
        module.verify().unwrap();
        module.ir().unwrap()
    }

    #[test]
    fn captured_cell_keeps_both_fallbacks_and_one_fewer_owned_copy() {
        for unset in [false, true] {
            let copies = |publish| {
                let text = lowered(unset, publish);
                let body = text.split("\ndefine ").filter_map(|s| s.split_once("\n}").map(|(f, _)| f))
                    .find(|f| f.contains("call i32 @lumen_d1_get_upvalue(")).unwrap();
                let fallback = body.lines().find(|line| line.contains("call i32 @lumen_d1_get_cell(")).unwrap();
                assert!(fallback.contains(&format!("i32 {}, i32 0)", u32::from(unset))), "{fallback}");
                // Every copy over a word that may be a reference has one way to let go of its last owner.
                let helper = format!("void @lumen_local_{}(", super::super::words::REPLACE);
                body.lines().filter(|l| l.contains("call ") && l.contains(&helper)).count()
            };
            let fused = copies(false);
            assert!(fused > 0);
            // The store in the global lets go of what that had, too.
            assert_eq!(copies(true), fused + 2);
        }
    }
}
