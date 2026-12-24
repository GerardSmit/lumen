//! Which variables functions have to share, and of which the value is enough.
//!
//! A closure needs no more than the value of a variable that has its last one when the closure is created: the
//! variable stays in a register then. A frontend that walks functions in the order it writes them says here what
//! it meets: where variables get values, where closures that use them are created, and which ways the program can
//! go. A variable that can get a value after such a closure was created, or gets one from another function, has
//! to be shared.

/// A variable of one of the functions that are walked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Variable(u32);

/// A place in the walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Point(u32);

/// How a program can have come to a place: the parts of the walk it may have been through.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Way(Option<Vec<(Point, Point)>>);

impl Way {
    /// To a place that nothing leads to.
    pub const NONE: Way = Way(None);

    /// Whether anything leads there.
    pub fn is_open(&self) -> bool { self.0.is_some() }

    /// The way to a place that both lead to.
    #[must_use]
    pub fn or(self, other: Way) -> Way {
        let (a, b) = match (self.0, other.0) {
            (Some(a), Some(b)) => (a, b),
            (a, b) => return Way(a.or(b)),
        };
        if a == b { return Way(Some(a)); }
        let mut parts = [a, b].concat();
        parts.sort_unstable();
        let mut all: Vec<(Point, Point)> = Vec::with_capacity(parts.len());
        for part in parts {
            match all.last_mut() {
                Some(last) if part.0 <= last.1 => last.1 = last.1.max(part.1),
                _ => all.push(part),
            }
        }
        Way(Some(all))
    }

    fn has(&self, at: Point) -> bool { self.0.iter().flatten().any(|&(from, to)| (from..to).contains(&at)) }
}

struct Known {
    /// How many functions are around it, its own included.
    depth: usize,
    /// Where closures that use it are created.
    used: Vec<Point>,
    /// Closures created before this use another one ([`Sharing::renew`]).
    from: Point,
    /// The number of the last value it got.
    given: u32,
    shared: bool,
}

/// Where a loop starts ([`Sharing::round`]).
pub struct Round { at: Point, given: u32, own: Variable }

pub struct Sharing {
    variables: Vec<Known>,
    /// The variables that closures use, in the order those are created.
    created: Vec<Variable>,
    /// The way to `since`, which leads on to the current place.
    before: Way,
    since: Point,
    /// How many values variables got.
    given: u32,
    /// The functions that are walked: the way to where each is created, and where its own walk starts.
    functions: Vec<(Way, Point, Point)>,
}

impl Default for Sharing {
    fn default() -> Sharing {
        let start = Point(0);
        Sharing { variables: vec![], created: vec![], before: Way(Some(vec![])), since: start, given: 0, functions: vec![] }
    }
}

impl Sharing {
    /// A new variable of the function that is walked.
    pub fn variable(&mut self) -> Variable {
        let known = Known { depth: self.functions.len(), used: vec![], from: self.point(), given: 0, shared: false };
        self.variables.push(known);
        Variable(self.variables.len() as u32 - 1)
    }

    /// The variable that is made next.
    pub fn next(&self) -> Variable { Variable(self.variables.len() as u32) }

    /// Whether closures have to share `v` itself.
    pub fn is_shared(&self, v: Variable) -> bool { self.variables[v.0 as usize].shared }

    /// Closures have to share `v`, whatever else is known.
    pub fn share(&mut self, v: Variable) { self.variables[v.0 as usize].shared = true; }

    /// Walk a function that is created here, up to [`leave`](Self::leave).
    pub fn enter(&mut self) {
        let here = self.point();
        let before = std::mem::replace(&mut self.before, Way(Some(vec![])));
        self.functions.push((before, std::mem::replace(&mut self.since, here), here));
    }

    /// The end of the function that is walked. What it uses, the closure of it that is created here does.
    pub fn leave(&mut self) {
        if let Some((before, since, _)) = self.functions.pop() { (self.before, self.since) = (before, since); }
    }

    /// The function that is walked uses `v`, a variable around it, or a closure that is created here does.
    pub fn uses(&mut self, v: Variable) {
        let here = self.point();
        let known = &mut self.variables[v.0 as usize];
        let start = self.functions.last().map(|f| f.2).filter(|_| known.depth < self.functions.len());
        if known.used.last().is_some_and(|&last| start.is_some_and(|start| last >= start)) { return; }
        known.used.push(here);
        self.created.push(v);
    }

    /// `v` gets a value here.
    pub fn given(&mut self, v: Variable) {
        self.given += 1;
        let known = &self.variables[v.0 as usize];
        let inside = known.depth < self.functions.len();
        let shared = known.shared || inside || known.used.iter().rev().take_while(|&&at| at >= known.from).any(|&at| self.passed(at));
        let known = &mut self.variables[v.0 as usize];
        (known.given, known.shared) = (self.given, shared);
    }

    /// From here on `v` is another variable, with the value that it has.
    pub fn renew(&mut self, v: Variable) { self.variables[v.0 as usize].from = self.point(); }

    /// This place.
    pub fn point(&self) -> Point { Point(self.created.len() as u32) }

