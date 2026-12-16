program Motion;
type TBody = record
    x, speed: Double;
end;

function lumen_integrate(var body: TBody): Double;
begin
  body.x := body.x + body.speed;
  Result := body.x;
end;

function lumen_collide(var a, b: TBody; dt: Double): Double;
var speed: Double;
begin
  speed := a.speed;
  a.speed := b.speed;
  b.speed := speed;
  a.x := a.x + a.speed * dt;
  b.x := b.x + b.speed * dt;
  Result := a.x + b.x;
end;

begin
end.
