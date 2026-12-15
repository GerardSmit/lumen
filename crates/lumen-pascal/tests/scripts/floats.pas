program Floats;

var
  x, y: Double;
  s: Single;
  e: Extended;
  i: Integer;

begin
  x := 1.5;
  WriteLn('mul ' + FloatToStr(x * 2));
  y := 10;
  WriteLn('div ' + FloatToStr(y / 4));
  WriteLn('sum ' + FloatToStr(0.1 + 0.2));
  WriteLn('third ' + FloatToStr(1 / 3.0));
  WriteLn('big ' + FloatToStr(1.0E20));
  WriteLn('small ' + FloatToStr(1.5E-5));
  WriteLn('plain ' + FloatToStr(123456.789));
  WriteLn('neg ' + FloatToStr(-0.25));
  i := 3;
  x := i;
  WriteLn('int to float ' + FloatToStr(x));
  s := 0.1;
  WriteLn('single ' + FloatToStr(s));
  e := 2.5;
  WriteLn('extended ' + FloatToStr(e * e));
  WriteLn('round ' + IntToStr(Round(2.6)) + ' ' + IntToStr(Round(-2.6)));
  WriteLn('trunc ' + IntToStr(Trunc(2.9)) + ' ' + IntToStr(Trunc(-2.6)));
  WriteLn('sqrt ' + FloatToStr(Sqrt(16)));
  WriteLn('abs ' + FloatToStr(Abs(-2.5)));
  WriteLn('frac ' + FloatToStr(Frac(2.75)));
  WriteLn('int ' + FloatToStr(Int(2.75)));
  WriteLn('compare ' + IntToStr(Ord(1.5 < 2)) + IntToStr(Ord(2.5 = 2.5)) + IntToStr(Ord(3 > 3.5)));
  x := 7;
  y := 2;
  WriteLn('float div ' + FloatToStr(x / y));
  WriteLn('strtofloat ' + FloatToStr(StrToFloat('2.5') + 1));
end.
