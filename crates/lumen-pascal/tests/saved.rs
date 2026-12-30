//! States of runtimes that go on in another one.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use lumen_bind::{register_stored, NativeError, NativeResult, Stored};
use lumen_common::image::saved::Saved;
use lumen_common::native::Data;
use lumen_os::access::Access;
use lumen_os::vfs::MemFs;
use lumen_pascal::bind::{new_host, with_host};
use lumen_pascal::{Options, Runtime, Value};

#[lumen_bind::module(name = "game")]
pub mod game {
    use lumen_pascal::runtime::PasCtx;

    /// Something that a host can save.
    #[class(rename(pascal = "TChest"))]
    pub struct Chest {
        pub items: Vec<String>,
    }

    #[methods]
    impl Chest {
        #[constructor]
        fn new() -> Chest {
            Chest { items: Vec::new() }
        }

        fn put(&mut self, item: String) -> i32 {
            self.items.push(item);
            self.items.len() as i32
        }

        fn list(&self) -> String {
            self.items.join(",")
        }
    }

    /// Something that it cannot.
    #[class(rename(pascal = "TSocket"))]
    pub struct Socket {}

    #[methods]
    impl Socket {
        #[constructor]
        fn new() -> Socket {
            Socket {}
        }
    }

    /// What saving says while a script runs.
    #[op]
    pub fn try_save(cx: &mut PasCtx) -> String {
        match cx.save_state(&[]) {
            Ok(_) => "saved".into(),
            Err(e) => e.to_string(),
        }
    }
}

impl Stored for game::Chest {
    const NAME: &'static str = "pascal_saved.Chest";

    fn store(&self) -> NativeResult<Data> {
        Ok(Data::List(self.items.iter().map(|item| Data::Str(item.clone())).collect()))
    }

    fn restore(data: Data) -> NativeResult<Self> {
        let Data::List(items) = data else { return Err(NativeError::value_error("no items")) };
        let text = |item| if let Data::Str(text) = item { Ok(text) } else { Err(NativeError::value_error("no item")) };
        Ok(game::Chest { items: items.into_iter().map(text).collect::<Result<_, _>>()? })
    }
}

type Lines = Rc<RefCell<Vec<String>>>;

fn with_access(access: Access) -> (Runtime, Lines) {
    register_stored::<game::Chest>().unwrap();
    let lines: Lines = Rc::default();
    let sink = lines.clone();
    let mut rt = Runtime::with_options(Options {
        output: Box::new(move |line| sink.borrow_mut().push(line.to_string())),
        unit_loader: Some(Box::new(|name| {
            name.eq_ignore_ascii_case("Counting").then(|| {
                "unit Counting; interface var Count: Integer; function Next: Integer; implementation
                 function Next: Integer; begin Count := Count + 1; Result := Count; end;
                 begin Count := 100; end."
                    .to_string()
            })
        })),
        access,
        ..Options::default()
    });
    rt.add_module::<game::Module>().unwrap();
    (rt, lines)
}

fn runtime() -> (Runtime, Lines) {
    with_access(Access::none())
}

fn take(lines: &Lines) -> Vec<String> {
    std::mem::take(&mut *lines.borrow_mut())
}

fn call(rt: &mut Runtime, lines: &Lines, procedure: &str) -> Vec<String> {
    let program = rt.program("test").expect("the program");
    if let Err(e) = rt.call(&program, procedure, &[]) {
        panic!("{}", rt.error_text(&e));
    }
    take(lines)
}

fn started(source: &str, prepare: fn(&mut Runtime)) -> (Runtime, Lines) {
    let (mut rt, lines) = runtime();
    prepare(&mut rt);
    let program = rt.load("test", source).unwrap_or_else(|e| panic!("{e}"));
    if let Err(e) = rt.run_main(&program) {
        panic!("{}", rt.error_text(&e));
    }
    take(&lines);
    (rt, lines)
}

/// Run `source` in one runtime, save that, and call `Check` twice there and in ones that loaded the state.
#[track_caller]
fn both_after(source: &str, prepare: fn(&mut Runtime)) -> Vec<String> {
    let (mut rt, lines) = started(source, prepare);
    let state = rt.save_state(&[]).unwrap();
    let (mut other, other_lines) = runtime();
    other.restore_state(&state).unwrap();
    // What was loaded can be saved again.
    let state = other.save_state(&[]).unwrap();
    let (mut third, third_lines) = runtime();
    third.restore_state(&state).unwrap();
    let mut said = Vec::new();
    for _ in 0..2 {
        let want = call(&mut rt, &lines, "Check");
        assert_eq!(call(&mut other, &other_lines, "Check"), want);
        assert_eq!(call(&mut third, &third_lines, "Check"), want);
        said.extend(want);
    }
    said
}

