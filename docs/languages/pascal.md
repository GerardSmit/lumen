# Pascal Script (`crates/lumen-pascal`)

The language of RemObjects Pascal Script, in the form embedders use it: small programs and units
that run inside a host application and react to the host's events. Scripts compile to the shared
register bytecode (`lumen_vm::bytecode`), run on the shared loop and JIT through `impl Lang for
Runtime`, and keep their strings, arrays and records on the shared heap. The host side is a
statically typed `lumen-bind` host (`"pascal"`), so one binding declaration serves JS, Python,
Luau, GDScript and Pascal Script.

Run a script with `lumen-cli script.pas` (or `--lang pascal`), or
`lumen-pascal script.pas`:

```
lumen-pascal [--timeout=MS] [--check] script.pas [Procedure [args..]]
```

It compiles the file, runs the main block, then calls `Procedure` with the remaining arguments
(strings, or integers, floats and booleans where the procedure's signature asks for them).
`--check` only compiles. Units named by `uses` are read from `Name.pas` next to the script (the file
name is matched without case). A UTF-8 byte order mark is skipped; a file that is not valid UTF-8 is
read as Windows-1252. Compile errors print `file(line:col): message`; an uncaught exception prints
`[procedure] (line:col): text`. Exit status: 0, 1 (error), 2 (usage), 124 (`--timeout`). The
output of `WriteLn` goes to standard output. `lumen-cli compile script.pas --backend llvm` compiles
ahead of time (see [llvm.md](../llvm.md)).

## The language

- Programs (`program Name;` is optional) and units (`unit`, `interface` / `implementation`,
  `initialization` / `finalization`). Names compare without case.
- Types: `Boolean`, `Byte`, `ShortInt`, `Word`, `SmallInt`, `Integer`/`LongInt` (32 bits),
  `Cardinal`/`LongWord`, `Int64`, `UInt64`, `Single`, `Double`, `Extended`, `Real`, `Currency`,
  `TDateTime`, `Char`/`WideChar`, `String`/`AnsiString`/`WideString`/`UnicodeString`, `Variant`,
  enumerations (also with explicit values), sets (`set of` an enumeration, `Char`, `Byte` or
  `Boolean`), records, static arrays (any bounds, several dimensions), dynamic arrays,
  `array of const`, procedure types (`procedure`/`function`, also `of object`) and host classes.
- Statements: assignment, `if`, `case` (values, ranges, `else`), `for` (`to`, `downto`), `while`,
  `repeat`, `with`, `break`, `continue`, `exit` / `exit(value)`, `goto` and `label`,
  `try .. except`, `try .. finally` and the combined `try .. except .. finally .. end`.
- Procedures and functions: `var`, `out`, `const` and value parameters, untyped parameters, nested
  procedures (they see the variables of the procedures around them), recursion, `forward`
  declarations, `Result`, procedure variables (`@Name`, called as `f(x)`).
- Integers wrap at the width of their type: `Byte` 255 + 1 is 0, `Integer` 2147483647 + 1 is
  -2147483648. The dialect divides two integers with `/` as integers (`7 / 2` is 3); `div` and
  `mod` truncate toward zero (`-7 div 2 = -3`, `-7 mod 2 = -1`).
- `for` evaluates its bounds once; after a normal `for` loop the variable is one past the end.
- Strings are indexed from 1 by UTF-16 unit, as in Delphi: `s[1] := 'x'`, `Copy`, `Pos`, `Delete`
  and `Insert` count units, so a character outside the BMP takes two. Strings are stored as UTF-8.
- Records and static arrays are copied on assignment and when passed by value. Dynamic arrays are
  shared on assignment; `SetLength` makes a new array holding the old items.
- `var` and `out` arguments may be locals, globals, array elements, record fields, or `var`
  parameters passed on.
- Exceptions: `try`, `RaiseException(Error, Param)`, `ExceptionType`, `ExceptionParam`,
  `ExceptionToString(Error, Param)`. The error kinds are the enumeration `TIFException`
  (`erDivideByZero`, `erOutOfRange`, `erTypeMismatch`, `erNullVariantError`, `erCustomError`, ...).
  `exit`, `break` and `continue` run the `finally` parts they leave.
- Variants: numbers promote, numeric strings convert in arithmetic with a number, `Null` in
  arithmetic gives `Null`, converting `Null` to a string raises `erNullVariantError`.

## Differences from the original

- Units named by `uses` are compiled from source: the embedder's `Options::unit_loader` (the
  command line reads `Name.pas`) supplies the text. There is no loading of compiled bytecode.
