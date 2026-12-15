program Strings;

var
  s, t, u, e: string;
  i: Integer;
  c: Char;

begin
  s := 'Hello';
  WriteLn('length ' + IntToStr(Length(s)));
  s[1] := 'J';
  WriteLn(s);
  WriteLn('first ' + s[1] + ' last ' + s[Length(s)]);
  WriteLn('copy ' + Copy(s, 2, 3));
  WriteLn('copy clamp ' + Copy('abc', 2, 100) + '|' + Copy('abc', 5, 1) + '|');
  WriteLn('pos ' + IntToStr(Pos('l', s)) + ' ' + IntToStr(Pos('z', s)) + ' ' + IntToStr(Pos('ello', s)));
  Delete(s, 1, 1);
  WriteLn(s);
  Insert('H', s, 1);
  WriteLn(s);
  Insert('--', s, 3);
  WriteLn(s);
  Delete(s, 3, 2);
  WriteLn(s);
  Delete(s, 10, 2);
  WriteLn(s);
  WriteLn(UpperCase(s) + ' ' + LowerCase(s));
  WriteLn('[' + Trim('  padded  ') + ']');
  WriteLn('it''s');
  t := 'a' + #66 + Chr(67) + 'd';
  WriteLn(t);
  c := t[2];
  WriteLn('ord ' + IntToStr(Ord(c)));
  WriteLn('compare ' + IntToStr(Ord('a' < 'b')) + IntToStr(Ord('abc' = 'abc')) + IntToStr(Ord('b' > 'abc')));
  WriteLn(IntToStr(StrToInt('42') + 1));
  for i := 1 to Length(t) do
    s := s + t[i];
  WriteLn(s);
  u := 'Äpfel öl';
  WriteLn('umlaut length ' + IntToStr(Length(u)));
  WriteLn('umlaut first ' + Copy(u, 1, 1) + ' ' + IntToStr(Ord(u[1])));
  WriteLn('umlaut pos ' + IntToStr(Pos('öl', u)));
  e := 'a' + #55357 + #56832 + 'b';
  WriteLn('emoji length ' + IntToStr(Length(e)));
  WriteLn('emoji pos ' + IntToStr(Pos('b', e)));
  WriteLn('emoji units ' + IntToStr(Ord(e[2])) + ' ' + IntToStr(Ord(e[3])));
  WriteLn('emoji copy ' + Copy(e, 2, 2));
  Delete(e, 2, 2);
  WriteLn(e);
end.
