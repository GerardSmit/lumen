program Params;

type
  TBox = record
    Value: Integer;
    Tag: string;
  end;

var
  g: Integer;
  arr: array[0..2] of Integer;
  dyn: array of Integer;
  box: TBox;
  boxes: array[0..1] of TBox;

procedure AddTwo(var n: Integer);
begin
  n := n + 2;
end;

procedure AddFour(var n: Integer);
begin
  AddTwo(n);
  AddTwo(n);
end;

procedure Swap(var a, b: Integer);
var
  t: Integer;
begin
  t := a;
  a := b;
  b := t;
end;

procedure Produce(out n: Integer; out s: string);
begin
  n := 7;
  s := 'seven';
end;

procedure Describe(const s: string; const n: Integer);
begin
  WriteLn('const ' + s + ' ' + IntToStr(n));
end;

procedure Append(var s: string; const part: string);
begin
  s := s + part;
end;

procedure TouchGlobal(var n: Integer);
begin
  n := n + 1;
  g := g + 100;
end;

procedure Recurse(var n: Integer; depth: Integer);
begin
  if depth = 0 then
    Exit;
  n := n + depth;
  Recurse(n, depth - 1);
end;

function Twice(var n: Integer): Integer;
begin
  n := n * 2;
  Result := n;
end;

procedure Locals;
var
  x, y: Integer;
  s: string;
begin
  x := 1;
  AddFour(x);
  WriteLn('local ' + IntToStr(x));
  y := 100;
  Swap(x, y);
  WriteLn('swap ' + IntToStr(x) + ' ' + IntToStr(y));
  s := 'ab';
  Append(s, 'cd');
  WriteLn('string ' + s);
end;

begin
  Locals;
  g := 10;
  AddTwo(g);
  WriteLn('global ' + IntToStr(g));
  TouchGlobal(g);
  WriteLn('global touched ' + IntToStr(g));

  arr[0] := 1;
  arr[1] := 2;
  arr[2] := 3;
  AddFour(arr[1]);
  Swap(arr[0], arr[2]);
  WriteLn('static elements ' + IntToStr(arr[0]) + ' ' + IntToStr(arr[1]) + ' ' + IntToStr(arr[2]));

  SetLength(dyn, 2);
  dyn[1] := 5;
  AddFour(dyn[1]);
  WriteLn('dynamic element ' + IntToStr(dyn[1]));

  box.Value := 3;
  boxes[1].Value := 30;
  AddFour(box.Value);
  AddTwo(boxes[1].Value);
  Append(box.Tag, 'tag');
  WriteLn('fields ' + IntToStr(box.Value) + ' ' + IntToStr(boxes[1].Value) + ' ' + box.Tag);

  Swap(box.Value, g);
  WriteLn('mixed ' + IntToStr(box.Value) + ' ' + IntToStr(g));

  Produce(arr[0], box.Tag);
  WriteLn('out ' + IntToStr(arr[0]) + ' ' + box.Tag);

  g := 0;
  Recurse(g, 4);
  WriteLn('recursive ' + IntToStr(g));

  g := 3;
  WriteLn('function ' + IntToStr(Twice(g)) + ' ' + IntToStr(g));

  Describe('text', g + 1);
end.
