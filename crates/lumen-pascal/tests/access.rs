//! What a script may reach is what `Options::access` says.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use lumen_os::access::Access;
use lumen_os::vfs::{FileSystem, MemFs, OsFs, Restricted};
use lumen_pascal::runtime::{Options, Runtime};

fn run(access: Access, body: &str) -> String {
    run_program(
        access,
        &format!("var l: TStringList; i: Integer;\nbegin\n  l := TStringList.Create;\n{body}\nend.\n"),
    )
}

fn run_program(access: Access, src: &str) -> String {
    let out: Rc<RefCell<Vec<String>>> = Rc::default();
    let sink = out.clone();
    let mut rt = Runtime::with_options(Options {
        output: Box::new(move |line| sink.borrow_mut().push(line.to_string())),
        access,
        ..Options::default()
    });
    let program = rt.load("access", src).unwrap();
    if let Err(e) = rt.run_main(&program) {
        out.borrow_mut().push(rt.error_text(&e));
    }
    let lines = out.borrow().join("|");
    lines
}

const SAVE: &str = "l.Add('één'); l.Add('two'); l.SaveToFile('out.txt'); l.Clear; l.LoadFromFile('out.txt'); WriteLn(l.CommaText);";

#[test]
fn nothing_by_default() {
    let out = run(Access::default(), SAVE);
    assert!(out.contains("Cannot create file \"out.txt\""), "{out}");
    let caught = run(
        Access::default(),
        "try l.LoadFromFile('x'); except WriteLn('refused'); end;",
    );
    assert_eq!(caught, "refused");
}

#[test]
fn files_in_memory() {
    let mem = Arc::new(MemFs::new());
    mem.insert("/old.txt", b"caf\xe9\r\nb".to_vec(), 0o644, 0o755);
    let access = Access::none().with_files(mem.clone());
    assert_eq!(
        run(access.clone(), &SAVE.replace("out.txt", "/out.txt")),
        "één,two"
    );
    assert_eq!(
        mem.read_file("/out.txt", 0).unwrap(),
        "één\r\ntwo\r\n".as_bytes()
    );
    assert_eq!(
        run(access, "l.LoadFromFile('/old.txt'); WriteLn(l[0]);"),
        "café"
    );
}

#[test]
fn one_folder() {
    let dir = OsFs
        .mkdtemp(&std::env::temp_dir().join("lumen-pas-").to_string_lossy())
        .unwrap();
    let access =
        Access::none().with_files(Arc::new(Restricted::folder(Arc::new(OsFs), &dir).unwrap()));
    assert_eq!(run(access.clone(), SAVE), "één,two");
    let out = run(access, "l.SaveToFile('../lumen-pas-escaped.txt');");
    assert!(out.contains("Cannot create file"), "{out}");
    std::fs::remove_file(std::path::Path::new(&dir).join("out.txt")).unwrap();
    std::fs::remove_dir(&dir).unwrap();
}

#[test]
fn lists() {
    let body = "l.Append('b'); l.Add('a'); l.Add('c'); l.Move(0, 2); WriteLn(l.CommaText);
        l.Sorted := True; if l.Find('B', i) then WriteLn(IntToStr(i)); if not l.Find('bb', i) then WriteLn(IntToStr(i));
        l.SetText('x'#13#10'y'); WriteLn(IntToStr(l.Count)); l.BeginUpdate; l.EndUpdate;";
    assert_eq!(run(Access::none(), body), "a,c,b|1|2|2");
    let two = "var a, b: TStringList;\nbegin a := TStringList.Create; b := TStringList.Create; a.CommaText := 'p,q'; b.Assign(a);\n\
        if a.Equals(b) then WriteLn('same'); b.AddStrings(a); WriteLn(b.CommaText); if a.Equals(b) then WriteLn('wrong'); end.";
    let out: Rc<RefCell<Vec<String>>> = Rc::default();
    let sink = out.clone();
    let mut rt = Runtime::with_options(Options {
        output: Box::new(move |l| sink.borrow_mut().push(l.to_string())),
        ..Options::default()
    });
    let program = rt.load("two", two).unwrap();
    rt.run_main(&program).unwrap();
    assert_eq!(*out.borrow(), ["same", "p,q,p,q"]);
}

#[test]
fn file_streams() {
    let mem = Arc::new(MemFs::new());
    let access = Access::none().with_files(mem.clone());
    let body = "f := TFileStream.Create('/s.txt', fmCreate); f.WriteBuffer('one'#13#10'two', 8); f.Position := 5; l.LoadFromStream(f);
        WriteLn(l[0]); WriteLn(IntToStr(f.Size)); f.Size := 3; WriteLn(IntToStr(f.Position)); f.Free;
        f := TFileStream.Create('/s.txt', fmOpenRead or fmShareDenyNone); l.LoadFromStream(f); WriteLn(l[0]);
        try f.WriteBuffer('x', 1); except WriteLn('read only'); end;
        m := TMemoryStream.Create; m.LoadFromStream(f); m.Seek(0, soFromEnd); m.WriteBuffer('!', 1); m.SaveToFile('/m.txt');
        m.LoadFromFile('/s.txt'); WriteLn(IntToStr(m.Size));
        try f := TFileStream.Create('/none.txt', fmOpenRead); except WriteLn(ExceptionToString(ExceptionType, ExceptionParam)); end;";
    let src = format!("var l: TStringList; f: TFileStream; m: TMemoryStream;\nbegin\n  l := TStringList.Create;\n{body}\nend.\n");
    let out = run_program(access, &src);
    assert!(out.starts_with("two|8|3|one|read only|3|Exception: Cannot open file \"/none.txt\". "), "{out}");
    assert_eq!(mem.read_file("/s.txt", 0).unwrap(), b"one");
    assert_eq!(mem.read_file("/m.txt", 0).unwrap(), b"one!");

    let refused = run_program(Access::none(), "var f: TFileStream; m: TMemoryStream;\nbegin\n  try f := TFileStream.Create('x', fmCreate); except WriteLn('refused'); end;
        m := TMemoryStream.Create; try m.SaveToFile('x'); except WriteLn('refused'); end; try m.LoadFromFile('x'); except WriteLn('refused'); end;\nend.\n");
    assert_eq!(refused, "refused|refused|refused");
}
