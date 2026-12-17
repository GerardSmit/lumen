program ArraysAlias;

type
  TFixed = array[2..5] of Integer;
  TShifted = array[-2..1] of Integer;
  TRow = array[0..2] of Integer;
  TGrid = array[0..1] of TRow;
  TDyn = array of Integer;

var
  a, b: TFixed;
  s, t: TShifted;
  g: TGrid;
  d, e: TDyn;
  i: Integer;

function Derive(n: Integer): Integer;
var
  k, v: Integer;
begin
  v := 1;
  for k := 1 to n do
    v := (v * 7 + k) mod 13;
  Result := v;
end;

procedure Bump(var x: Integer; by: Integer);
begin
  x := x + by;
end;

procedure Touch(v: TDyn; index: Integer);
begin
  v[index] := v[index] + 1000;
end;

function Total(const v: TDyn): Integer;
var
  k: Integer;
begin
  Result := 0;
  for k := Low(v) to High(v) do
    Result := Result + v[k];
end;

begin
  for i := Low(a) to High(a) do
    a[i] := Derive(i);
  b := a;
  b[3] := b[3] + 100;
  WriteLn('fixed ' + IntToStr(a[3]) + ' ' + IntToStr(b[3]) + ' ' + IntToStr(Low(a)) + ' ' + IntToStr(High(b)));

  for i := Low(s) to High(s) do
    s[i] := Derive(i + 3);
  t := s;
  s[-2] := -5;
  WriteLn('shifted ' + IntToStr(s[-2]) + ' ' + IntToStr(t[-2]) + ' ' + IntToStr(Length(t)));

  for i := 0 to 1 do
    g[i, 0] := Derive(i + 1);
  g[1][2] := Derive(2);
  Bump(g[1][2], Derive(3));
  Bump(g[0, 0], 5);
  WriteLn('nested ' + IntToStr(g[0, 0]) + ' ' + IntToStr(g[1][2]));

  SetLength(d, Derive(2) mod 3 + 2);
  for i := 0 to Length(d) - 1 do
    d[i] := Derive(i);
  e := d;
  Touch(e, 1);
  WriteLn('alias ' + IntToStr(d[1]) + ' ' + IntToStr(e[1]) + ' ' + IntToStr(Total(d)));
  SetLength(e, Length(d) + 3);
  e[Length(e) - 1] := 9;
  Touch(e, 0);
  WriteLn('resized ' + IntToStr(Length(d)) + ' ' + IntToStr(Length(e)) + ' ' + IntToStr(d[0]) + ' ' + IntToStr(e[0]) + ' ' + IntToStr(e[High(e)]));
  SetLength(e, 1);
  WriteLn('shrunk ' + IntToStr(Length(e)) + ' ' + IntToStr(Total(e)));
end.