    fn passed(&self, at: Point) -> bool { self.before.is_open() && (at >= self.since || self.before.has(at)) }

    /// The way to here.
    pub fn way(&self) -> Way {
        if self.before.is_open() { self.before.clone().or(self.all_since(self.since)) } else { Way::NONE }
    }

    /// The way through everything since `start`.
    pub fn all_since(&self, start: Point) -> Way {
        let here = self.point();
        Way(Some(if start < here { vec![(start, here)] } else { vec![] }))
    }

    /// `way` leads to here, and nothing else does.
    pub fn go_on(&mut self, way: Way) { (self.before, self.since) = (way, self.point()); }

    /// Nothing leads on from here.
    pub fn stop(&mut self) { self.go_on(Way::NONE); }

    /// A loop starts here, whose rounds have variables of their own from `own` on.
    pub fn round(&self, own: Variable) -> Round { Round { at: self.point(), given: self.given, own } }

    /// The loop that starts at `start` goes on from here with another round.
    pub fn again(&mut self, start: &Round) {
        for at in start.at.0..self.point().0 {
            let v = self.created[at as usize];
            if v >= start.own || !self.passed(Point(at)) { continue; }
            let known = &mut self.variables[v.0 as usize];
            known.shared |= Point(at) >= known.from && known.given > start.given;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a walk that ends says of its one variable.
    fn shares(walk: impl FnOnce(&mut Sharing, Variable)) -> bool {
        let mut s = Sharing::default();
        s.enter();
        let v = s.variable();
        walk(&mut s, v);
        s.leave();
        s.is_shared(v)
    }

    fn closure(s: &mut Sharing, v: Variable) {
        s.enter();
        s.uses(v);
        s.stop();
        s.leave();
    }

    #[test]
    fn values_before_and_after_a_closure() {
        assert!(!shares(|s, v| { s.given(v); s.given(v); closure(s, v); }));
        assert!(shares(|s, v| { s.given(v); closure(s, v); s.given(v); }));
        // Another function gives it one.
        assert!(shares(|s, v| { s.enter(); s.given(v); s.leave(); }));
        // One in between creates the closure.
        assert!(shares(|s, v| { s.enter(); closure(s, v); s.leave(); s.given(v); }));
    }

    #[test]
    fn ways_that_part() {
        // if c { closure } else { v = .. }
        let parted = |stops: bool, after: bool| shares(|s, v| {
            s.given(v);
            let before = s.way();
            closure(s, v);
            if stops { s.stop(); }
            let one = s.way();
            s.go_on(before);
            s.given(v);
            let way = s.way().or(one);
            s.go_on(way);
            if after { s.given(v); }
        });
        assert!(!parted(false, false) && !parted(true, false) && !parted(true, true));
        assert!(parted(false, true));
        // Nothing gives it a value where nothing leads to.
        assert!(!shares(|s, v| { closure(s, v); s.stop(); s.given(v); }));
    }

    #[test]
    fn rounds_of_a_loop() {
        // loop { v = ..; closure; (return) }
        let looped = |stops: bool| shares(|s, v| {
            let start = s.round(s.next());
            s.given(v);
            closure(s, v);
            if stops { s.stop(); }
            s.again(&start);
        });
        assert!(looped(false));
        assert!(!looped(true));
        // It has its value before the loop.
        assert!(!shares(|s, v| {
            s.given(v);
            let start = s.round(s.next());
            closure(s, v);
            s.again(&start);
        }));
    }

    #[test]
    fn variables_of_a_round() {
        let mut s = Sharing::default();
        let start = s.round(s.next());
        let own = s.variable();
        s.given(own);
        closure(&mut s, own);
        s.again(&start);
        assert!(!s.is_shared(own));

        // for (let i = ..; ; i = ..) { closure }
        let handed_on = |inside: bool| shares(|s, i| {
            s.given(i);
            s.renew(i);
            let start = s.round(s.next());
            closure(s, i);
            if inside { s.given(i); }
            s.renew(i);
            s.given(i);
            s.again(&start);
        });
        assert!(!handed_on(false));
        assert!(handed_on(true));
    }

    #[test]
    fn everything_since_a_place() {
        // try { closure; return } catch { v = .. }
        assert!(shares(|s, v| {
            s.given(v);
            let (before, start) = (s.way(), s.point());
            closure(s, v);
            s.stop();
            let way = before.or(s.all_since(start));
            s.go_on(way);
            s.given(v);
        }));
    }

    #[test]
    fn joined_ways() {
        let way = |parts: &[(u32, u32)]| Way(Some(parts.iter().map(|p| (Point(p.0), Point(p.1))).collect()));
        assert_eq!(way(&[(0, 2), (5, 6)]).or(way(&[(2, 3), (7, 9)])), way(&[(0, 3), (5, 6), (7, 9)]));
        assert_eq!(Way::NONE.or(way(&[(1, 2)])), way(&[(1, 2)]));
        assert_eq!(way(&[]).or(Way::NONE), way(&[]));
        assert!(!Way::NONE.or(Way::NONE).is_open());
    }
}
