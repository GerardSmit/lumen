program Lists;

var
  L, Other: TStringList;
  M: TMemoryStream;
  T: TStringStream;
  O: TObject;
  Buffer: String;
  I: Integer;

procedure Show(S: TStrings);
var
  K: Integer;
  Line: String;
begin
  for K := 0 to S.Count - 1 do
  begin
    Line := Line + S[K];
    if S.Objects[K] is TStringList then
      Line := Line + '=' + TStringList(S.Objects[K]).CommaText
    else if S.Objects[K] <> nil then
      Line := Line + '=object';
    Line := Line + ' ';
  end;
  WriteLn(Line);
end;

function Tags(Text: String): TStringList;
begin
  Result := TStringList.Create;
  Result.CommaText := Text;
end;

begin
  L := TStringList.Create;
  O := Tags('x,y');
  WriteLn(IntToStr(L.AddObject('m', O)));
  L.Add('z');
  L.InsertObject(0, 'q', TObject.Create);
  Show(L);
  WriteLn(IntToStr(L.IndexOfObject(O)) + ' ' + IntToStr(L.IndexOfObject(nil)) + ' ' + IntToStr(L.IndexOfObject(L)));

  L.Sort;
  Show(L);
  L.Move(0, 2);
  L.Exchange(0, 1);
  Show(L);
  L[2] := 'renamed';
  L.Objects[0] := Tags('new');
  Show(L);
  L.Sorted := True;
  L.AddObject('p', Tags('p'));
  Show(L);

  Other := TStringList.Create;
  Other.Assign(L);
  Other.AddStrings(L);
  L.Delete(0);
  Show(L);
  Show(Other);
  L.Objects[0].Free;
  L.Text := 'p';
  Show(L);
  try
    WriteLn(IntToStr(Ord(L.Objects[1] = nil)));
  except
    WriteLn(ExceptionToString(ExceptionType, ExceptionParam));
  end;

  M := TMemoryStream.Create;
  Buffer := 'abc'#0#255;
  M.WriteBuffer(Buffer, 5);
  WriteLn(IntToStr(M.Position) + '/' + IntToStr(M.Size));
  M.Position := 1;
  I := M.Read(Buffer, 100);
  WriteLn(IntToStr(I) + ' ' + IntToStr(Length(Buffer)) + ' ' + IntToStr(Ord(Buffer[4])));
  WriteLn(IntToStr(M.Seek(-2, soFromEnd)) + ' ' + IntToStr(M.Seek(1, soFromCurrent)) + ' ' + IntToStr(M.Seek(0, soFromBeginning)));
  try
    M.ReadBuffer(Buffer, 6);
  except
    WriteLn(ExceptionToString(ExceptionType, ExceptionParam));
  end;
  try
    M.Write('€', 1);
  except
    WriteLn(ExceptionToString(ExceptionType, ExceptionParam));
  end;
  try
    M.Position := -1;
  except
    WriteLn(ExceptionToString(ExceptionType, ExceptionParam));
  end;
  M.SetSize(2);
  WriteLn(IntToStr(M.Position) + '/' + IntToStr(M.Size));
  M.Clear;
  WriteLn(IntToStr(M.Size));

  L.Sorted := False;
  L.CommaText := 'één,"tw o"';
  M.WriteBuffer('skipped', 7);
  L.SaveToStream(M);
  M.Position := 7;
  L.LoadFromStream(M);
  WriteLn(L.CommaText + ' ' + IntToStr(M.Position));

  T := TStringStream.Create('naïve €');
  WriteLn(T.DataString + ' ' + IntToStr(T.Size) + ' ' + IntToStr(T.Position));
  WriteLn(T.ReadString(6));
  M.Clear;
  WriteLn(IntToStr(M.CopyFrom(T, 0)) + ' ' + IntToStr(M.Position));
  M.Seek(0, 0);
  WriteLn(IntToStr(M.CopyFrom(T, 0)));
  T := TStringStream.Create('');
  M.SaveToStream(T);
  T.WriteString('!');
  WriteLn(T.DataString);
  if T is TMemoryStream then WriteLn('memory');
  if not (T is TFileStream) then WriteLn('no file');
  T.Free;
  try
    WriteLn(IntToStr(T.Size));
  except
    WriteLn(ExceptionToString(ExceptionType, ExceptionParam));
  end;
end.
