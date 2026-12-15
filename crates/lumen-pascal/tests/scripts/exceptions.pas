program Exceptions;

var
  trace: string;
  d: array of Integer;
  zero, k: Integer;
  t: TIFException;
  p: string;

procedure Note(const s: string);
begin
  trace := trace + s + ' ';
end;

procedure Flush;
begin
  WriteLn(trace);
  trace := '';
end;

procedure Fail;
begin
  RaiseException(erCustomError, 'boom');
end;

function Guarded(v: Integer): Integer;
begin
  Result := 0;
  try
    Note('try');
    if v = 1 then
      Exit(10);
    if v = 2 then
      Fail;
    Result := 20;
  finally
    Note('finally');
  end;
  Note('after');
end;

function ExitInFinallyRegion: Integer;
var
  i: Integer;
begin
  Result := 0;
  for i := 1 to 5 do
  begin
    try
      try
        if i = 3 then
          Exit(i);
        Note('body' + IntToStr(i));
      finally
        Note('inner' + IntToStr(i));
      end;
    finally
      Note('outer' + IntToStr(i));
    end;
  end;
end;

procedure Nested;
begin
  try
    try
      Note('a');
      Fail;
      Note('not reached');
    except
      Note('caught1');
      RaiseException(erException, 'second');
    end;
  except
    Note('caught2:' + ExceptionParam);
  end;
end;

procedure Rethrow;
var
  et: TIFException;
  ep: string;
begin
  try
    Fail;
  except
    et := ExceptionType;
    ep := ExceptionParam;
    Note('inner');
    RaiseException(et, ep + '!');
  end;
end;

procedure Cleanup;
begin
  try
    Note('work');
    Fail;
  finally
    Note('cleanup');
  end;
end;

begin
  try
    Fail;
  except
    WriteLn('type ' + IntToStr(Ord(ExceptionType)) + ' param ' + ExceptionParam);
    WriteLn('text ' + ExceptionToString(ExceptionType, ExceptionParam));
  end;

  try
    WriteLn('no error');
  except
    WriteLn('not reached');
  end;

  zero := 0;
  try
    WriteLn(IntToStr(5 div zero));
  except
    WriteLn('div ' + IntToStr(Ord(ExceptionType)) + ' ' + ExceptionToString(ExceptionType, ExceptionParam));
  end;

  SetLength(d, 3);
  try
    d[5] := 1;
  except
    WriteLn('range ' + IntToStr(Ord(ExceptionType)) + ' ' + ExceptionToString(ExceptionType, ExceptionParam));
  end;

  try
    RaiseException(erException, 'oops');
  except
    WriteLn(ExceptionToString(ExceptionType, ExceptionParam));
  end;

  WriteLn('guarded ' + IntToStr(Guarded(0)));
  Flush;
  WriteLn('guarded ' + IntToStr(Guarded(1)));
  Flush;
  try
    WriteLn('guarded ' + IntToStr(Guarded(2)));
  except
    Note('outer:' + ExceptionParam);
  end;
  Flush;

  WriteLn('exit in finally region ' + IntToStr(ExitInFinallyRegion));
  Flush;

  Nested;
  Flush;

  try
    Rethrow;
  except
    Note('top:' + ExceptionParam);
  end;
  Flush;

  try
    Cleanup;
  except
    Note('handled');
  end;
  Flush;

  try
    Fail;
  except
    Note('except');
  finally
    Note('finally');
  end;
  Flush;

  try
    try
      Fail;
    finally
      Note('inner finally');
    end;
  except
    Note('outer except');
  end;
  Flush;

  for k := 1 to 3 do
  begin
    try
      if k = 2 then
        Continue;
      Note('i' + IntToStr(k));
    finally
      Note('f' + IntToStr(k));
    end;
  end;
  Flush;

  try
    RaiseException(erCustomError, 'last');
  except
    t := ExceptionType;
    p := ExceptionParam;
  end;
  WriteLn('saved ' + IntToStr(Ord(t)) + ' ' + p);
end.
