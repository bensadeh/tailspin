pub(crate) mod finders;
pub(crate) mod merge;
pub(crate) mod palette;
pub(crate) mod render;
pub(crate) mod span;

use std::borrow::Cow;
use std::cell::RefCell;

use merge::merge_spans;
use palette::Palette;
use render::render;
use span::{Collector, Finder, Span};

/// Per-call scratch buffers reused across `apply` invocations on the same
/// thread. Pooling avoids the per-line allocations for the spans list and the
/// collector internals. Each span carries its own priority and padding flag,
/// so there are no parallel side-lists to keep in sync.
struct Scratch {
    collector: Collector,
    all_spans: Vec<Span>,
}

impl Scratch {
    const fn new() -> Self {
        Self {
            collector: Collector::new(),
            all_spans: Vec::new(),
        }
    }
}

thread_local! {
    static SCRATCH: RefCell<Scratch> = const { RefCell::new(Scratch::new()) };
}

/// Span-based highlighter pipeline.
///
/// All finders run on the original unstyled input and produce spans.
/// A merge step resolves overlaps by priority, and a single render pass
/// produces the ANSI-colored output. Spans carry interned style ids; the
/// palette maps them back to precomputed ANSI prefixes at render time.
#[derive(Debug, Clone)]
pub(crate) struct Pipeline {
    finders: Vec<Box<dyn Finder>>,
    palette: Palette,
}

impl Pipeline {
    pub(crate) fn new(finders: Vec<Box<dyn Finder>>, palette: Palette) -> Self {
        Self { finders, palette }
    }

    /// Apply all finders sequentially, merge, render.
    pub(crate) fn apply<'a>(&self, input: &'a str) -> Cow<'a, str> {
        SCRATCH.with_borrow_mut(|s| {
            // Reset all scratch state up front. The collector is normally left
            // empty by `drain_into` at the end of each finder's iteration, but
            // a panic mid-call could leave it dirty for the next invocation.
            s.all_spans.clear();
            s.collector.reset();

            for (priority, finder) in self.finders.iter().enumerate() {
                // Priority is the finder's index; it lives in a `u16` slot in
                // merge's byte-map, so confine the one narrowing cast here.
                debug_assert!(
                    u16::try_from(priority).is_ok(),
                    "finder count exceeds u16 priority range"
                );
                #[allow(clippy::cast_possible_truncation)]
                let priority = priority as u16;

                finder.find_spans(input, &mut s.collector);
                s.collector.drain_into(&mut s.all_spans, priority);
            }

            // Input that already carries colour must be left alone. A finder
            // matching inside an escape sequence splits it, which aborts the
            // sequence and turns part of it into visible text.
            if input.as_bytes().contains(&0x1b) {
                let sgr = sgr_ranges(input);
                s.all_spans
                    .retain(|span| !sgr.iter().any(|&(start, end)| span.start < end && start < span.end));
            }

            let resolved = merge_spans(input.len(), &s.all_spans);
            render(input, &resolved, &self.palette)
        })
    }
}

