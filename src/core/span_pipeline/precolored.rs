use std::ops::Range;

use memchr::{memchr, memchr_iter};

use super::span::Span;

const ESC: u8 = b'\x1b';

/// Input that already carries ANSI colors, reduced to the text a reader sees.
#[derive(Debug)]
pub(crate) struct Precolored {
    visible: String,
    /// Where each visible byte sits in the input, or `None` if it is already colored.
    origins: Vec<Option<usize>>,
}

impl Precolored {
    /// Returns `None` if the input has no escape sequences.
    pub fn parse(input: &str) -> Option<Self> {
        memchr(ESC, input.as_bytes())?;

        let mut line = Self {
            visible: String::with_capacity(input.len()),
            origins: Vec::with_capacity(input.len()),
        };
        let mut active = ActiveStyles::default();
        let mut pos = 0;

        for escape in memchr_iter(ESC, input.as_bytes()).filter_map(|start| Escape::at(input, start)) {
            line.push(input, pos..escape.start, active);
            if let Some(params) = escape.sgr_params {
                active.apply(params);
            }
            pos = escape.end;
        }
        line.push(input, pos..input.len(), active);

        Some(line)
    }

    fn push(&mut self, input: &str, text: Range<usize>, active: ActiveStyles) {
        self.visible.push_str(&input[text.clone()]);
        self.origins.extend(text.map(|i| active.is_empty().then_some(i)));
    }

    pub fn visible(&self) -> &str {
        &self.visible
    }

    /// The uncolored parts of a span over the visible text, as spans over the input.
    pub fn to_input(&self, span: Span) -> impl Iterator<Item = Span> {
        self.origins[span.start..span.end]
            .chunk_by(|a, b| a.is_some_and(|a| *b == Some(a + 1)))
            .filter_map(move |run| {
                let start = run[0]?;
                Some(Span {
                    start,
                    end: start + run.len(),
                    padded: span.padded && run.len() == span.end - span.start,
                    ..span
                })
            })
    }
}

/// A style change (`ESC[…m`), or the erase-line (`ESC[K`) that grep adds after each one.
struct Escape<'a> {
    start: usize,
    end: usize,
    sgr_params: Option<&'a str>,
}

impl<'a> Escape<'a> {
    fn at(input: &'a str, start: usize) -> Option<Self> {
        let body = input[start..].strip_prefix("\x1b[")?;
        let len = body.bytes().position(|b| !matches!(b, b'0'..=b'9' | b';' | b':'))?;
        let sgr_params = match body.as_bytes()[len] {
            b'm' => Some(&body[..len]),
            b'K' => None,
            _ => return None,
        };

        Some(Self {
            start,
            end: start + "\x1b[".len() + len + 1,
            sgr_params,
        })
    }
}

/// The styles in effect, as a bit set of the SGR codes that would switch them off.
#[derive(Debug, Clone, Copy, Default)]
struct ActiveStyles(u64);

impl ActiveStyles {
    const fn is_empty(self) -> bool {
        self.0 == 0
    }

    fn apply(&mut self, params: &str) {
        let mut params = params.split(';');

        while let Some(param) = params.next() {
            let code = param.split(':').next().unwrap_or_default();

            match code.parse().unwrap_or(0) {
                0 => self.0 = 0,
                1 | 2 => self.switch_on(22),
                3 => self.switch_on(23),
                4 | 21 => self.switch_on(24),
                5 | 6 => self.switch_on(25),
                7 => self.switch_on(27),
                8 => self.switch_on(28),
                9 => self.switch_on(29),
                30..=37 | 90..=97 => self.switch_on(39),
                40..=47 | 100..=107 => self.switch_on(49),
                53 => self.switch_on(55),
                extended @ (38 | 48 | 58) => {
                    self.switch_on(extended + 1);
                    if !param.contains(':') {
                        skip_color(&mut params);
                    }
                }
                off @ (22..=29 | 39 | 49 | 55 | 59) => self.0 &= !(1 << off),
                _ => {}
            }
        }
    }

    fn switch_on(&mut self, off_code: u32) {
        self.0 |= 1 << off_code;
    }
}

/// Skips the `5;n` or `2;r;g;b` that follows a 38, 48 or 58.
fn skip_color<'a>(params: &mut impl Iterator<Item = &'a str>) {
    match params.next() {
        Some("5") => _ = params.next(),
        Some("2") => _ = params.nth(2),
        _ => {}
    }
}