- Directives: `{$DEFINE}`, `{$UNDEF}`, `{$IFDEF}`, `{$IFNDEF}`, `{$ELSE}`, `{$ENDIF}` and `{$I file}`
  (also as `(*$..*)`). `Options::defines` gives the symbols defined at the start and
  `Options::include_loader` the text of include files (the command line reads them next to the
  script). `{$IF}` is refused; other switches have no effect.
- No class declarations in scripts (`type TFoo = class`): classes come from the host only.
- No DLL imports (`external`): a heading with `external` is refused.
- `Extended` is a 64-bit float, the same as `Double`.
- `and` and `or` on Booleans short-circuit. (The original evaluates both sides unless a compiler
  option is set; do not rely on either side effect.)

## Embedding

The host declares what scripts can call, compiles a script, runs its main block and fires events.
`Runtime` is one interpreter: it owns the declarations, the loaded programs' globals and the
output. A runtime is not `Send`; use one per thread.

### Declarations

A host module is an ordinary `lumen_bind` module; every `#[op]`, `#[class]`, `#[constant]`,
`#[enumeration]` and `#[record]` in it becomes visible to scripts. Names are derived
(`clamp_volume` is `ClampVolume`); `rename(pascal = "..")` sets a Pascal name. An enumeration's
`prefix` is put before each value (`mtSong`), a record becomes a Pascal record, `&mut Var<T>`
and `&mut Out<T>` become `var` and `out` parameters, `#[index_getter(default)]` makes the class's
default indexed property (`List[1]`, indices count from 1), and constructors are called as
`ClassName.Create(..)`.

```rust
#[lumen_bind::module(name = "player")]
pub mod player {
    use super::*;

    #[constant(name = "MaxVolume")]
    const MAX_VOLUME: i32 = 100;

    #[enumeration(prefix = "mt", rename(pascal = "TMediaKind"))]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum MediaKind {
        Song,
        Jingle,
        Spot,
    }

    #[record(rename(pascal = "TCue"))]
    #[derive(Clone, Debug, Default)]
    pub struct Cue {
        pub position: f64,
        pub caption: String,
    }

    #[class(rename(pascal = "IPlaylist"))]
    pub struct Playlist {
        names: Vec<String>,
    }

    #[methods]
    impl Playlist {
        #[constructor]
        fn new() -> Playlist {
            Playlist { names: Vec::new() }
        }

        fn add(&mut self, name: String) {
            self.names.push(name);
        }

        #[getter]
        fn count(&self) -> i32 {
            self.names.len() as i32
        }

        #[index_getter(default)]
        fn items(&self, at: Index) -> NativeResult<String> {
            let i = at.resolve(self.names.len());
            usize::try_from(i)
                .ok()
                .and_then(|i| self.names.get(i))
                .cloned()
                .ok_or_else(|| NativeError::value_error(format!("no entry {}", at.0 + 1)))
        }
    }

    #[op]
    pub fn clamp_volume(volume: &mut Var<i32>) -> bool {
        let over = **volume > MAX_VOLUME;
        if over {
            **volume = MAX_VOLUME;
        }
        over
    }
}
```

The complete module, with `ITrack` and the indexed setter, is in `crates/lumen-pascal/tests/embed.rs`.
A native error becomes the script exception `erCustomError` whose parameter is the message.
Natives that take a `&mut PasCtx` parameter get the runtime (for example to create host objects
with `lumen_pascal::bind::new_host`).

