program Mixed;

type
  TColor = (clRed, clGreen, clBlue);
  TColors = set of TColor;
  TPoint = record
    X, Y: Integer;
  end;
  TShape = record
    Name: string;
    At: TPoint;
    Points: array of TPoint;
    Grid: array[1..2] of array[0..1] of Integer;
  end;
  TStep = function(N: Integer): Integer;

const
  Limit = 3 * 2 + 1;
  Greeting = 'Hi' + #32 + 'there';
  Warm = [clRed, clGreen];

var
  Shape, Other: TShape;
  Names: TStringList;
  Colors: TColors;
  C: TColor;
  I, Total: Integer;
  B: Byte;
  Ch: Char;
  S: string;
  V: Variant;
  Step: TStep;
  D: Double;

function Twice(N: Integer): Integer;
begin
  Result := N * 2;
end;

function Fib(N: Integer): Integer;
begin
  if N < 2 then
    Fib := N
  else
    Fib := Fib(N - 1) + Fib(N - 2);
end;

procedure Swap(var A, B: Integer);
var
  T: Integer;
begin
  T := A;
  A := B;
  B := T;
end;

procedure Move(var P: TPoint; const By: TPoint);
begin
  P.X := P.X + By.X;
  Inc(P.Y, By.Y);
end;

function Early(N: Integer): string;
var
  K: Integer;
begin
  Result := 'none';
  for K := 1 to 10 do
  begin
    try
      if K = N then
      begin
        Result := 'found ' + IntToStr(K);
        Exit;
      end;
      if K = 5 then Break;
    finally
      Total := Total + 1;
    end;
  end;
  Result := Result + '!';
end;

function Make(X, Y: Integer): TPoint;
begin
  Result.X := X;
  Result.Y := Y;
end;

begin
  WriteLn(Greeting + ' ' + IntToStr(Limit));
  Shape.Name := 'box';
  Shape.At := Make(1, 2);
  SetLength(Shape.Points, 2);
  Shape.Points[1] := Make(5, 6);
  Shape.Grid[2][1] := 9;
  Shape.Grid[1, 0] := 4;
  Other := Shape;
  Move(Other.At, Make(10, 10));
  Move(Other.Points[0], Make(1, 1));
  WriteLn(IntToStr(Shape.At.X) + ',' + IntToStr(Other.At.X) + ',' + IntToStr(Other.At.Y));
  Swap(Other.Grid[2][1], Other.Grid[1][0]);
  WriteLn(IntToStr(Other.Grid[2][1]) + IntToStr(Other.Grid[1][0]) + IntToStr(Shape.Grid[2][1]));
  with Shape, At do
  begin
    X := Abs(-7);
    Name := Name + '!';
  end;
  WriteLn(Shape.Name + IntToStr(Shape.At.X));

  Colors := Warm;
  Include(Colors, clBlue);
  Exclude(Colors, clRed);
  S := '';
  for C := clRed to clBlue do
    if C in Colors then S := S + IntToStr(Ord(C));
  WriteLn(S);
  WriteLn(IntToStr(Ord(High(TColor))) + IntToStr(Ord(Succ(clRed))));

  Names := TStringList.Create;
  try
    Names.Add('pear');
    Names.Add('apple');
    Names.Sort;
    Names[0] := UpperCase(Names[0]);
    Names.Add('key=value');
    for I := 0 to Names.Count - 1 do
      Write(Names[I] + ';');
    WriteLn(Names.Values['key']);
  finally
    Names.Free;
  end;

  Total := 0;
  WriteLn(Early(3) + ' ' + IntToStr(Total));
  Total := 0;
  WriteLn(Early(8) + ' ' + IntToStr(Total));
  WriteLn(IntToStr(Fib(15)));
  Step := @Twice;
  WriteLn(IntToStr(Step(Step(4))));

  S := '';
  for Ch := 'a' to 'e' do
  begin
    if Ch = 'c' then Continue;
    S := S + Ch;
  end;
  S[1] := UpperCase(S[1])[1];
  WriteLn(S + IntToStr(Pos('d', S)));
  case S[2] of
    'a', 'c'..'z': WriteLn('wrong');
    'b': WriteLn('b');
  else
    WriteLn('other');
  end;

  B := 250;
  for I := 1 to 10 do B := B + 1;
  V := 'x';
  V := V + 1;
  D := Max(2, 5) / 2;
  WriteLn(IntToStr(B) + V + ' ' + FloatToStr(D) + ' ' + FloatToStr(Max(2.5, 1) / 2));
  I := 0;
  repeat
    Inc(I);
    if I mod 2 = 0 then Continue;
    while True do
      if I > 0 then Break;
  until I >= 5;
  WriteLn(IntToStr(I) + ' ' + Copy('abcdef', 3, 2) + ' ' + BoolToStr(not (I = 5) or (I > 4) and (I < 6)));
  WriteLn(Format('%s/%d/%.2f', ['z', Length(Copy(Shape.Points, 1, 1)), 1.005 + 1]));
  try
    Shape.Points[7] := Make(0, 0);
  except
    WriteLn('caught');
  end;
end.