#[track_caller]
fn both(source: &str) -> Vec<String> {
    both_after(source, |_| ())
}

#[test]
fn values_of_all_kinds() {
    let source = "program test;
    type
      TColor = (cRed, cGreen, cBlue);
      TInner = record N: Integer; S: string; end;
      TOuter = record Inner: TInner; List: array of Integer; Fixed: array[1..3] of Double; C: TColor; end;
    var
      i: Integer; big: Int64; b: Byte; x: Double; s, empty: string; c: Char; yes: Boolean; color: TColor;
      colors: set of TColor; letters: set of Char; none: set of Byte;
      fixed: array[0..2] of string; dyn: array of Double; grid: array of array of Integer;
      records: array[1..2] of TOuter; nothing: array of Integer;
      v1, v2, v3, v4, v5, v6: Variant;

    procedure Check;
    var k: Integer;
    begin
      WriteLn(IntToStr(i) + ' ' + IntToStr(big) + ' ' + IntToStr(b) + ' ' + FloatToStr(x));
      WriteLn(s + '|' + empty + '|' + c + ' ' + IntToStr(Ord(c)) + ' ' + IntToStr(Length(s)));
      WriteLn(IntToStr(Ord(yes)) + IntToStr(Ord(color)) + IntToStr(Ord(cBlue in colors)) + IntToStr(Ord(cGreen in colors))
        + IntToStr(Ord('q' in letters)) + IntToStr(Ord('z' in letters)) + IntToStr(Ord(7 in none)));
      WriteLn(fixed[0] + fixed[2] + ' ' + IntToStr(Length(dyn)) + ' ' + FloatToStr(dyn[1]) + ' ' + IntToStr(grid[1][2])
        + ' ' + IntToStr(Length(nothing)));
      for k := 1 to 2 do
        WriteLn(IntToStr(records[k].Inner.N) + records[k].Inner.S + ' ' + IntToStr(records[k].List[0]) + ' '
          + FloatToStr(records[k].Fixed[2]) + ' ' + IntToStr(Ord(records[k].C)));
      WriteLn(IntToStr(v1) + ' ' + v2 + ' ' + FloatToStr(v3) + ' ' + IntToStr(Ord(VarIsNull(v4)))
        + IntToStr(Ord(VarIsEmpty(v5))) + IntToStr(Ord(v6)));
      i := i + 1;
      s := s + '.';
      Include(colors, cGreen);
    end;

    begin
      i := -42; big := 9223372036854775807; b := 250; x := -1234.5; s := 'h\u{e9}llo \u{1f600}'; empty := ''; c := 'Z';
      yes := True; color := cBlue; colors := [cBlue]; letters := ['a'..'r']; none := [];
      fixed[0] := 'left'; fixed[2] := 'right';
      SetLength(dyn, 2); dyn[1] := 2.5;
      SetLength(grid, 2); SetLength(grid[1], 3); grid[1][2] := 12;
      records[1].Inner.N := 1; records[1].Inner.S := 'one'; SetLength(records[1].List, 1); records[1].List[0] := 10;
      records[1].Fixed[2] := 0.25; records[1].C := cGreen;
      records[2] := records[1]; records[2].Inner.N := 2;
      v1 := 5; v2 := 'text'; v3 := 1.5; v4 := Null; v6 := True;
    end.";
    let said = both(source);
    assert_eq!(said[0], "-42 9223372036854775807 250 -1234.5");
    assert!(said.iter().any(|line| line.starts_with("-41 ")), "{said:?}");
}

