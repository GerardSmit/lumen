program Control;

type
  TDay = (dMon, dTue, dWed, dThu, dFri, dSat, dSun);

var
  i, j, n, count: Integer;
  s: string;
  d: TDay;

function Classify(v: Integer): string;
begin
  case v of
    0: Result := 'zero';
    1, 2, 3: Result := 'small';
    4..9: Result := 'medium';
    10..99:
      begin
        Result := 'large';
        if v > 50 then
          Result := Result + '+';
      end;
  else
    Result := 'other';
  end;
end;

function Kind(c: Char): string;
begin
  case c of
    'a', 'e', 'i', 'o', 'u': Result := 'vowel';
    'b'..'d', 'f'..'h', 'j'..'n', 'p'..'t', 'v'..'z': Result := 'consonant';
    '0'..'9': Result := 'digit';
  else
    Result := 'symbol';
  end;
end;

function FindFirst(limit: Integer): Integer;
var
  k: Integer;
begin
  Result := -1;
  for k := 1 to 100 do
    if k * k > limit then
    begin
      Result := k;
      Exit;
    end;
end;

function Early(v: Integer): Integer;
begin
  if v < 0 then
    Exit(-1);
  Result := v * 2;
  if v > 10 then
    Exit;
  Result := Result + 1;
end;

function Jump(v: Integer): string;
label
  skip, done;
begin
  Result := 'start';
  if v > 0 then
    goto skip;
  Result := Result + ',negative';
  goto done;
skip:
  Result := Result + ',positive';
done:
  Result := Result + ',end';
end;

begin
  WriteLn('case ' + Classify(0) + ' ' + Classify(2) + ' ' + Classify(7) + ' ' + Classify(42) + ' ' + Classify(77) + ' ' + Classify(500) + ' ' + Classify(-1));
  WriteLn('chars ' + Kind('e') + ' ' + Kind('x') + ' ' + Kind('7') + ' ' + Kind('#'));
  d := dWed;
  case d of
    dMon..dFri: WriteLn('weekday');
    dSat, dSun: WriteLn('weekend');
  end;

  s := '';
  for i := 1 to 5 do
    s := s + IntToStr(i);
  WriteLn('for ' + s + ' after ' + IntToStr(i));
  s := '';
  for i := 5 downto 1 do
    s := s + IntToStr(i);
  WriteLn('downto ' + s + ' after ' + IntToStr(i));
  n := 3;
  count := 0;
  for i := 1 to n do
  begin
    n := n + 1;
    count := count + 1;
  end;
  WriteLn('bounds once ' + IntToStr(count) + ' ' + IntToStr(n));
  for d := dMon to dWed do
    s := s + 'x';
  WriteLn('enum loop ' + IntToStr(Ord(d)));

  i := 0;
  while i < 10 do
  begin
    i := i + 3;
  end;
  WriteLn('while ' + IntToStr(i));
  i := 100;
  while i < 10 do
    i := i + 1;
  WriteLn('while skipped ' + IntToStr(i));
  i := 0;
  repeat
    i := i + 4;
  until i > 10;
  WriteLn('repeat ' + IntToStr(i));
  i := 50;
  repeat
    i := i + 1;
  until True;
  WriteLn('repeat once ' + IntToStr(i));

  count := 0;
  for i := 1 to 100 do
  begin
    if i mod 2 = 0 then
      Continue;
    if i > 9 then
      Break;
    count := count + i;
  end;
  WriteLn('break/continue ' + IntToStr(count) + ' at ' + IntToStr(i));

  s := '';
  for i := 1 to 3 do
    for j := 1 to 3 do
    begin
      if j = 2 then
        Continue;
      if (i = 2) and (j = 3) then
        Break;
      s := s + IntToStr(i) + IntToStr(j) + ' ';
    end;
  WriteLn('nested ' + s);

  i := 0;
  while True do
  begin
    i := i + 1;
    if i = 7 then
      Break;
  end;
  WriteLn('endless ' + IntToStr(i));

  WriteLn('exit ' + IntToStr(FindFirst(50)) + ' ' + IntToStr(FindFirst(100000)));
  WriteLn('exit value ' + IntToStr(Early(-5)) + ' ' + IntToStr(Early(3)) + ' ' + IntToStr(Early(20)));
  WriteLn('goto ' + Jump(1) + ' | ' + Jump(-1));

  if (i > 5) and (i < 10) then
    WriteLn('if and')
  else
    WriteLn('if else');
  if i = 1 then
    WriteLn('one')
  else if i = 7 then
    WriteLn('seven')
  else
    WriteLn('other');
end.