### Events

An event is a script procedure with a fixed heading. Declaring it makes the compiler refuse a
procedure of that name with another signature; firing it calls the script's procedure when there
is one.

```rust
let mut rt = Runtime::with_options(Options { output: Box::new(|line| println!("{line}")), ..Options::default() });
rt.add_module::<player::Module>().unwrap();
rt.declare_event("procedure OnTrackStart(Index: Integer; Track: ITrack)").unwrap();
rt.declare_event("procedure OnVolume(var Volume: Integer)").unwrap();

let program = rt.load("station", SOURCE).unwrap();
rt.run_main(&program).unwrap();

let track = new_host(&mut rt, player::Track::sample()).unwrap();
rt.fire(&program, "OnTrackStart", (1, track)).unwrap();
```

`fire` returns `Ok(None)` when the script has no such procedure. A `var` or `out` parameter comes
back in the outcome:

```rust
let outcome = rt.fire(&program, "OnVolume", (150,)).unwrap().unwrap();
assert!(matches!(outcome.vars[0].1, Value::Int(99)));
```

`Outcome::ret` is the result of a function, `Outcome::vars` the final values of the `var` and `out`
arguments as `(argument index, value)`. `Runtime::call(&program, name, &args)` calls a procedure
by name with `Value`s; a missing procedure is an `erCouldNotCallProc` error.

### Globals, several programs, unloading

The global variables of a program live as long as the program: they keep their values between events.
Several programs can be loaded into one runtime; each has its own globals even when they declare the
same names. `rt.unload(program)` releases the globals of one program.

```rust
let a = rt.load("a", &counter_script("a")).unwrap();
let b = rt.load("b", &counter_script("b")).unwrap();
rt.run_main(&a).unwrap();
rt.run_main(&b).unwrap();
rt.fire(&a, "OnTick", (1,)).unwrap();
rt.fire(&b, "OnTick", (10,)).unwrap();
rt.unload(a);
```

### Errors and limits

`rt.load` returns a `CompileError` (`pos.line`, `pos.col`, `message`; `Display` prints
`(line:col): message`). A failed `run_main`, `call` or `fire` is an error value; `rt.error_text(&e)`
renders it as `[procedure] (line:col): text`.

`rt.set_interrupt(handle)` takes a `lumen_common::limits::InterruptHandle`; raising it from any
thread ends the running script at its next loop iteration or call, with an error no `try` can catch
(`rt.interrupted()` tells it apart). Calls nest at most 2000 deep, then the script fails with
`erOutOfStackRange`.

```rust
let handle = InterruptHandle::new();
rt.set_interrupt(handle.clone());
std::thread::spawn(move || {
    std::thread::sleep(Duration::from_millis(50));
    handle.interrupt();
});
assert!(rt.call(&program, "Run", &[]).is_err());
assert!(rt.interrupted());
```

### Saved states

