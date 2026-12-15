program Records;

type
  TPoint = record
    X, Y: Integer;
  end;
  TLine = record
    A, B: TPoint;
    Name: string;
  end;
  TGrid = record
    Cells: array[0..2] of Integer;
    Origin: TPoint;
  end;

var
  p, q: TPoint;
  l, m: TLine;
  g, h: TGrid;
  pts: array[0..1] of TPoint;
  c: TPoint;
  dyn: array of TPoint;

function MakePoint(ax, ay: Integer): TPoint;
begin
  Result.X := ax;
  Result.Y := ay;
end;

procedure Clobber(P: TPoint);
begin
  P.X := 100;
end;

procedure Shift(var P: TPoint; dx: Integer);
begin
  P.X := P.X + dx;
end;

function Show(const P: TPoint): string;
begin
  Result := '(' + IntToStr(P.X) + ',' + IntToStr(P.Y) + ')';
end;

begin
  p.X := 1;
  p.Y := 2;
  q := p;
  q.X := 5;
  WriteLn('copy ' + Show(p) + ' ' + Show(q));

  l.A := p;
  l.B := q;
  l.Name := 'first';
  m := l;
  m.A.X := 9;
  m.Name := 'second';
  WriteLn('nested ' + Show(l.A) + ' ' + Show(m.A) + ' ' + l.Name + ' ' + m.Name);

  q := MakePoint(7, 8);
  WriteLn('result ' + Show(q));
  Clobber(q);
  WriteLn('by value ' + Show(q));
  Shift(q, 10);
  WriteLn('var ' + Show(q));
  Shift(l.B, 1);
  WriteLn('var field ' + Show(l.B) + ' ' + Show(m.B));

  g.Cells[1] := 4;
  g.Origin.X := 3;
  h := g;
  h.Cells[1] := 40;
  h.Origin.X := 30;
  WriteLn('array field ' + IntToStr(g.Cells[1]) + ' ' + IntToStr(h.Cells[1]) + ' ' + IntToStr(g.Origin.X) + ' ' + IntToStr(h.Origin.X));

  pts[0] := p;
  pts[1] := MakePoint(2, 2);
  c := pts[0];
  c.X := 99;
  pts[1].X := 20;
  WriteLn('in array ' + Show(pts[0]) + ' ' + Show(pts[1]) + ' ' + Show(c));

  SetLength(dyn, 2);
  dyn[0] := p;
  dyn[0].Y := 50;
  WriteLn('dynamic ' + Show(dyn[0]) + ' ' + Show(p));

  with p do
  begin
    X := 11;
    Y := X + 1;
  end;
  WriteLn('with ' + Show(p));
end.