/// Byte ranges of the ANSI SGR sequences (`ESC [ <params> m`) in `input`.
///
/// Scan is linear and only runs for input that contains an escape character.
fn sgr_ranges(input: &str) -> Vec<(usize, usize)> {
    let bytes = input.as_bytes();
    let mut ranges = Vec::new();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == 0x1b && bytes[i + 1] == b'[' {
            let mut j = i + 2;
            while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b';') {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'm' {
                ranges.push((i, j + 1));
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::{KeywordConfig, NumberConfig, QuoteConfig};
    use crate::core::tests::escape_code_converter::ConvertEscapeCodes;
    use crate::style::{Color, Style};
    use finders::keyword::KeywordFinder;
    use finders::number::NumberFinder;
    use finders::quote::QuoteFinder;
    use finders::regex::RegexFinder;

    fn kw(words: &[&str], style: Style) -> KeywordConfig {
        KeywordConfig {
            words: words.iter().map(ToString::to_string).collect(),
            style,
        }
    }

    fn cyan_number(palette: &mut Palette) -> NumberFinder {
        NumberFinder::new(
            NumberConfig {
                style: Style::new().fg(Color::Cyan),
            },
            palette,
        )
    }

    fn yellow_quote(palette: &mut Palette) -> QuoteFinder {
        QuoteFinder::new(
            QuoteConfig {
                quote_token: b'"',
                style: Style::new().fg(Color::Yellow),
            },
            palette,
        )
    }

    fn keyword(configs: &[KeywordConfig], palette: &mut Palette) -> KeywordFinder {
        KeywordFinder::new(configs, palette).unwrap()
    }

    #[test]
    fn end_to_end_number_highlighter() {
        let mut palette = Palette::new();
        let number = cyan_number(&mut palette);
        let highlighter = Pipeline::new(vec![Box::new(number)], palette);

        let result = highlighter.apply("hello 42 world");
        assert_eq!(result.to_string().convert_escape_codes(), "hello [cyan]42[reset] world");
    }

    #[test]
    fn no_match_returns_borrowed() {
        let mut palette = Palette::new();
        let number = cyan_number(&mut palette);
        let highlighter = Pipeline::new(vec![Box::new(number)], palette);

        let result = highlighter.apply("no numbers here");
        assert!(matches!(result, Cow::Borrowed(_)));
    }

    #[test]
    fn number_plus_quote_priority() {
        // Number (priority 0) should win inside quoted region (priority 1)
        let mut palette = Palette::new();
        let number = cyan_number(&mut palette);
        let quote = yellow_quote(&mut palette);
        let highlighter = Pipeline::new(vec![Box::new(number), Box::new(quote)], palette);

        let result = highlighter.apply(r#"count is "value 42 here" end"#);
        let readable = result.to_string().convert_escape_codes();

        // Number 42 should be cyan, quote region should be yellow, outside should be unstyled
        assert_eq!(
            readable,
            r#"count is [yellow]"value [reset][cyan]42[reset][yellow] here"[reset] end"#
        );
    }

    #[test]
    fn multiple_numbers_inside_quotes() {
        let mut palette = Palette::new();
        let number = cyan_number(&mut palette);
        let quote = yellow_quote(&mut palette);
        let highlighter = Pipeline::new(vec![Box::new(number), Box::new(quote)], palette);

        let result = highlighter.apply(r#""port 8080 and 443""#);
        let readable = result.to_string().convert_escape_codes();
        assert_eq!(
            readable,
            r#"[yellow]"port [reset][cyan]8080[reset][yellow] and [reset][cyan]443[reset][yellow]"[reset]"#
        );
    }

    #[test]
    fn no_quotes_only_numbers() {
        let mut palette = Palette::new();
        let number = cyan_number(&mut palette);
        let quote = yellow_quote(&mut palette);
        let highlighter = Pipeline::new(vec![Box::new(number), Box::new(quote)], palette);

        let result = highlighter.apply("status 200 ok");
        assert_eq!(result.to_string().convert_escape_codes(), "status [cyan]200[reset] ok");
    }

    #[test]
    fn keyword_with_background_gets_padding() {
        let mut palette = Palette::new();
        let keyword = keyword(&[kw(&["ERROR"], Style::new().on(Color::Red))], &mut palette);
        let highlighter = Pipeline::new(vec![Box::new(keyword)], palette);

        let result = highlighter.apply("level ERROR here");
        assert_eq!(
            result.to_string().convert_escape_codes(),
            "level [bg_red] ERROR [reset] here"
        );
    }

    #[test]
    fn keyword_without_background_no_padding() {
        let mut palette = Palette::new();
        let keyword = keyword(&[kw(&["ERROR"], Style::new().fg(Color::Red))], &mut palette);
        let highlighter = Pipeline::new(vec![Box::new(keyword)], palette);

        let result = highlighter.apply("level ERROR here");
        assert_eq!(
            result.to_string().convert_escape_codes(),
            "level [red]ERROR[reset] here"
        );
    }

    #[test]
    fn multiple_keyword_groups_padding_out_of_position_order() {
        // Finder 0 matches "ERROR" (later in string), finder 1 matches "WARN" (earlier).
        // Padded spans reach merge in finder order, not position order.
        // Both must still get badge padding.
        let mut palette = Palette::new();
        let error = keyword(&[kw(&["ERROR"], Style::new().on(Color::Red))], &mut palette);
        let warn = keyword(&[kw(&["WARN"], Style::new().on(Color::Yellow))], &mut palette);
        let highlighter = Pipeline::new(vec![Box::new(error), Box::new(warn)], palette);

        let result = highlighter.apply("WARN then ERROR");
        let readable = result.to_string().convert_escape_codes();
        assert_eq!(readable, "[bg_yellow] WARN [reset] then [bg_red] ERROR [reset]");
    }

    #[test]
    fn three_keyword_groups_padding_interleaved() {
        // Three finders whose matches appear in reverse finder order by position.
        let mut palette = Palette::new();
        let trace = keyword(&[kw(&["TRACE"], Style::new().on(Color::Blue))], &mut palette);
        let warn = keyword(&[kw(&["WARN"], Style::new().on(Color::Yellow))], &mut palette);
        let debug = keyword(&[kw(&["DEBUG"], Style::new().on(Color::Cyan))], &mut palette);
        let highlighter = Pipeline::new(vec![Box::new(trace), Box::new(warn), Box::new(debug)], palette);

        let result = highlighter.apply("DEBUG WARN TRACE");
        let readable = result.to_string().convert_escape_codes();
        assert_eq!(
            readable,
            "[bg_cyan] DEBUG [reset] [bg_yellow] WARN [reset] [bg_blue] TRACE [reset]"
        );
    }

    #[test]
    fn empty_input_returns_borrowed() {
        let mut palette = Palette::new();
        let number = cyan_number(&mut palette);
        let keyword = keyword(&[kw(&["ERROR"], Style::new().on(Color::Red))], &mut palette);
        let quote = yellow_quote(&mut palette);
        let highlighter = Pipeline::new(vec![Box::new(number), Box::new(keyword), Box::new(quote)], palette);

        let result = highlighter.apply("");
        assert!(matches!(result, Cow::Borrowed(_)));
        assert_eq!(&*result, "");
    }

    #[test]
    fn three_finders_overlapping_same_region() {
        // Number (priority 0), keyword (priority 1), quote (priority 2) all cover "200"
        let mut palette = Palette::new();
        let number = cyan_number(&mut palette);
        let keyword = keyword(&[kw(&["200"], Style::new().fg(Color::Green))], &mut palette);
        let quote = yellow_quote(&mut palette);
        let highlighter = Pipeline::new(vec![Box::new(number), Box::new(keyword), Box::new(quote)], palette);

        // "200" is inside quotes, matched by all three finders — number (priority 0) wins
        let result = highlighter.apply(r#""status 200 ok""#);
        let readable = result.to_string().convert_escape_codes();
        assert_eq!(
            readable,
            r#"[yellow]"status [reset][cyan]200[reset][yellow] ok"[reset]"#
        );
    }

    #[test]
    fn multibyte_utf8_with_numbers() {
        let mut palette = Palette::new();
        let number = cyan_number(&mut palette);
        let highlighter = Pipeline::new(vec![Box::new(number)], palette);

        let result = highlighter.apply("café 42 résumé");
        assert_eq!(result.to_string().convert_escape_codes(), "café [cyan]42[reset] résumé");
    }

    #[test]
    fn multibyte_utf8_with_quotes() {
        let mut palette = Palette::new();
        let number = cyan_number(&mut palette);
        let quote = yellow_quote(&mut palette);
        let highlighter = Pipeline::new(vec![Box::new(number), Box::new(quote)], palette);

        let result = highlighter.apply(r#"日本語 "hello 42" 世界"#);
        let readable = result.to_string().convert_escape_codes();
        assert_eq!(
            readable,
            r#"日本語 [yellow]"hello [reset][cyan]42[reset][yellow]"[reset] 世界"#
        );
    }

    #[test]
    fn keyword_badge_is_entire_input() {
        let mut palette = Palette::new();
        let keyword = keyword(&[kw(&["ERROR"], Style::new().on(Color::Red))], &mut palette);
        let highlighter = Pipeline::new(vec![Box::new(keyword)], palette);

        let result = highlighter.apply("ERROR");
        assert_eq!(result.to_string().convert_escape_codes(), "[bg_red] ERROR [reset]");
    }

    #[test]
    fn regex_partially_overrides_keyword_badge() {
        // Regex (priority 0) overlaps the start of a padded keyword (priority 1).
        // The keyword fragment should NOT get badge padding.
        let mut palette = Palette::new();
        let regex = RegexFinder::new("ERR", Style::new().fg(Color::Cyan), &mut palette).unwrap();
        let keyword = keyword(&[kw(&["ERROR"], Style::new().on(Color::Red))], &mut palette);
        let highlighter = Pipeline::new(vec![Box::new(regex), Box::new(keyword)], palette);

        let result = highlighter.apply("level ERROR here");
        let readable = result.to_string().convert_escape_codes();
        // "ERR" gets regex style, "OR" gets keyword style — neither fragment is padded
        assert_eq!(readable, "level [cyan]ERR[reset][bg_red]OR[reset] here");
    }

    #[test]
    fn number_fully_overrides_keyword_badge() {
        // Number (priority 0) covers the exact same range as a padded keyword (priority 1).
        // The number style wins but the padded range still matches exactly — padding applies.
        let mut palette = Palette::new();
        let number = cyan_number(&mut palette);
        let keyword = keyword(&[kw(&["200"], Style::new().on(Color::Red))], &mut palette);
        let highlighter = Pipeline::new(vec![Box::new(number), Box::new(keyword)], palette);

        let result = highlighter.apply("status 200 ok");
        let readable = result.to_string().convert_escape_codes();
        assert_eq!(readable, "status [cyan] 200 [reset] ok");
    }

    #[test]
    fn overlapping_badges_keep_padding_on_the_winning_keyword() {
        // Finder 0's badge wins its whole range and stays intact — it must
        // keep its padding. Finder 1's badge is fragmented down to "SEE "
        // and loses its padding.
        let mut palette = Palette::new();
        let error = keyword(&[kw(&["ERROR NOW"], Style::new().on(Color::Red))], &mut palette);
        let see = keyword(&[kw(&["SEE ERROR"], Style::new().on(Color::Yellow))], &mut palette);
        let highlighter = Pipeline::new(vec![Box::new(error), Box::new(see)], palette);

        let result = highlighter.apply("SEE ERROR NOW");
        assert_eq!(
            result.to_string().convert_escape_codes(),
            "[bg_yellow]SEE [reset][bg_red] ERROR NOW [reset]"
        );
    }

    #[test]
    fn adjacent_background_keywords_do_not_merge_into_one_badge() {
        // "INFOWARN" has no separator, so the word-boundary guard rejects both
        // matches — real keyword finders can't produce byte-adjacent same-style
        // badges, which is the only thing the collector's padded-coalesce path
        // would merge. Nothing matches, so the input passes through untouched.
        let mut palette = Palette::new();
        let keyword = keyword(&[kw(&["INFO", "WARN"], Style::new().on(Color::Red))], &mut palette);
        let highlighter = Pipeline::new(vec![Box::new(keyword)], palette);

        let result = highlighter.apply("INFOWARN");
        assert!(matches!(result, Cow::Borrowed(_)));
        assert_eq!(result.to_string().convert_escape_codes(), "INFOWARN");
    }

    #[test]
    fn ansi_input_passes_through() {
        // Pre-styled input: finders won't match inside ANSI codes,
        // but the pipeline should not panic or corrupt output
        let mut palette = Palette::new();
        let number = cyan_number(&mut palette);
        let highlighter = Pipeline::new(vec![Box::new(number)], palette);

        let input = "\x1b[31mhello\x1b[0m 42";
        let result = highlighter.apply(input);
        let readable = result.to_string().convert_escape_codes();
        // The 42 is still highlighted; ANSI codes are treated as opaque text
        assert!(readable.contains("[cyan]42[reset]"));
    }

    #[test]
    fn escape_sequences_in_the_input_are_left_alone() {
        let mut palette = Palette::new();
        let number = cyan_number(&mut palette);
        let highlighter = Pipeline::new(vec![Box::new(number)], palette);

        let input = "\x1b[1;32mOK\x1b[0m";
        let result = highlighter.apply(input);
        assert_eq!(result, input);
    }

    #[test]
    fn text_after_an_escape_sequence_is_still_highlighted() {
        let mut palette = Palette::new();
        let number = cyan_number(&mut palette);
        let highlighter = Pipeline::new(vec![Box::new(number)], palette);

        let result = highlighter.apply("\x1b[38;5;196mRED\x1b[0m code 42");
        assert_eq!(
            result.to_string().convert_escape_codes(),
            "\x1b[38;5;196mRED[reset] code [cyan]42[reset]"
        );
    }
}