#[test]
fn what_is_shared_stays_shared_and_records_stay_copies() {
    let source = "program test;
    type
      TRec = record N: Integer; Shared: array of Integer; end;
    var
      a, b: array of Integer; r, q: TRec; s, t: array[0..1] of Integer; v: array of TRec; round: Integer;

    procedure Check;
    var copied: TRec;
    begin
      round := round + 1;
      b[0] := b[0] + 1;
      r.Shared[0] := r.Shared[0] + 10;
      q.N := q.N + 1;
      t[0] := t[0] + 1;
      copied := v[0];
      copied.N := 99;
      WriteLn(IntToStr(a[0]) + ' ' + IntToStr(q.Shared[0]) + ' ' + IntToStr(v[0].Shared[0]) + ' ' + IntToStr(r.N) + ' '
        + IntToStr(q.N) + ' ' + IntToStr(s[0]) + ' ' + IntToStr(t[0]) + ' ' + IntToStr(v[0].N));
    end;

    begin
      SetLength(a, 1); b := a;
      SetLength(r.Shared, 1); r.N := 5; q := r;
      s[0] := 1; t := s;
      SetLength(v, 1); v[0] := r;
    end.";
    // Whether the arrays in records are shared is what `both` finds the same everywhere.
    let said = both(source);
    for (line, (first, rest)) in said.iter().zip([("1 ", " 5 6 1 2 5"), ("2 ", " 5 7 1 3 5")]) {
        assert!(line.starts_with(first) && line.ends_with(rest), "{said:?}");
    }
}

#[test]
fn procedural_values_and_captured_variables() {
    let source = "program test;
    uses Counting;
    type
      TFn = function(x: Integer): Integer;
      TText = function(x: Int64): string;
    var
      f, g, again, none: TFn; host: TText; table: array[0..1] of TFn;

    function Double_(x: Integer): Integer;
    begin
      Result := x * 2;
    end;

    function MakeSum(start: Integer): TFn;
    var total: Integer;
      function Add(x: Integer): Integer;
      begin
        total := total + x;
        Result := total;
      end;
    begin
      total := start;
      Result := @Add;
    end;

    procedure Check;
    begin
      WriteLn(IntToStr(f(1)) + ' ' + IntToStr(again(1)) + ' ' + IntToStr(g(1)) + ' ' + IntToStr(table[0](21)) + ' '
        + IntToStr(table[1](1)) + ' ' + host(7) + ' ' + IntToStr(Ord(Assigned(none))) + ' ' + IntToStr(Next));
    end;

    begin
      f := MakeSum(10); again := f; g := MakeSum(1000);
      table[0] := @Double_; table[1] := g;
      host := @IntToStr;
      f(5); Next;
    end.";
    assert_eq!(both(source), ["16 17 1001 42 1002 7 0 102", "18 19 1003 42 1004 7 0 103"]);
}

#[test]
fn references_to_variables() {
    let source = "program test;
    type
      TFn = function(x: Integer): Integer;
      TRec = record N: Integer; end;
    var
      global: Integer; list: array of Integer; rec: TRec; f, h, k: TFn;

    function Adder(var target: Integer): TFn;
      function Add(x: Integer): Integer;
      begin
        target := target + x;
        Result := target;
      end;
    begin
      Result := @Add;
    end;

    procedure Check;
    begin
      WriteLn(IntToStr(f(1)) + ' ' + IntToStr(h(1)) + ' ' + IntToStr(k(1)));
      WriteLn(IntToStr(global) + ' ' + IntToStr(list[1]) + ' ' + IntToStr(rec.N));
    end;

    begin
      global := 10; SetLength(list, 2); list[1] := 20; rec.N := 30;
      f := Adder(global); h := Adder(list[1]); k := Adder(rec.N);
    end.";
    assert_eq!(both(source), ["11 21 31", "11 21 31", "12 22 32", "12 22 32"]);
}

#[test]
fn exceptions_go_on() {
    let source = "program test;
    var kind: TIFException; param: string;

    procedure Check;
    begin
      WriteLn(ExceptionParam + ' ' + IntToStr(Ord(ExceptionType)) + ' ' + IntToStr(Ord(kind)) + ' ' + param);
      try
        RaiseLastException;
      except
        WriteLn('again ' + ExceptionToString(ExceptionType, ExceptionParam));
      end;
    end;

    begin
      try
        RaiseException(erCustomError, 'boom');
      except
        kind := ExceptionType; param := ExceptionParam;
      end;
    end.";
    assert_eq!(both(source)[..2], ["boom 24 24 boom", "again boom"]);
}

