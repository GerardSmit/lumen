program Formats;

var
  d: TDateTime;
  n: Integer;
  big: Int64;

begin
  WriteLn(Format('%d items', [3]));
  WriteLn(Format('%s=%d', ['a', 5]));
  WriteLn(Format('[%5d]', [42]));
  WriteLn(Format('[%-5d]', [42]));
  WriteLn(Format('[%05d]', [42]));
  WriteLn(Format('%d', [-5]));
  WriteLn(Format('%.2f', [3.14159]));
  WriteLn(Format('[%8.3f]', [2.5]));
  WriteLn(Format('[%5.1f]', [-0.26]));
  WriteLn(Format('%x', [255]));
  WriteLn(Format('%X', [48879]));
  WriteLn(Format('100%%', []));
  WriteLn(Format('[%10s]', ['right']));
  WriteLn(Format('[%-10s]', ['left']));
  WriteLn(Format('%s and %s', ['one', 'two']));
  n := 7;
  big := 9223372036854775807;
  WriteLn(Format('%d + %d = %d', [n, n, n + n]));
  WriteLn(Format('%s: %d, %.1f', ['mixed', 2, 0.5]));
  WriteLn(Format('%d', [big]));

  d := EncodeDate(2024, 3, 9) + EncodeTime(14, 5, 7, 0);
  WriteLn(FormatDateTime('yyyy-mm-dd hh:nn:ss', d));
  WriteLn(FormatDateTime('dd.mm.yy', d));
  WriteLn(FormatDateTime('d/m/yyyy', d));
  WriteLn(FormatDateTime('hh:nn', d));
  d := EncodeDate(1999, 12, 31) + EncodeTime(23, 59, 59, 0);
  WriteLn(FormatDateTime('yyyy-mm-dd hh:nn:ss', d));
end.
