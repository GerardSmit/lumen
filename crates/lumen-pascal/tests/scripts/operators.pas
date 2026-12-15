program Operators;
procedure P(N: String; V: Int64); begin WriteLn(N + ' ' + IntToStr(V)); end;
var i, k: Integer; x: Int64; s: SmallInt; c: Cardinal;
begin
  i := -1; k := 28; x := -1; s := -1; c := $80000000;
  P('-1 shr 28', -1 shr 28); P('(-1) shr 28', (-1) shr 28); P('-1 shr 1', -1 shr 1); P('-256 shr 4', -256 shr 4);
  P('i shr 28', i shr 28); P('i shr k', i shr k); P('i shr 1', i shr 1); P('x shr 1', x shr 1); P('x shr 60', x shr 60);
  P('s shr 4', s shr 4); P('c shr 31', c shr 31); P('1 shl 33', 1 shl 33); k := 33; i := 1; P('i shl 33', i shl k); P('i shr 33', i shr k);
  P('-2 * 3', -2 * 3); P('-7 mod 3', -7 mod 3); P('-2 + 5', -2 + 5); P('- 8 div 3', -8 div 3); P('not 1 + 5', not 1 + 5); 
  P('-i + 5', -i + 5); i := 7; P('-i mod 4', -i mod 4); P('-i div 2', -i div 2); P('-i shr 1', -i shr 1);
end.