#[test]
fn objects_of_the_library_and_of_the_host() {
    let source = "program test;
    var
      list, other: TStringList; memory: TMemoryStream; text: TStringStream; freed: TMemoryStream;
      chest: TChest; chests: array[0..1] of TChest; plain: TObject;

    procedure Check;
    var read: string; at: Integer;
    begin
      list.Add('b=2');
      WriteLn(list.CommaText + ' ' + list.Values['a'] + ' ' + IntToStr(list.IndexOf('a=1')));
      at := list.IndexOf('c=3');
      TStringList(list.Objects[at]).Add('more');
      WriteLn(other.CommaText + ' ' + IntToStr(Ord(list.Objects[at] = other)) + IntToStr(Ord(other.Objects[0] = list))
        + ' ' + TStringList(other.Objects[0]).CommaText);
      memory.Write('cd', 2);
      WriteLn(IntToStr(memory.Position) + ' ' + IntToStr(memory.Size));
      text.Read(read, 3);
      WriteLn(read + ' ' + text.DataString);
      try
        freed.Write('x', 1);
      except
        WriteLn(ExceptionParam);
      end;
      WriteLn(IntToStr(chest.Put('silver')) + ' ' + chests[1].List + ' ' + IntToStr(Ord(chests[0] = chest)));
      WriteLn(IntToStr(Ord(Assigned(plain))));
    end;

    begin
      list := TStringList.Create; other := TStringList.Create;
      list.Sorted := True;
      list.AddObject('c=3', other); list.Add('a=1');
      other.AddObject('back', list);
      memory := TMemoryStream.Create; memory.Write('ab', 2); memory.Position := 1;
      text := TStringStream.Create('abcdefghi'); text.Position := 2;
      freed := TMemoryStream.Create; freed.Free;
      chest := TChest.Create; chest.Put('gold');
      chests[0] := chest; chests[1] := chest;
      plain := TObject.Create;
    end.";
    let said = both(source);
    assert!(said.contains(&"2 gold,silver 1".to_string()), "{said:?}");
}

#[test]
fn random_numbers_go_on() {
    let source = "program test;
    var first: Integer;

    procedure Check;
    begin
      WriteLn(IntToStr(Random(1000000)) + ' ' + IntToStr(Random(1000000)) + ' ' + FloatToStr(Random));
    end;

    begin
      first := Random(1000);
    end.";
    let said = both(source);
    assert_ne!(said[0], said[1]);
}

#[test]
fn format_settings_and_unfinished_lines() {
    let source = "program test;
    procedure Check;
    begin
      WriteLn('line ' + FloatToStr(1.5));
    end;

    begin
      Write('half a ');
    end.";
    assert_eq!(both_after(source, |rt| rt.formats.decimal = ','), ["half a line 1,5", "line 1,5"]);
}

#[test]
fn held_values_and_programs_come_back() {
    let (mut rt, lines) = started("program test; var n: Integer; procedure Check; begin n := n + 1; WriteLn(IntToStr(n)); end; begin end.", |_| ());
    let chest = new_host(&mut rt, game::Chest { items: vec!["held".into()] }).unwrap();
    let state = rt.save_state(&[chest.clone(), Value::Int(7), Value::str("seven"), Value::Null, chest]).unwrap();
    let (mut other, other_lines) = runtime();
    let held = other.restore_state(&state).unwrap();
    assert_eq!(held.len(), 5);
    assert!(matches!(held[1], Value::Int(7)) && matches!(held[3], Value::Null));
    assert!(matches!(&held[2], Value::Str(s) if s.as_str() == "seven"));
    assert!(matches!((&held[0], &held[4]), (Value::Host(a), Value::Host(b)) if lumen_vm::heap::Gc::ptr_eq(a, b)));
    assert_eq!(with_host(&held[0], |c: &game::Chest| c.items.join(",")), Some("held".into()));

    assert_eq!(call(&mut other, &other_lines, "Check"), call(&mut rt, &lines, "Check"));
    let program = other.program("test").unwrap();
    assert!(other.has_proc(&program, "check"));
    other.unload(program);
    assert!(other.program("test").is_none());
}

#[track_caller]
fn refused(rt: &mut Runtime, held: &[Value], why: &str) {
    assert_eq!(rt.save_state(held).unwrap_err().to_string(), why);
}

const NEEDS: &str = "it is an object of the host, which needs `register_stored` or `set_permanent`";

