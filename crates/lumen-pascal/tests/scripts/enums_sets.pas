program EnumsSets;

type
  TColor = (cRed, cGreen, cBlue);
  TColors = set of TColor;
  TLevel = (lvLow = 1, lvMid = 5, lvHigh = 9);

var
  c: TColor;
  s, t: TColors;
  l: TLevel;
  letters: set of Char;
  small: set of Byte;
  n: Integer;

function B(v: Boolean): string;
begin
  if v then Result := 'yes' else Result := 'no';
end;

function Name(c: TColor): string;
begin
  case c of
    cRed: Result := 'red';
    cGreen: Result := 'green';
    cBlue: Result := 'blue';
  end;
end;

function Count(s: TColors): Integer;
var
  k: TColor;
begin
  Result := 0;
  for k := cRed to cBlue do
    if k in s then
      Result := Result + 1;
end;

begin
  c := cGreen;
  WriteLn('ord ' + IntToStr(Ord(c)) + ' ' + Name(c));
  c := Succ(c);
  WriteLn('succ ' + Name(c));
  c := Pred(Pred(c));
  WriteLn('pred ' + Name(c));
  WriteLn('low/high ' + Name(Low(TColor)) + ' ' + Name(High(TColor)));
  WriteLn('compare ' + B(cRed < cBlue) + ' ' + B(cGreen = cGreen) + ' ' + B(cBlue <> cBlue));

  s := [cRed, cBlue];
  WriteLn('in ' + B(cRed in s) + ' ' + B(cGreen in s) + ' ' + B(cBlue in s));
  WriteLn('count ' + IntToStr(Count(s)));
  Include(s, cGreen);
  WriteLn('include ' + IntToStr(Count(s)));
  Exclude(s, cRed);
  WriteLn('exclude ' + B(cRed in s) + ' ' + IntToStr(Count(s)));
  t := [cRed, cGreen];
  WriteLn('union ' + IntToStr(Count(s + t)));
  WriteLn('intersect ' + IntToStr(Count(s * t)));
  WriteLn('difference ' + IntToStr(Count(s - t)));
  WriteLn('equal ' + B(s = [cGreen, cBlue]) + ' ' + B(s = t) + ' ' + B(s <> t));
  WriteLn('subset ' + B([cGreen] <= s) + ' ' + B(t <= s) + ' ' + B(s >= [cBlue]));
  s := [];
  WriteLn('empty ' + IntToStr(Count(s)));
  s := [cRed..cBlue];
  WriteLn('range ' + IntToStr(Count(s)));

  l := lvMid;
  WriteLn('explicit ' + IntToStr(Ord(l)) + ' ' + IntToStr(Ord(lvHigh)) + ' ' + IntToStr(Ord(lvLow)));
  case l of
    lvLow: WriteLn('low');
    lvMid, lvHigh: WriteLn('mid or high');
  end;

  letters := ['a'..'e', 'x'];
  WriteLn('chars ' + B('c' in letters) + ' ' + B('f' in letters) + ' ' + B('x' in letters));
  small := [1, 2, 200];
  n := 200;
  WriteLn('bytes ' + B(n in small) + ' ' + B(3 in small));
end.
