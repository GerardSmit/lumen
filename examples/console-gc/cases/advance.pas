program Motion;

function lumen_move(position, speed: Double): Double;
var next: Double;
begin
  next := position + speed;
  if next >= 256.0 then
    Result := next - 256.0
  else
    Result := next;
end;

begin
end.