#[test]
fn what_cannot_be_saved_is_named() {
    let (mut rt, _) = started("program test; var Here: array of TSocket; begin SetLength(Here, 2); Here[1] := TSocket.Create; end.", |_| ());
    refused(&mut rt, &[], &format!("cannot save Here[1]: {NEEDS}"));

    let source = "program test;
    type TProc = procedure;
    var F: TProc;
    procedure Make;
    var s: TSocket;
      procedure Use_;
      begin
        WriteLn(IntToStr(Ord(Assigned(s))));
      end;
    begin
      s := TSocket.Create;
      F := @Use_;
    end;
    begin
      Make;
    end.";
    let (mut rt, _) = started(source, |_| ());
    refused(&mut rt, &[], &format!("cannot save F (a variable of it): {NEEDS}"));

    let (mut rt, _) = runtime();
    let socket = new_host(&mut rt, game::Socket {}).unwrap();
    refused(&mut rt, std::slice::from_ref(&socket), &format!("cannot save held[0]: {NEEDS}"));

    let (mut rt, _) = with_access(Access::none().with_files(Arc::new(MemFs::new())));
    let program = rt.load("test", "program test; var F: TFileStream; begin F := TFileStream.Create('/f', fmCreate); end.").unwrap();
    rt.run_main(&program).unwrap();
    refused(&mut rt, &[], "cannot save F: it is a file stream, which needs `set_permanent`");
    rt.run_main(&rt.program("test").unwrap()).unwrap();
}

#[test]
fn a_script_that_runs_cannot_be_saved() {
    let (mut rt, lines) = runtime();
    let program = rt.load("test", "program test; begin WriteLn(TrySave); end.").unwrap();
    rt.run_main(&program).unwrap();
    assert_eq!(take(&lines), ["a script is running"]);
    rt.save_state(&[]).unwrap();
}

#[test]
fn what_is_permanent_is_of_the_new_runtime() {
    let source = "program test; var Socket: TSocket; procedure Check; begin WriteLn(IntToStr(Ord(Assigned(Socket)))); end; begin end.";
    let (mut rt, _) = started(source, |_| ());
    let socket = new_host(&mut rt, game::Socket {}).unwrap();
    rt.set_permanent("socket", &socket);
    let state = rt.save_state(std::slice::from_ref(&socket)).unwrap();

    let (mut other, _) = runtime();
    assert_eq!(
        other.restore_state(&state).unwrap_err().to_string(),
        "the state needs the permanent value 'socket', which this runtime does not have"
    );
    let own = new_host(&mut other, game::Socket {}).unwrap();
    other.set_permanent("socket", &own);
    let held = other.restore_state(&state).unwrap();
    assert!(matches!((&held[0], &own), (Value::Host(a), Value::Host(b)) if lumen_vm::heap::Gc::ptr_eq(a, b)));
}

#[test]
fn a_failed_load_changes_nothing() {
    let source = "program test; var c: TChest; n: Integer;
    procedure Check; begin n := n + 1; WriteLn(IntToStr(n) + c.List); end;
    begin c := TChest.Create; c.Put('x'); end.";
    let (mut saved_rt, _) = started(source, |_| ());
    let state = saved_rt.save_state(&[]).unwrap();
    let (mut rt, lines) = started("program test; var n: Integer; procedure Check; begin n := n + 1; WriteLn('kept ' + IntToStr(n)); end; begin end.", |_| ());

    let mut count = 0;
    let mut refused = |rt: &mut Runtime, state: &[u8], why: &str| {
        let e = rt.restore_state(state).unwrap_err().to_string();
        assert!(e.contains(why), "{e}");
        count += 1;
        assert_eq!(call(rt, &lines, "Check"), [format!("kept {count}")]);
    };
    refused(&mut rt, &state[..state.len() - 1], "");
    refused(&mut rt, b"", "");
    let mut damaged = state.clone();
    *damaged.last_mut().unwrap() ^= 1;
    refused(&mut rt, &damaged, "the saved state is damaged");
    let foreign = Saved { language: "luau", ..Saved::parse(&state).unwrap() }.encode().unwrap();
    refused(&mut rt, &foreign, "the state of another language");
    let whole = Saved::parse(&state).unwrap();
    let short = Saved { body: &whole.body[..whole.body.len() - 3], ..whole }.encode().unwrap();
    refused(&mut rt, &short, "");

    let mut bare = Runtime::new();
    let e = bare.restore_state(&state).unwrap_err().to_string();
    assert!(e.ends_with("which this runtime does not have"), "{e}");

    rt.restore_state(&state).unwrap();
    assert_eq!(call(&mut rt, &lines, "Check"), ["1x"]);
}
