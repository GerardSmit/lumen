program Actor;
{ Called by the game loop in check.c. The state lives in the script between frames. }
const
  Limit = 8.0;
var
  Started: Integer;
  X, Speed: Double;

function place(Position, Velocity: Double): Double;
begin
  X := Position;
  Speed := Velocity;
  Result := Started;
end;

function step(Dt: Double): Double;
begin
  X := X + Speed * Dt;
  if (X > Limit) or (X < 0) then
  begin
    if X < 0 then X := 0 else X := Limit;
    Speed := -Speed;
  end;
  Result := X;
end;

function say(N: Double): Double;
begin
  WriteLn('frame ' + IntToStr(Round(N)));
  Result := N;
end;

function fail(N: Double): Double;
begin
  X := X + N;
  RaiseException(erCustomError, 'lost the player');
  Result := 0;
end;

begin
  Started := Started + 1;
end.
