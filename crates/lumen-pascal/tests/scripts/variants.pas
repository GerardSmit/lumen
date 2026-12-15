program Variants;

var
  v, w: Variant;
  i: Integer;
  s: string;
  x: Double;
  empty: Variant;

begin
  WriteLn('empty ' + IntToStr(Ord(VarIsEmpty(empty))) + IntToStr(Ord(VarIsNull(empty))));
  v := 5;
  v := v + 2;
  WriteLn('int ' + IntToStr(v));
  v := v + 0.5;
  WriteLn('float ' + FloatToStr(v));
  v := 'abc';
  s := v;
  WriteLn('string ' + s + ' ' + v + 'd');
  v := 42;
  s := v;
  WriteLn('to string ' + s);
  v := 2.5;
  s := v;
  WriteLn('to string ' + s);
  v := '7';
  i := v;
  WriteLn('numeric string ' + IntToStr(i + 1));
  v := 3;
  w := 4;
  WriteLn('add ' + IntToStr(v + w) + ' mul ' + IntToStr(v * w));
  x := v * 1.5;
  WriteLn('float mul ' + FloatToStr(x));
  WriteLn('compare ' + IntToStr(Ord(v = 3)) + IntToStr(Ord(v < w)) + IntToStr(Ord(w <> 4)));
  v := True;
  if v then
    WriteLn('boolean')
  else
    WriteLn('not boolean');

  v := Null;
  WriteLn('null ' + IntToStr(Ord(VarIsNull(v))) + IntToStr(Ord(VarIsEmpty(v))));
  w := v + 1;
  WriteLn('null arithmetic ' + IntToStr(Ord(VarIsNull(w))));
  w := Null;
  WriteLn('null equal ' + IntToStr(Ord(VarIsNull(w))));
  try
    s := v;
    WriteLn('not reached');
  except
    WriteLn('null to string ' + IntToStr(Ord(ExceptionType)) + ' ' + ExceptionToString(ExceptionType, ExceptionParam));
  end;
  v := 1;
  WriteLn('reassigned ' + IntToStr(Ord(VarIsNull(v))));
end.
