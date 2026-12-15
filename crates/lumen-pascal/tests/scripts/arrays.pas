program Arrays;

type
  TInts = array of Integer;

var
  a, b: array[1..3] of Integer;
  m: array[0..1, 0..2] of Integer;
  off: array[5..7] of string;
  d, e, f: TInts;
  names: array of string;
  i, j, sum: Integer;

function Total(const v: TInts): Integer;
var
  k: Integer;
begin
  Result := 0;
  for k := 0 to Length(v) - 1 do
    Result := Result + v[k];
end;

procedure Fill(v: TInts);
begin
  v[0] := 77;
end;

begin
  a[1] := 10;
  a[2] := 20;
  a[3] := 30;
  b := a;
  b[2] := 99;
  WriteLn('static copy ' + IntToStr(a[2]) + ' ' + IntToStr(b[2]));
  WriteLn('bounds ' + IntToStr(Low(a)) + ' ' + IntToStr(High(a)) + ' ' + IntToStr(Length(a)));

  for i := 0 to 1 do
    for j := 0 to 2 do
      m[i, j] := i * 10 + j;
  WriteLn('2d ' + IntToStr(m[0, 2]) + ' ' + IntToStr(m[1, 1]) + ' ' + IntToStr(m[1][2]));

  off[5] := 'five';
  off[7] := 'seven';
  WriteLn('offset ' + off[5] + ' ' + off[7] + '|' + off[6] + '|');

  WriteLn('empty ' + IntToStr(Length(d)) + ' ' + IntToStr(High(d)));
  SetLength(d, 3);
  d[0] := 1;
  d[1] := 2;
  d[2] := 3;
  e := d;
  e[0] := 5;
  WriteLn('shared ' + IntToStr(d[0]) + ' ' + IntToStr(e[0]));
  SetLength(e, 5);
  e[0] := 7;
  e[4] := 9;
  WriteLn('setlength copies ' + IntToStr(d[0]) + ' ' + IntToStr(e[0]) + ' ' + IntToStr(Length(d)) + ' ' + IntToStr(Length(e)));
  WriteLn('kept ' + IntToStr(e[1]) + ' ' + IntToStr(e[2]) + ' ' + IntToStr(e[3]) + ' ' + IntToStr(e[4]));
  SetLength(e, 2);
  WriteLn('shrunk ' + IntToStr(Length(e)) + ' ' + IntToStr(e[1]));

  Fill(d);
  WriteLn('by reference ' + IntToStr(d[0]));
  WriteLn('total ' + IntToStr(Total(d)));

  f := [10, 20, 30];
  sum := 0;
  for i := Low(f) to High(f) do
    sum := sum + f[i];
  WriteLn('literal ' + IntToStr(sum) + ' ' + IntToStr(Length(f)));

  SetLength(names, 2);
  names[0] := 'x';
  names[1] := 'y';
  WriteLn('strings ' + names[0] + names[1] + IntToStr(Length(names[0])));
  SetLength(names, 0);
  WriteLn('cleared ' + IntToStr(Length(names)));
end.
