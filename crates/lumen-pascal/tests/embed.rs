//! The embedding guide of `docs/languages/pascal.md`, as tested code: a host module with an
//! enumeration, a record, classes, a `var` parameter and an indexed property; events fired into
//! scripts that keep their globals between calls.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use lumen_bind::{Index, NativeError, NativeResult, Var};
use lumen_common::limits::InterruptHandle;
use lumen_pascal::bind::new_host;
use lumen_pascal::{Options, Runtime, Value};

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

    #[class(rename(pascal = "ITrack"))]
    pub struct Track {
        title: String,
        kind: MediaKind,
        cues: Vec<Cue>,
    }

    impl Track {
        pub fn sample() -> Track {
            Track {
                title: "Dawn Chorus".into(),
                kind: MediaKind::Song,
                cues: vec![
                    Cue { position: 1.5, caption: "intro".into() },
                    Cue { position: 42.0, caption: "chorus".into() },
                ],
            }
        }
    }

    #[methods]
    impl Track {
        #[constructor]
        fn new(title: String, kind: MediaKind) -> Track {
            Track { title, kind, cues: Vec::new() }
        }

        #[getter]
        fn title(&self) -> String {
            self.title.clone()
        }

        #[setter]
        fn set_title(&mut self, title: String) {
            self.title = title;
        }

        #[getter]
        fn kind(&self) -> MediaKind {
            self.kind
        }

        #[getter]
        fn cue_count(&self) -> i32 {
            self.cues.len() as i32
        }

        fn add_cue(&mut self, cue: Cue) {
            self.cues.push(cue);
        }

        fn cue(&self, at: Index) -> NativeResult<Cue> {
            let i = at.resolve(self.cues.len());
            usize::try_from(i)
                .ok()
                .and_then(|i| self.cues.get(i))
                .cloned()
                .ok_or_else(|| NativeError::value_error(format!("no cue {}", at.0 + 1)))
        }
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

        #[index_setter]
        fn set_items(&mut self, at: Index, value: String) -> NativeResult<()> {
            let i = at.resolve(self.names.len());
            match usize::try_from(i).ok().and_then(|i| self.names.get_mut(i)) {
                Some(slot) => {
                    *slot = value;
                    Ok(())
                }
                None => Err(NativeError::value_error(format!("no entry {}", at.0 + 1))),
            }
        }
    }

    #[op]
    pub fn describe(track: &Track) -> String {
        format!("{} ({:?})", track.title, track.kind)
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

type Lines = Rc<RefCell<Vec<String>>>;

fn runtime() -> (Runtime, Lines) {
    let lines: Lines = Rc::default();
    let sink = lines.clone();
    let mut rt = Runtime::with_options(Options {
        output: Box::new(move |line| sink.borrow_mut().push(line.to_string())),
        ..Options::default()
    });
    rt.add_module::<player::Module>().unwrap();
    rt.declare_event("procedure OnTrackStart(Index: Integer; Track: ITrack)").unwrap();
    rt.declare_event("procedure OnVolume(var Volume: Integer)").unwrap();
    rt.declare_event("procedure OnReport").unwrap();
    rt.declare_event("procedure OnTick(Step: Integer)").unwrap();
    (rt, lines)
}

fn take(lines: &Lines) -> Vec<String> {
    std::mem::take(&mut *lines.borrow_mut())
}

const STATION: &str = "program Station;

var
  Played: Integer;
  Names: IPlaylist;

procedure OnTrackStart(Index: Integer; Track: ITrack);
var
  c: TCue;
begin
  Played := Played + 1;
  WriteLn('start ' + IntToStr(Index) + ' ' + Track.Title + ' kind=' + IntToStr(Ord(Track.Kind)) + ' cues=' + IntToStr(Track.CueCount));
  c := Track.Cue(2);
  WriteLn('cue ' + c.Caption + ' at ' + FloatToStr(c.Position));
  if Track.Kind = mtSong then
    WriteLn('a song');
  Track.Title := Track.Title + '!';
  WriteLn(Describe(Track));
end;

procedure OnVolume(var Volume: Integer);
begin
  if ClampVolume(Volume) then
    Volume := Volume - 1;
end;

procedure OnReport;
begin
  WriteLn('played ' + IntToStr(Played) + ' of max ' + IntToStr(MaxVolume));
end;

begin
  Played := 0;
  Names := IPlaylist.Create;
  Names.Add('Morning');
  Names.Add('Noon');
  Names[2] := 'Afternoon';
  WriteLn(Names[1] + ',' + Names.Items[2] + ' ' + IntToStr(Names.Count));
  try
    WriteLn(Names[5]);
  except
    WriteLn('error: ' + ExceptionParam);
  end;
end.
";

#[test]
fn events_with_classes_records_and_enumerations() {
    let (mut rt, lines) = runtime();
    let program = rt.load("station", STATION).unwrap();
    rt.run_main(&program).unwrap();
    assert_eq!(take(&lines), ["Morning,Afternoon 2", "error: no entry 5"]);

    for index in 1..=2 {
        let track = new_host(&mut rt, player::Track::sample()).unwrap();
        let fired = rt.fire(&program, "OnTrackStart", (index, track)).unwrap();
        assert!(fired.is_some());
    }
    assert_eq!(
        take(&lines),
        [
            "start 1 Dawn Chorus kind=0 cues=2",
            "cue chorus at 42",
            "a song",
            "Dawn Chorus! (Song)",
            "start 2 Dawn Chorus kind=0 cues=2",
            "cue chorus at 42",
            "a song",
            "Dawn Chorus! (Song)",
        ]
    );
}

#[test]
fn globals_survive_between_events() {
    let (mut rt, lines) = runtime();
    let program = rt.load("station", STATION).unwrap();
    rt.run_main(&program).unwrap();
    take(&lines);
    rt.fire(&program, "OnReport", ()).unwrap();
    for index in 1..=3 {
        let track = new_host(&mut rt, player::Track::sample()).unwrap();
        rt.fire(&program, "OnTrackStart", (index, track)).unwrap();
    }
    take(&lines);
    rt.fire(&program, "OnReport", ()).unwrap();
    assert_eq!(take(&lines), ["played 3 of max 100"]);
}

#[test]
fn a_var_parameter_comes_back_in_the_outcome() {
    let (mut rt, _) = runtime();
    let program = rt.load("station", STATION).unwrap();
    rt.run_main(&program).unwrap();

    let outcome = rt.fire(&program, "OnVolume", (150,)).unwrap().unwrap();
    assert_eq!(outcome.vars.len(), 1);
    assert_eq!(outcome.vars[0].0, 0);
    assert!(matches!(outcome.vars[0].1, Value::Int(99)), "{:?}", outcome.vars[0].1);

    let outcome = rt.fire(&program, "OnVolume", (40,)).unwrap().unwrap();
    assert!(matches!(outcome.vars[0].1, Value::Int(40)), "{:?}", outcome.vars[0].1);
}

#[test]
fn typed_call_keeps_var_parameters_separate_from_scalar_arguments() {
    let (mut rt, _) = runtime();
    let src = "program Actor;
function Move(var X: Integer; Delta: Integer): Integer;
begin
  X := X + Delta;
  Result := X * 2;
end;
begin
end.";
    let program = rt.load("actor", src).unwrap();
    rt.run_main(&program).unwrap();
    let result = rt.call(&program, "Move", &[Value::Int(40), Value::Int(2)]).unwrap();
    assert!(matches!(result.ret, Value::Int(84)));
    assert!(matches!(result.vars.as_slice(), [(0, Value::Int(42))]));
}

#[test]
fn an_event_the_script_does_not_have_is_skipped() {
    let (mut rt, _) = runtime();
    let program = rt.load("empty", "program Empty;\nbegin\nend.\n").unwrap();
    rt.run_main(&program).unwrap();
    assert!(!rt.has_proc(&program, "OnTick"));
    assert!(rt.fire(&program, "OnTick", (1,)).unwrap().is_none());
}

fn counter_script(tag: &str) -> String {
    format!(
        "program Counter;\nvar\n  Count: Integer;\n\nprocedure OnTick(Step: Integer);\nbegin\n  Count := Count + Step;\n  WriteLn('{tag} ' + IntToStr(Count));\nend;\n\nbegin\n  Count := 0;\nend.\n"
    )
}

#[test]
fn two_programs_keep_their_own_globals() {
    let (mut rt, lines) = runtime();
    let a = rt.load("a", &counter_script("a")).unwrap();
    let b = rt.load("b", &counter_script("b")).unwrap();
    rt.run_main(&a).unwrap();
    rt.run_main(&b).unwrap();
    rt.fire(&a, "OnTick", (1,)).unwrap();
    rt.fire(&b, "OnTick", (10,)).unwrap();
    rt.fire(&a, "OnTick", (1,)).unwrap();
    rt.fire(&b, "OnTick", (10,)).unwrap();
    assert_eq!(take(&lines), ["a 1", "b 10", "a 2", "b 20"]);
}

#[test]
fn unloading_releases_the_globals_of_one_program() {
    let (mut rt, lines) = runtime();
    let a = rt.load("a", &counter_script("a")).unwrap();
    let b = rt.load("b", &counter_script("b")).unwrap();
    rt.run_main(&a).unwrap();
    rt.run_main(&b).unwrap();
    rt.fire(&a, "OnTick", (5,)).unwrap();
    rt.fire(&b, "OnTick", (7,)).unwrap();
    take(&lines);

    let (first, count) = (a.first_global as usize, a.globals as usize);
    assert!(count > 0);
    rt.unload(a);
    assert!(rt.globals[first..first + count].iter().all(|v| matches!(v, Value::Nil)));

    rt.fire(&b, "OnTick", (1,)).unwrap();
    assert_eq!(take(&lines), ["b 8"]);
}

#[test]
fn an_endless_loop_is_interrupted() {
    let (mut rt, _) = runtime();
    let src = "program Spin;\nprocedure Run;\nvar\n  i: Integer;\nbegin\n  i := 0;\n  while True do\n    i := i + 1;\nend;\nbegin\nend.\n";
    let program = rt.load("spin", src).unwrap();
    rt.run_main(&program).unwrap();

    let handle = InterruptHandle::new();
    rt.set_interrupt(handle.clone());
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        handle.interrupt();
    });
    let e = rt.call(&program, "Run", &[]).expect_err("the loop ends with an error");
    stopper.join().unwrap();
    assert!(rt.interrupted());
    assert!(rt.error_text(&e).contains("interrupted"), "{}", rt.error_text(&e));
}

#[test]
fn an_interrupt_is_not_caught_by_the_script() {
    let (mut rt, lines) = runtime();
    let src = "program Spin;\nprocedure Run;\nbegin\n  try\n    while True do\n      Sleep(1);\n  except\n    WriteLn('caught');\n  end;\nend;\nbegin\nend.\n";
    let program = rt.load("spin", src).unwrap();
    let handle = InterruptHandle::new();
    rt.set_interrupt(handle.clone());
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        handle.interrupt();
    });
    assert!(rt.call(&program, "Run", &[]).is_err());
    stopper.join().unwrap();
    assert!(take(&lines).is_empty());
}

#[test]
fn a_script_error_in_an_event_reaches_the_host() {
    let (mut rt, _) = runtime();
    let src = "program Bad;\nprocedure OnReport;\nvar\n  z: Integer;\nbegin\n  z := 0;\n  z := 1 div z;\nend;\nbegin\nend.\n";
    let program = rt.load("bad", src).unwrap();
    let e = rt.fire(&program, "OnReport", ()).expect_err("the event fails");
    let text = rt.error_text(&e);
    assert!(text.starts_with("[OnReport] (7:"), "{text}");
    assert!(text.contains("divide by Zero"), "{text}");
}
