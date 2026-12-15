program Nested;

var
  trace: string;

function Fact(n: Integer): Integer;
begin
  if n <= 1 then
    Result := 1
  else
    Result := n * Fact(n - 1);
end;

function Fib(n: Integer): Integer;
begin
  if n < 2 then
    Result := n
  else
    Result := Fib(n - 1) + Fib(n - 2);
end;

function IsOdd(n: Integer): Boolean; forward;

function IsEven(n: Integer): Boolean;
begin
  if n = 0 then
    Result := True
  else
    Result := IsOdd(n - 1);
end;

function IsOdd(n: Integer): Boolean;
begin
  if n = 0 then
    Result := False
  else
    Result := IsEven(n - 1);
end;

function Gcd(a, b: Integer): Integer;
begin
  if b = 0 then
    Result := a
  else
    Result := Gcd(b, a mod b);
end;

function Reverse(const s: string): string;
begin
  if Length(s) <= 1 then
    Result := s
  else
    Result := Reverse(Copy(s, 2, Length(s) - 1)) + s[1];
end;

function Outer(base: Integer): Integer;
var
  count: Integer;

  procedure Bump(by: Integer);
  begin
    count := count + by + base;
  end;

  function Inner(k: Integer): Integer;

    function Deepest: Integer;
    begin
      Result := count * 10;
    end;

  begin
    Bump(k);
    Result := Deepest;
  end;

begin
  count := 0;
  Bump(1);
  Result := Inner(2);
  Result := Result + count;
end;

function SumTo(n: Integer): Integer;
  function Go(k, acc: Integer): Integer;
  begin
    if k = 0 then
      Result := acc
    else
      Result := Go(k - 1, acc + k);
  end;
begin
  Result := Go(n, 0);
end;

procedure Note(const s: string);
begin
  trace := trace + s + ';';
end;

procedure Walk(depth: Integer);
begin
  Note('in' + IntToStr(depth));
  if depth < 3 then
    Walk(depth + 1);
  Note('out' + IntToStr(depth));
end;

function Depth(n: Integer): Integer;
begin
  if n = 0 then
    Result := 0
  else
    Result := 1 + Depth(n - 1);
end;

begin
  WriteLn('fact ' + IntToStr(Fact(10)));
  WriteLn('fib ' + IntToStr(Fib(15)));
  WriteLn('even ' + IntToStr(Ord(IsEven(10))) + IntToStr(Ord(IsEven(7))) + ' odd ' + IntToStr(Ord(IsOdd(7))));
  WriteLn('gcd ' + IntToStr(Gcd(84, 36)));
  WriteLn('reverse ' + Reverse('stressed'));
  WriteLn('outer ' + IntToStr(Outer(1)));
  WriteLn('sumto ' + IntToStr(SumTo(100)));
  Walk(1);
  WriteLn(trace);
  WriteLn('deep ' + IntToStr(Depth(1000)));
end.
