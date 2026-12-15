program ProcVars;

type
  TIntFn = function(x: Integer): Integer;
  TAction = procedure(const msg: string);
  TCombine = function(a, b: Integer): Integer;

var
  f, g: TIntFn;
  act: TAction;
  ops: array[0..2] of TCombine;
  none: TIntFn;
  i: Integer;
  total: Integer;

function Dbl(x: Integer): Integer;
begin
  Result := x * 2;
end;

function Square(x: Integer): Integer;
begin
  Result := x * x;
end;

function Add(a, b: Integer): Integer;
begin
  Result := a + b;
end;

function Mul(a, b: Integer): Integer;
begin
  Result := a * b;
end;

function Sub(a, b: Integer): Integer;
begin
  Result := a - b;
end;

procedure Shout(const msg: string);
begin
  WriteLn(UpperCase(msg) + '!');
end;

procedure Whisper(const msg: string);
begin
  WriteLn(LowerCase(msg) + '...');
end;

function Apply(fn: TIntFn; x: Integer): Integer;
begin
  Result := fn(x);
end;

function Twice(fn: TIntFn; x: Integer): Integer;
begin
  Result := Apply(fn, Apply(fn, x));
end;

procedure Repeat3(a: TAction; const s: string);
var
  k: Integer;
begin
  for k := 1 to 3 do
    a(s);
end;

function Pick(useSquare: Boolean): TIntFn;
begin
  if useSquare then
    Result := @Square
  else
    Result := @Dbl;
end;

begin
  f := @Dbl;
  WriteLn('call ' + IntToStr(f(4)));
  g := @Square;
  WriteLn('call ' + IntToStr(g(4)));
  f := g;
  WriteLn('assigned ' + IntToStr(f(5)));
  WriteLn('param ' + IntToStr(Apply(@Dbl, 21)) + ' ' + IntToStr(Apply(f, 6)));
  WriteLn('twice ' + IntToStr(Twice(@Dbl, 3)) + ' ' + IntToStr(Twice(@Square, 3)));

  act := @Shout;
  act('hello');
  act := @Whisper;
  act('HELLO');
  Repeat3(@Shout, 'go');

  ops[0] := @Add;
  ops[1] := @Mul;
  ops[2] := @Sub;
  total := 0;
  for i := 0 to 2 do
    total := total + ops[i](6, 3);
  WriteLn('array ' + IntToStr(total) + ' ' + IntToStr(ops[1](7, 7)));

  f := Pick(True);
  g := Pick(False);
  WriteLn('returned ' + IntToStr(f(9)) + ' ' + IntToStr(g(9)));
  WriteLn('nil ' + IntToStr(Ord(Assigned(none))) + IntToStr(Ord(Assigned(f))));
  none := @Dbl;
  WriteLn('nil ' + IntToStr(Ord(Assigned(none))));
  none := nil;
  WriteLn('nil ' + IntToStr(Ord(Assigned(none))));
end.
