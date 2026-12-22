program WideShifts;
{ The count of a shift is taken modulo the width of the operand. }
function Down(X, N: Int64): Int64;
begin
  Result := X shr N;
end;
function Up(X, N: Int64): Int64;
begin
  Result := X shl N;
end;
function NarrowDown(X, N: LongInt): LongInt;
begin
  Result := X shr N;
end;
begin
  WriteLn(Down(4, 66));
  WriteLn(Down(-3, 65));
  WriteLn(Down(5, 64));
  WriteLn(Down(-1, -1));
  WriteLn(Up(1, 66));
  WriteLn(Up(3, 127));
  WriteLn(NarrowDown(-8, 33));
end.
