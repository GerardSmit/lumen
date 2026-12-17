; Keep the shifts variable through instruction selection on 32-bit MIPS.
declare i64 @llvm.ctlz.i64(i64, i1)

define void @check_shifts(i64 %x, i32 %count, ptr %out) {
  %n = zext i32 %count to i64
  %left = shl i64 %x, %n
  %logical = lshr i64 %x, %n
  %signed = ashr i64 %x, %n

  ; The upper word is zero, so LLVM can prove this shift is at least 32.
  ; The caller supplies a nonzero low word to avoid shifting by 64.
  %low = and i64 %x, 4294967295
  %zeros = call i64 @llvm.ctlz.i64(i64 %low, i1 false)
  %normalized = shl i64 %low, %zeros

  %p1 = getelementptr i64, ptr %out, i32 1
  %p2 = getelementptr i64, ptr %out, i32 2
  %p3 = getelementptr i64, ptr %out, i32 3
  store i64 %left, ptr %out
  store i64 %logical, ptr %p1
  store i64 %signed, ptr %p2
  store i64 %normalized, ptr %p3
  ret void
}
