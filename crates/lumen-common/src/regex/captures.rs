//! Capture spans of a successful match.

use super::runner::Places;
use alloc::boxed::Box;

const INLINE_CAPTURES: usize = 4;

/// Capture spans as `(start, end)` element indices, group 0 first; `None` for an unset group.
pub struct Captures {
    spans: Spans,
    last: Option<usize>,
}

enum Spans {
    Inline {
        len: u8,
        spans: [Option<(usize, usize)>; INLINE_CAPTURES],
    },
    Heap(Box<[Option<(usize, usize)>]>),
}

impl Captures {
    /// The capture group that closed last along the successful path (Python's `lastindex`),
    /// recorded by the Python dialect only.
    pub fn last_group(&self) -> Option<usize> {
        self.last
    }

    pub(super) fn of(places: &Places) -> Self {
        let len = places.groups() + 1;
        let spans = if len <= INLINE_CAPTURES {
            let mut spans = [None; INLINE_CAPTURES];
            for (g, s) in spans[..len].iter_mut().enumerate() {
                *s = places.get(g);
            }
            Spans::Inline { len: len as u8, spans }
        } else {
            Spans::Heap((0..len).map(|g| places.get(g)).collect())
        };
        Captures { spans, last: places.last_group() }
    }
}

impl core::ops::Deref for Captures {
    type Target = [Option<(usize, usize)>];
    fn deref(&self) -> &Self::Target {
        match &self.spans {
            Spans::Inline { len, spans } => &spans[..*len as usize],
            Spans::Heap(spans) => spans,
        }
    }
}

impl AsRef<[Option<(usize, usize)>]> for Captures {
    fn as_ref(&self) -> &[Option<(usize, usize)>] {
        self
    }
}
