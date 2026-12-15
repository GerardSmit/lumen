{ Header comment with a { brace and (* paren-star *) inside. }
PROGRAM CasingAndComments;

(* A block comment
   over several lines, with a // slash pair and a { brace. *)

// A line comment with { and (* and 'quote

VAR
  Counter: INTEGER;
  counter2: integer;
  Text: String;

PROCEDURE Hello(NAME: string);
BEGIN
  writeln('Hello, ' + name + '!');
END;

function  Twice ( X : Integer ) : Integer ;
begin
  RESULT := x * 2 ;
end ;

Begin
  HELLO('world');
  hello('again');
  COUNTER := 3;
  counter2 := TWICE(counter);
  WRITELN('counter ' + INTTOSTR(COUNTER) + ' ' + IntToStr(Counter2));
  Text := '// not a comment ' + '{ nor this } (* or this *)';
  WriteLn(Text);
  WriteLn('hex ' + IntToStr($FF) + ' ' + IntToStr($7fffffff));
  WriteLn('chars ' + #65#66 + 'x' + #67);
  WriteLn('quote ' + '''' + 'q' + '''');
  WriteLn('float ' + FloatToStr(1.5e2) + ' ' + FloatToStr(2E-1));
  IF counter = 3 THEN { trailing comment } WriteLn('three'); // another
  If CoUnTeR2 <> 7 Then
    WriteLn('six')
  Else
    WriteLn('seven');
  FOR Counter := 1 TO 3 DO (* inline *) Counter2 := Counter2 + Counter;
  WriteLn('sum ' + IntToStr(counter2));
  Counter2 := 1; { assignment } Counter2 := Counter2 + 1;
  WriteLn(IntToStr(Counter2));
End.
