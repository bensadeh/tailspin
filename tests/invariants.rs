//! Property tests for the pipeline's preservation invariants. The text
//! survives: stripping the ANSI codes from input and output leaves the same
//! text, except that a background-styled keyword surviving merge intact gains
//! one padding space on each side (a "badge"). Regions the input has already
//! colored survive byte-for-byte, codes included.
//!
//! The first property uses a badge-free configuration and compares the text
//! byte-for-byte; the second enables badges and checks, space-insensitively,
//! that nothing but spaces changed; the third looks for the colored regions.

use proptest::prelude::*;
use std::sync::LazyLock;
use tailspin::Highlighter;
use tailspin::config::*;
use tailspin::style::{Color, Style};

fn full_highlighter(keyword_style: Style) -> Highlighter {
    Highlighter::builder()
        .with_json_highlighter(JsonConfig::default())
        .with_regex_highlighter(RegexConfig {
            regex: r"\btrace-\d+\b".to_string(),
            style: Style::new().fg(Color::Magenta),
        })
        .with_date_time_highlighter(DateTimeConfig::default())
        .with_ip_v4_highlighter(IpV4Config::default())
        .with_ip_v6_highlighter(IpV6Config::default())
        .with_jvm_stack_trace_highlighter(JvmStackTraceConfig::default())
        .with_url_highlighter(UrlConfig::default())
        .with_email_highlighter(EmailConfig::default())
        .with_unix_path_highlighter(UnixPathConfig::default())
        .with_key_value_highlighter(KeyValueConfig::default())
        .with_uuid_highlighter(UuidConfig::default())
        .with_pointer_highlighter(PointerConfig::default())
        .with_unix_process_highlighter(UnixProcessConfig::default())
        .with_duration_highlighter(DurationConfig::default())
        .with_number_highlighter(NumberConfig::default())
        .with_keyword_highlighters(vec![KeywordConfig {
            words: vec!["ERROR".to_string(), "GET".to_string(), "null".to_string()],
            style: keyword_style,
        }])
        .with_quote_highlighter(QuoteConfig::default())
        .build()
        .unwrap()
}

static PLAIN: LazyLock<Highlighter> = LazyLock::new(|| full_highlighter(Style::new().fg(Color::Red)));
static BADGED: LazyLock<Highlighter> = LazyLock::new(|| full_highlighter(Style::new().fg(Color::White).on(Color::Red)));

/// Removes every SGR (`ESC [ ... m`) and erase-line (`ESC [ K`) sequence.
fn strip_ansi(styled: &str) -> String {
    let mut out = String::with_capacity(styled.len());
    let mut rest = styled;
    while let Some(esc) = rest.find('\x1b') {
        out.push_str(&rest[..esc]);
        let tail = &rest[esc..];
        let end = tail.find(['m', 'K']).expect("unterminated escape sequence");
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    out
}

const FRAGMENTS: &[&str] = &[
    "connection",
    "established",
    "ERROR",
    "GET",
    "null",
    "true",
    "trace-42",
    "3.14",
    "150ms",
    "2.5s",
    "550e8400-e29b-41d4-a716-446655440000",
    "0xdeadbeef",
    "0xd7b3b2f446e2c21b",
    "192.168.0.1/24",
    "2001:db8::ff00:42:8329",
    "https://example.com/a_(b)?key=val&x=2",
    "user@sub.example.co.uk",
    "/var/log/nginx/error.log",
    "~/projects/tailspin",
    "postfix/smtp[1894]",
    "key=value",
    "\"quoted text\"",
    "'single'",
    r#"{"a": 1, "items": [true, null], "s": "va\"lue"}"#,
    "2024-09-14T07:57:30.659Z",
    "2022-09-09 11:48:34,534",
    "09/30/2022",
    "java.io.IOException: pipe closed\n        at com.foo.Bar.<init>(Bar.java:42)",
    "        ... 42 more",
];

fn fragment() -> impl Strategy<Value = String> {
    prop_oneof![
        4 => prop::sample::select(FRAGMENTS).prop_map(str::to_string),
        1 => any::<u32>().prop_map(|n| n.to_string()),
        1 => (any::<u8>(), any::<u8>(), any::<u8>(), any::<u8>()).prop_map(|(a, b, c, d)| format!("{a}.{b}.{c}.{d}")),
        1 => any::<String>().prop_map(|s| s.replace('\x1b', "")),
    ]
}

/// Styles whose opening or closing code tailspin never emits, so finding one
/// in the output means it came from the input.
const REGION_STYLES: &[(&str, &str)] = &[
    ("\x1b[92m", "\x1b[0m"),
    ("\x1b[0;92m", "\x1b[m"),
    ("\x1b[32m", "\x1b[39m"),
    ("\x1b[1m", "\x1b[22m"),
    ("\x1b[1;91m", "\x1b[0m"),
    ("\x1b[104m", "\x1b[49m"),
    ("\x1b[38;5;0m", "\x1b[39m"),
    ("\x1b[38;2;0;1;22m", "\x1b[0m"),
    ("\x1b[38:5:196m", "\x1b[39m"),
    ("\x1b[31mred \x1b[1mbold \x1b[22m", "\x1b[39m"),
    ("\x1b[01;31m\x1b[K", "\x1b[m\x1b[K"),
];

#[derive(Debug, Clone)]
enum Piece {
    Plain(String),
    Colored(String),
}

impl Piece {
    fn as_str(&self) -> &str {
        match self {
            Piece::Plain(text) | Piece::Colored(text) => text,
        }
    }
}

fn colored_region() -> impl Strategy<Value = String> {
    (
        prop::sample::select(REGION_STYLES),
        prop::collection::vec(fragment(), 1..4),
    )
        .prop_map(|((open, close), fragments)| format!("{open}{}{close}", fragments.join(" ")))
}

fn piece() -> impl Strategy<Value = Piece> {
    prop_oneof![
        3 => fragment().prop_map(Piece::Plain),
        1 => colored_region().prop_map(Piece::Colored),
    ]
}

#[derive(Debug, Clone)]
struct Line {
    text: String,
    colored_regions: Vec<String>,
}

fn line() -> impl Strategy<Value = Line> {
    (
        prop::collection::vec(piece(), 0..12),
        prop::sample::select(&["", " ", "\n"]),
    )
        .prop_map(|(pieces, separator)| Line {
            text: pieces.iter().map(Piece::as_str).collect::<Vec<_>>().join(separator),
            colored_regions: pieces
                .into_iter()
                .filter_map(|piece| match piece {
                    Piece::Plain(_) => None,
                    Piece::Colored(region) => Some(region),
                })
                .collect(),
        })
}

proptest! {
    #[test]
    fn highlighting_preserves_the_text(line in line()) {
        let output = PLAIN.apply(&line.text);
        prop_assert_eq!(strip_ansi(&output), strip_ansi(&line.text));
    }

    #[test]
    fn badge_padding_only_ever_adds_spaces(line in line()) {
        let output = BADGED.apply(&line.text);
        prop_assert_eq!(strip_ansi(&output).replace(' ', ""), strip_ansi(&line.text).replace(' ', ""));
    }

    #[test]
    fn already_colored_regions_survive_unchanged(line in line()) {
        for highlighter in [&PLAIN, &BADGED] {
            let output = highlighter.apply(&line.text);
            let mut rest = &*output;

            for region in &line.colored_regions {
                let found = rest.find(region.as_str());
                prop_assert!(found.is_some(), "{region:?} is missing from {rest:?}");
                rest = &rest[found.unwrap() + region.len()..];
            }
        }
    }
}