`Runtime::save_state` and `restore_state` ([embedding.md](../embedding.md#saving-the-state-of-a-runtime); `src/saved.rs`) take the
loaded programs with their globals, all objects, and the random generator to another process. Programs do not have to be
compiled again: `rt.program(name)` gives the one that was loaded by that name. A file stream cannot be saved.

## Standard functions

Always available, without a `uses` clause. The compiler expands `Length`, `SetLength`, `Low`,
`High`, `Inc`, `Dec`, `Ord`, `Chr`, `Succ`, `Pred`, `Include`, `Exclude`, `SizeOf`, `Assigned`,
`Copy`, `Break` and `Continue` itself.

- Output: `Write`, `WriteLn`.
- Exceptions: `RaiseException`, `RaiseLastException`, `ExceptionType`, `ExceptionParam`,
  `ExceptionProc`, `ExceptionPos`, `ExceptionToString`.
- Numbers: `IntToStr`, `UIntToStr`, `Int64ToStr`, `UInt64ToStr`, `StrToInt`, `StrToIntDef`,
  `StrToInt64`, `StrToInt64Def`, `StrToUInt64`, `StrToUInt64Def`, `IntToHex`, `FloatToStr`,
  `StrToFloat`, `StrToFloatDef`, `Sin`, `Cos`, `Tan`, `ArcTan`, `ArcSin`, `ArcCos`, `ArcTan2`,
  `Exp`, `Ln`, `Log10`, `Log2`, `LogN`, `Power`, `IntPower`, `Sqrt`, `Sqr`, `Round`, `Trunc`,
  `Int`, `Frac`, `Ceil`, `Floor`, `Pi`, `Abs`, `Max`, `Min`, `Random`, `Randomize`, `Odd`,
  `Hi`, `Lo`.
- Strings: `Pos`, `PosEx`, `Delete`, `Insert`, `UpperCase`, `LowerCase`, `AnsiUpperCase`,
  `AnsiLowerCase`, `Trim`, `TrimLeft`, `TrimRight`, `PadL`, `PadR`, `PadZ`, `Replicate`,
  `StringOfChar`, `StringReplace`, `CompareStr`, `CompareText`, `SameText`, `AnsiCompareStr`,
  `AnsiCompareText`, `QuotedStr`, `LastDelimiter`, `ReverseString`, `DupeString`, `ContainsText`,
  `StartsText`, `EndsText`, `LeftStr`, `RightStr`, `MidStr`, `BoolToStr`, `StrToBool`,
  `StrToBoolDef`.
- Formatting: `Format` (`%d %u %s %f %e %g %n %m %x`, width, precision, `-`, `0`),
  `FormatFloat`, `FormatDateTime`.
- Dates and times: `Now`, `Date`, `Time`, `EncodeDate`, `EncodeTime`, `EncodeDateTime`,
  `TryEncodeDate`, `TryEncodeTime`, `DecodeDate`, `DecodeTime`, `DateToStr`, `TimeToStr`,
  `DateTimeToStr`, `StrToDate`, `StrToTime`, `StrToDateTime`, `DayOfWeek`, `YearOf` to `SecondOf`,
  `DateOf`, `TimeOf`, `IncMonth`, `IncDay` to `IncMilliSecond`, `DaysBetween` to `SecondsBetween`,
  `IsLeapYear`, `DateTimeToUnix`, `UnixToDateTime`.
- Classes: `TObject`, which every class extends, and the lists `TStrings` and `TStringList` (`Add`, `AddStrings`, `Insert`,
  `Delete`, `Move`, `Sort`, `Find`, `IndexOf`, `Assign`, `Count`, `Strings`, `Text`, `CommaText`, `DelimitedText`, `Names`,
  `Values`, `LoadFromFile`, `SaveToFile`, `LoadFromStream`, `SaveToStream`, ...). Each string can have an object:
  `AddObject`, `InsertObject`, `IndexOfObject`, `Objects`. The object moves, sorts and goes away with its string.
- Streams: `TStream` (`Read`, `Write`, `ReadBuffer`, `WriteBuffer`, `Seek`, `CopyFrom`, `Position`, `Size`),
  `TMemoryStream`, `TStringStream` and `TFileStream`, with the `fm...` and `soFrom...` constants. In `Read` and `Write` a
  `String` has one character for each byte; `TStringStream` and the lists read and write text as UTF-8. The `fmShare...`
  modes have no effect.
- Everything here that opens a file uses `Options::access`; see [security.md](../security.md). Programs compiled ahead of
  time have the string lists without the file, stream and object members. The compiler names each member that is missing.
- Variants: `VarIsNull`, `VarIsEmpty`, `VarType`, `VarToStr`, `VarToStrDef`, `VarArrayGet`, `VarArraySet`, `Null`,
  `Unassigned`.
- Other: `Sleep`.

Constants: `True`, `False`, `Null`, and the values of `TIFException`.
